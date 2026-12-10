//! The event hub (design Part B §B2): one per node. Sources publish health, incident and mesh
//! changes; every subscriber gets the events of its topics through its own bounded queue.
//!
//! Ids are `<boot>-<seq>`. A ring of the newest events serves `Last-Event-ID`: resuming from an
//! id of this boot replays exactly the later events, once and in order, when the ring still
//! holds all of them; any other id starts with a resync. Nothing waits on a subscriber: one
//! whose queue is full is dropped from the hub, and its stream ends with a resync.

use futures::Stream;
use meshuptime_domain::ids::BootId;
use meshuptime_observability::names::{
    EVENT_CLIENTS_LAGGED_TOTAL, EVENT_STREAMS, EVENTS_PUBLISHED_TOTAL,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::task::{Context, Poll};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

/// Events the ring keeps for `Last-Event-ID`.
pub const EVENT_RING_CAPACITY: usize = 1024;
/// Events one subscriber may have queued; one more and it lags.
pub const EVENT_CLIENT_QUEUE: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Topic {
    Health,
    Incidents,
    Mesh,
    StatusPages,
    Announcements,
}

impl Topic {
    pub fn as_str(&self) -> &'static str {
        match self {
            Topic::Health => "health",
            Topic::Incidents => "incidents",
            Topic::Mesh => "mesh",
            Topic::StatusPages => "status_pages",
            Topic::Announcements => "announcements",
        }
    }

    pub fn parse(s: &str) -> Option<Topic> {
        match s {
            "health" => Some(Topic::Health),
            "incidents" => Some(Topic::Incidents),
            "mesh" => Some(Topic::Mesh),
            "status_pages" => Some(Topic::StatusPages),
            "announcements" => Some(Topic::Announcements),
            _ => None,
        }
    }
}

/// `<boot>-<seq>`: the process start that published the event, and its place in that start's
/// sequence (from 1, strictly increasing).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventId {
    boot: BootId,
    seq: u64,
}

impl EventId {
    pub fn boot(&self) -> BootId {
        self.boot
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn parse(s: &str) -> Option<EventId> {
        let (boot, seq) = s.rsplit_once('-')?;
        Some(EventId {
            boot: boot.parse().ok()?,
            seq: seq.parse().ok()?,
        })
    }
}

impl fmt::Display for EventId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.boot, self.seq)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub id: EventId,
    pub topic: Topic,
    /// What happened, e.g. `monitor.health`.
    pub kind: &'static str,
    pub data: serde_json::Value,
}

/// What a subscription yields.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Event(Arc<Event>),
    /// Events were missed: fetch a snapshot. After a lag it is the last item.
    Resync,
}

struct Client {
    topics: BTreeSet<Topic>,
    queue: mpsc::Sender<Arc<Event>>,
    /// Set (before the queue is dropped) when the queue was full.
    lagged: Arc<AtomicBool>,
}

#[derive(Default)]
struct Inner {
    /// The last sequence number issued.
    seq: u64,
    ring: VecDeque<Arc<Event>>,
    clients: BTreeMap<u64, Client>,
    next_client: u64,
}

impl Inner {
    /// The events of `topics` after `seq`, when it was issued and the ring still holds every
    /// event after it (the oldest one it holds may be the next one).
    fn after(&self, seq: u64, topics: &BTreeSet<Topic>) -> Option<VecDeque<Arc<Event>>> {
        let oldest = self.ring.front().map_or(self.seq + 1, |e| e.id.seq);
        if seq == 0 || seq > self.seq || seq + 1 < oldest {
            return None;
        }
        Some(
            self.ring
                .iter()
                .filter(|e| e.id.seq > seq && topics.contains(&e.topic))
                .cloned()
                .collect(),
        )
    }

    fn record_subscribers(&self) {
        metrics::gauge!(EVENT_STREAMS).set(self.clients.len() as f64);
    }
}

fn lock(inner: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    // A poisoned lock still holds a consistent ring and client list: every write is one step.
    inner.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct EventHub {
    boot: BootId,
    ring_capacity: usize,
    client_queue: usize,
    inner: Arc<Mutex<Inner>>,
}

impl EventHub {
    pub fn new(boot: BootId, ring_capacity: usize, client_queue: usize) -> EventHub {
        EventHub {
            boot,
            ring_capacity: ring_capacity.max(1),
            client_queue: client_queue.max(1),
            inner: Arc::default(),
        }
    }

    /// Appends an event to the ring and queues it for every subscriber of `topic`. Never waits.
    pub fn publish(&self, topic: Topic, kind: &'static str, data: serde_json::Value) -> EventId {
        let mut inner = lock(&self.inner);
        inner.seq += 1;
        let id = EventId {
            boot: self.boot,
            seq: inner.seq,
        };
        let event = Arc::new(Event {
            id,
            topic,
            kind,
            data,
        });
        if inner.ring.len() == self.ring_capacity {
            inner.ring.pop_front();
        }
        inner.ring.push_back(event.clone());
        let clients = inner.clients.len();
        let mut lagged = 0u64;
        inner.clients.retain(|_, c| {
            if !c.topics.contains(&topic) {
                return true;
            }
            match c.queue.try_send(event.clone()) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    // Flagged before its queue is dropped (by `retain`), so the subscription
                    // sees the flag when it wakes to the closed queue.
                    c.lagged.store(true, Ordering::Release);
                    lagged += 1;
                    false
                }
                Err(TrySendError::Closed(_)) => false,
            }
        });
        if inner.clients.len() != clients {
            inner.record_subscribers();
        }
        drop(inner);
        metrics::counter!(EVENTS_PUBLISHED_TOTAL, "topic" => topic.as_str()).increment(1);
        if lagged > 0 {
            metrics::counter!(EVENT_CLIENTS_LAGGED_TOTAL).increment(lagged);
        }
        id
    }

    /// The events of `topics` from now on. Resuming from `last_event_id` first replays every
    /// later event of those topics when the ring still holds all of them, and otherwise starts
    /// with [`Item::Resync`]. The replay is taken and the queue registered under one lock, so
    /// an event published meanwhile is in exactly one of them.
    pub fn subscribe(&self, topics: BTreeSet<Topic>, last_event_id: Option<&str>) -> Subscription {
        let (queue, rx) = mpsc::channel(self.client_queue);
        let lagged = Arc::new(AtomicBool::new(false));
        let mut inner = lock(&self.inner);
        let (resync, replay) = match last_event_id {
            None => (false, VecDeque::new()),
            Some(last) => match EventId::parse(last)
                .filter(|id| id.boot == self.boot)
                .and_then(|id| inner.after(id.seq, &topics))
            {
                Some(replay) => (false, replay),
                None => (true, VecDeque::new()),
            },
        };
        let client = inner.next_client;
        inner.next_client += 1;
        inner.clients.insert(
            client,
            Client {
                topics,
                queue,
                lagged: lagged.clone(),
            },
        );
        inner.record_subscribers();
        drop(inner);
        Subscription {
            hub: Arc::downgrade(&self.inner),
            client,
            resync,
            replay,
            rx,
            lagged,
            done: false,
        }
    }
}

/// One subscriber's events: a replay or a resync first, then live events of its topics.
pub struct Subscription {
    hub: Weak<Mutex<Inner>>,
    client: u64,
    resync: bool,
    replay: VecDeque<Arc<Event>>,
    rx: mpsc::Receiver<Arc<Event>>,
    lagged: Arc<AtomicBool>,
    done: bool,
}

impl Stream for Subscription {
    type Item = Item;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Item>> {
        let this = self.get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        let lagged = this.lagged.load(Ordering::Acquire);
        if std::mem::take(&mut this.resync) || lagged {
            // A lagging client skips what is still queued or left to replay, and ends.
            this.done = lagged;
            return Poll::Ready(Some(Item::Resync));
        }
        if let Some(event) = this.replay.pop_front() {
            return Poll::Ready(Some(Item::Event(event)));
        }
        match this.rx.poll_recv(cx) {
            Poll::Ready(Some(event)) => Poll::Ready(Some(Item::Event(event))),
            // The hub dropped the queue: it lagged (flagged first), or the hub is gone.
            Poll::Ready(None) => {
                this.done = true;
                Poll::Ready(this.lagged.load(Ordering::Acquire).then_some(Item::Resync))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(inner) = self.hub.upgrade() {
            let mut inner = lock(&inner);
            if inner.clients.remove(&self.client).is_some() {
                inner.record_subscribers();
            }
        }
    }
}
