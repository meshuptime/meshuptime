//! The dispatcher (design Part A §A5): delivers the outbox rows this node owns.
//!
//! Every second each node reads the outbox rows it has not seen yet (rows are immutable: an
//! incremental read starts at `min(newest seen, now) − 10 min`, with a full reread of the last
//! seven days every five minutes) and the attempts of the notifications not yet settled. For
//! each notification that is due ([`delivery_state`]) it works out who delivers it: the top
//! rendezvous score of the notification id over the nodes able to deliver its channel (the
//! nodes it sees, from [`OwnerSource`], whose fresh `node_notifiers` row holds the channel's
//! secret ref or SMTP, and itself if one of its providers can). Only that node sends. A
//! change of owner needs no hand-over: the next owner reads the same attempts and carries on.
//!
//! Delivery is at least once: a crash after a provider accepted a message and before the
//! attempt row is written, or a change of owner, can deliver twice.
//!
//! Every attempt is one insert-only row. A retry, a permanent failure and a suppression are
//! recorded as attempts; a notification is dead when its retries run out (derived, no row).
//! A token bucket per channel defers sends beyond its rate: a deferred notification gets no
//! attempt at all.

use crate::limits::RateLimits;
use crate::outbox::notifications_from;
use crate::reconcile::OwnerSource;
use async_trait::async_trait;
use meshuptime_application::{Clock, load_channel_events};
use meshuptime_domain::config_doc::{DocState, reduce_doc};
use meshuptime_domain::ids::{AttemptId, ConfigDocId, MonitorId, NodeId, NotificationId};
use meshuptime_domain::notify::{
    Attempt, ChannelSpec, ChannelTarget, DeliveryPolicy, DeliveryState, MAX_DETAIL_CHARS,
    NodeNotifiers, Notification, NotifyOn, Outcome, delivery_state, holds,
};
use meshuptime_domain::rendezvous::owner;
use meshuptime_observability::names;
use meshuptime_storage::{AlertingState, AlertingWrite};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// Sends in flight at once on this node.
pub const MAX_CONCURRENT: usize = 8;
/// How far back the dispatcher looks for undelivered notifications.
pub const SCAN_WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// How often the dispatcher looks.
pub const TICK: Duration = Duration::from_secs(1);
/// A provider that has not answered by now is treated as a transient failure. Providers have
/// a deadline of their own (10 s); this one only guards the loop.
pub const SEND_DEADLINE: Duration = Duration::from_secs(30);
/// Notifications whose attempts one storage read fetches.
const ATTEMPT_CHUNK: usize = 200;

/// What a provider reports for one send. `detail` is at most 256 characters and never a
/// secret, a URL or a response body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Delivered {
        detail: String,
    },
    /// A transient failure: try again later, no sooner than `retry_after_ms` if given.
    Retry {
        detail: String,
        retry_after_ms: Option<i64>,
    },
    /// A permanent failure: the receiver refused it.
    Failed {
        detail: String,
    },
}

#[async_trait]
pub trait Provider: Send + Sync {
    /// Whether this node can send to the channel (it holds the secret, or has SMTP).
    fn can_deliver(&self, channel: &ChannelSpec) -> bool;
    async fn send(&self, notification: &Notification, channel: &ChannelSpec) -> SendOutcome;
}

/// This node's providers; the first that can deliver a channel sends for it.
#[derive(Clone, Default)]
pub struct Providers(Vec<Arc<dyn Provider>>);

impl Providers {
    pub fn new(providers: Vec<Arc<dyn Provider>>) -> Providers {
        Providers(providers)
    }

    pub fn can_deliver(&self, channel: &ChannelSpec) -> bool {
        self.pick(channel).is_some()
    }

    fn pick(&self, channel: &ChannelSpec) -> Option<&Arc<dyn Provider>> {
        self.0.iter().find(|p| p.can_deliver(channel))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DispatchConfig {
    /// An `opened` notification this soon after the previous one for the same channel and
    /// monitor is suppressed.
    pub cooldown_secs: u32,
    pub policy: DeliveryPolicy,
    /// Outcomes that could not be written, plus sends in flight, at which the dispatcher stops
    /// starting anything until the writes succeed.
    pub max_unrecorded: usize,
}

impl Default for DispatchConfig {
    fn default() -> DispatchConfig {
        DispatchConfig {
            cooldown_secs: 300,
            policy: DeliveryPolicy::default(),
            max_unrecorded: MAX_UNRECORDED,
        }
    }
}

/// A peer's `node_notifiers` row counts for this long after this node last saw its
/// `updated_at` change (this node's own clock; never the peer's).
pub const NOTIFIERS_FRESH_MS: i64 = 5 * 60 * 1000;
/// Every this often the whole scan window is read again, so rows that changed without a new
/// outbox row (a requeue) are noticed.
pub const FULL_RESCAN_MS: i64 = 5 * 60 * 1000;
/// An incremental read starts this far before the newest outbox row seen.
pub const OVERLAP_MS: i64 = 10 * 60 * 1000;
/// The default of [`DispatchConfig::max_unrecorded`].
pub const MAX_UNRECORDED: usize = 1000;

/// An attempt whose send happened but whose row could not be written yet.
struct Unrecorded {
    attempt: Attempt,
    provider: &'static str,
    /// The retry used up the notification's last retry.
    dead: bool,
}

/// The outbox as this node has read it. Rows are immutable, so only new ones are read between
/// full rescans; the attempts of notifications that are settled are not read at all.
#[derive(Default)]
struct Cache {
    rows: BTreeMap<(i64, NotificationId), Notification>,
    /// Delivered, failed, dead or suppressed as of the last read of their attempts.
    settled: BTreeSet<NotificationId>,
    newest: Option<i64>,
    last_full_ms: Option<i64>,
}

pub struct Dispatcher {
    store: Arc<dyn AlertingState>,
    owners: Arc<dyn OwnerSource>,
    providers: Providers,
    me: NodeId,
    clock: Arc<dyn Clock>,
    cfg: DispatchConfig,
    limits: Mutex<RateLimits>,
    in_flight: Mutex<BTreeSet<NotificationId>>,
    /// Per peer: its `node_notifiers.updated_at` as last seen and this node's time then.
    peers_seen: Mutex<BTreeMap<NodeId, (i64, i64)>>,
    unrecorded: Mutex<BTreeMap<NotificationId, Unrecorded>>,
    cache: tokio::sync::Mutex<Cache>,
    /// Sends run here, outliving the tick that started them.
    sends: tokio::sync::Mutex<JoinSet<()>>,
    slots: Arc<Semaphore>,
    /// Channels whose notifications wait because this node cannot read them, already
    /// reported (logged and counted once, not on every tick).
    unreadable_reported: Mutex<BTreeSet<ConfigDocId>>,
}

/// The channel documents as this node reads them.
#[derive(Default)]
struct Channels {
    live: BTreeMap<ConfigDocId, ChannelSpec>,
    deleted: BTreeSet<ConfigDocId>,
    /// Neither live nor deleted here.
    unreadable: BTreeMap<ConfigDocId, Unreadable>,
}

/// Why a channel document that exists here is neither live nor deleted.
enum Unreadable {
    /// No `set` has replicated yet.
    NoVersion,
    /// The latest `set` does not parse: a newer release wrote it.
    Unparsable(String),
}

impl Channels {
    async fn load(store: &dyn AlertingState) -> Result<Channels, String> {
        let mut channels = Channels::default();
        for (doc, events) in load_channel_events(store)
            .await
            .map_err(|e| format!("reading the channels: {e}"))?
        {
            match reduce_doc(&events) {
                DocState::Deleted => {
                    channels.deleted.insert(doc.doc_id);
                }
                DocState::Missing => {
                    channels
                        .unreadable
                        .insert(doc.doc_id, Unreadable::NoVersion);
                }
                DocState::Live { json, .. } => match ChannelSpec::parse_canonical(&json) {
                    Ok(spec) => {
                        channels.live.insert(doc.doc_id, spec);
                    }
                    Err(error) => {
                        channels
                            .unreadable
                            .insert(doc.doc_id, Unreadable::Unparsable(error.to_string()));
                    }
                },
            }
        }
        Ok(channels)
    }
}

impl Dispatcher {
    pub fn new(
        store: Arc<dyn AlertingState>,
        owners: Arc<dyn OwnerSource>,
        providers: Providers,
        me: NodeId,
        clock: Arc<dyn Clock>,
        cfg: DispatchConfig,
    ) -> Dispatcher {
        Dispatcher {
            store,
            owners,
            providers,
            me,
            clock,
            cfg,
            limits: Mutex::new(RateLimits::default()),
            in_flight: Mutex::new(BTreeSet::new()),
            peers_seen: Mutex::new(BTreeMap::new()),
            unrecorded: Mutex::new(BTreeMap::new()),
            cache: tokio::sync::Mutex::new(Cache::default()),
            sends: tokio::sync::Mutex::new(JoinSet::new()),
            slots: Arc::new(Semaphore::new(MAX_CONCURRENT)),
            unreadable_reported: Mutex::new(BTreeSet::new()),
        }
    }

    /// Ticks every second until `cancel` fires. Sends already started keep running: they
    /// finish and are recorded on their own, and [`Dispatcher::settle`] waits for them.
    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        let mut every = tokio::time::interval(TICK);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = every.tick() => self.tick().await,
            }
        }
    }

    /// Outcomes waiting to be written.
    pub fn unrecorded_len(&self) -> usize {
        self.unrecorded().len()
    }

    /// Waits for every send in flight to finish.
    pub async fn settle(&self) {
        let mut sends = self.sends.lock().await;
        while sends.join_next().await.is_some() {}
    }

    /// One pass: writes outcomes that could not be written before, then starts the sends this
    /// node owns and are due (at most eight in flight; they finish on their own, after the
    /// tick returns).
    pub async fn tick(self: &Arc<Self>) {
        while self.sends.lock().await.try_join_next().is_some() {}
        self.flush_unrecorded().await;
        if let Err(error) = self.pass().await {
            metrics::counter!(names::DISPATCH_ERRORS_TOTAL).increment(1);
            tracing::warn!(%error, "a dispatch pass failed; the next one tries again");
        }
    }

    /// Reads the outbox rows not yet held (everything on a full rescan).
    async fn refresh(&self, cache: &mut Cache, now: i64) -> Result<(), String> {
        let window = now - SCAN_WINDOW_MS;
        let full = cache
            .last_full_ms
            .is_none_or(|at| now - at >= FULL_RESCAN_MS);
        let from = match (full, cache.newest) {
            (false, Some(newest)) => (newest.min(now) - OVERLAP_MS).max(window),
            _ => window,
        };
        let fetched = notifications_from(&*self.store, from)
            .await
            .map_err(|e| format!("reading the outbox: {e}"))?;
        if full {
            cache.rows.clear();
            cache.settled.clear();
            cache.last_full_ms = Some(now);
        }
        for n in fetched {
            cache.newest = cache.newest.max(Some(n.created_at.0));
            cache
                .rows
                .insert((n.created_at.0, n.notification_id.clone()), n);
        }
        cache.rows.retain(|(at, _), _| *at >= window);
        Ok(())
    }

    async fn pass(self: &Arc<Self>) -> Result<(), String> {
        let now = self.clock.now().0;
        // Sends in flight now are skipped even if they finish while this pass reads: the
        // attempts read below would not show them yet.
        let in_flight_at_start = self.busy().clone();
        let mut cache = self.cache.lock().await;
        self.refresh(&mut cache, now).await?;
        let cache = &mut *cache;
        let mut attempts: BTreeMap<NotificationId, Vec<Attempt>> = BTreeMap::new();
        let unsettled: Vec<NotificationId> = cache
            .rows
            .values()
            .map(|n| n.notification_id.clone())
            .filter(|id| !cache.settled.contains(id))
            .collect();
        for chunk in unsettled.chunks(ATTEMPT_CHUNK) {
            for a in self
                .store
                .attempts(chunk)
                .await
                .map_err(|e| format!("reading attempts: {e}"))?
                .into_iter()
                .filter_map(Result::ok)
            {
                attempts
                    .entry(a.notification_id.clone())
                    .or_default()
                    .push(a);
            }
        }
        let Channels {
            live: channels,
            deleted,
            unreadable,
        } = Channels::load(&*self.store).await?;
        let notifiers: BTreeMap<NodeId, NodeNotifiers> = self
            .store
            .node_notifiers()
            .await
            .map_err(|e| format!("reading node notifiers: {e}"))?
            .into_iter()
            .filter_map(Result::ok)
            .map(|n| (n.node_id, n))
            .collect();
        let fresh = self.fresh_peers(&notifiers, now);
        let candidates = self.owners.candidates().await;
        self.limits().retain(|id| channels.contains_key(id));

        let suppressed = cooldown_suppressed(
            cache.rows.values(),
            i64::from(self.cfg.cooldown_secs) * 1000,
        );
        let mut pending = 0u32;
        let mut immediate: Vec<(NotificationId, Option<&ChannelSpec>, Outcome, &'static str)> =
            Vec::new();
        let mut sends: Vec<(Notification, ChannelSpec, u32, OwnedSemaphorePermit)> = Vec::new();
        let mut waiting: BTreeSet<ConfigDocId> = BTreeSet::new();
        for n in cache.rows.values() {
            if cache.settled.contains(&n.notification_id) {
                continue;
            }
            let history = attempts
                .get(&n.notification_id)
                .map_or(&[][..], Vec::as_slice);
            let state = delivery_state(n.created_at, history, &self.cfg.policy);
            let DeliveryState::Pending {
                attempts: retries, ..
            } = state
            else {
                cache.settled.insert(n.notification_id.clone());
                continue;
            };
            pending += 1;
            if !state.is_due(now) {
                continue;
            }
            let spec = channels.get(&n.channel_id);
            // A channel this node cannot read (its rows have not replicated here, or a newer
            // release wrote a version this build cannot parse) is neither owned nor failed
            // here: a node that can read it delivers it, and this one waits.
            if spec.is_none() && !deleted.contains(&n.channel_id) {
                waiting.insert(n.channel_id);
                continue;
            }
            // A channel that is deleted, or off, is failed by whoever owns the notification, as
            // if anyone could deliver it. A test is delivered to a channel that is off: testing
            // a channel before enabling it is what test sends are for.
            let deliverable = spec.filter(|s| s.enabled || n.on == NotifyOn::Test);
            if !self.owns(n, deliverable, &candidates, &notifiers, &fresh)
                || in_flight_at_start.contains(&n.notification_id)
                || self.busy().contains(&n.notification_id)
                || self.unrecorded().contains_key(&n.notification_id)
            {
                continue;
            }
            // Outcomes that cannot be written pile up: with that many waiting (or about to be),
            // start nothing more until they are written.
            if self.unrecorded().len() + self.busy().len() + immediate.len()
                >= self.cfg.max_unrecorded
            {
                continue;
            }
            match (spec, deliverable) {
                (None, _) => immediate.push((
                    n.notification_id.clone(),
                    None,
                    Outcome::Failed,
                    "channel removed",
                )),
                (Some(s), None) => immediate.push((
                    n.notification_id.clone(),
                    Some(s),
                    Outcome::Failed,
                    "channel disabled",
                )),
                (Some(s), Some(_))
                    if n.on == NotifyOn::Opened && suppressed.contains(&n.notification_id) =>
                {
                    immediate.push((
                        n.notification_id.clone(),
                        Some(s),
                        Outcome::Suppressed,
                        "cooldown",
                    ));
                }
                (Some(s), Some(_)) => {
                    // The cheap checks first, the token last: a send that does not start must
                    // not use one.
                    if self.providers.pick(s).is_none() {
                        continue;
                    }
                    let Ok(slot) = self.slots.clone().try_acquire_owned() else {
                        continue;
                    };
                    if !self.limits().try_take(n.channel_id, now) {
                        continue;
                    }
                    self.busy().insert(n.notification_id.clone());
                    sends.push((n.clone(), s.clone(), retries, slot));
                }
            }
        }
        metrics::gauge!(names::NOTIFICATIONS_PENDING).set(f64::from(pending));
        self.report_unreadable(&waiting, &unreadable);

        for (id, spec, outcome, detail) in immediate {
            self.record(&id, spec, outcome, detail.to_string(), None, false)
                .await;
        }
        let mut tasks = self.sends.lock().await;
        for (n, spec, retries, slot) in sends {
            let this = self.clone();
            tasks.spawn(async move {
                this.deliver(&n, &spec, retries).await;
                this.busy().remove(&n.notification_id);
                drop(slot);
            });
        }
        Ok(())
    }

    /// Logs each channel whose notifications wait because this node cannot read it once, until
    /// it is readable again (and counts an unparsable one as an invalid row, once).
    fn report_unreadable(
        &self,
        waiting: &BTreeSet<ConfigDocId>,
        unreadable: &BTreeMap<ConfigDocId, Unreadable>,
    ) {
        let mut reported = self
            .unreadable_reported
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        reported.retain(|id| waiting.contains(id));
        for id in waiting {
            if !reported.insert(*id) {
                continue;
            }
            match unreadable.get(id) {
                Some(Unreadable::Unparsable(error)) => {
                    metrics::counter!(names::REPLICATED_ROWS_INVALID_TOTAL, "table" => "config_doc_events")
                        .increment(1);
                    tracing::warn!(channel = %id, %error, "notifications for this channel wait: this build cannot read its latest version (a newer release may have written it)");
                }
                Some(Unreadable::NoVersion) => {
                    tracing::info!(channel = %id, "notifications for this channel wait: its first version has not replicated here yet");
                }
                None => {
                    tracing::info!(channel = %id, "notifications for this channel wait: its document has not replicated here yet");
                }
            }
        }
    }

    fn limits(&self) -> std::sync::MutexGuard<'_, RateLimits> {
        self.limits
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn busy(&self) -> std::sync::MutexGuard<'_, BTreeSet<NotificationId>> {
        self.in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn unrecorded(&self) -> std::sync::MutexGuard<'_, BTreeMap<NotificationId, Unrecorded>> {
        self.unrecorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The peers whose `node_notifiers` row changed within [`NOTIFIERS_FRESH_MS`] of this
    /// node's own time. Only this node's observation counts, never the peer's clock: a row
    /// is fresh from the first time it is seen, and goes stale when its `updated_at` stays
    /// the same for that long.
    fn fresh_peers(
        &self,
        notifiers: &BTreeMap<NodeId, NodeNotifiers>,
        now: i64,
    ) -> BTreeSet<NodeId> {
        let mut seen = self
            .peers_seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        seen.retain(|id, _| notifiers.contains_key(id));
        for (id, row) in notifiers {
            let entry = seen.entry(*id).or_insert((row.updated_at.0, now));
            if entry.0 != row.updated_at.0 {
                *entry = (row.updated_at.0, now);
            }
        }
        seen.iter()
            .filter(|(_, (_, at))| now - at <= NOTIFIERS_FRESH_MS)
            .map(|(id, _)| *id)
            .collect()
    }

    /// Whether this node is the one that delivers `n`: the top rendezvous score among the
    /// nodes able to deliver its channel (`None`, a deleted or disabled channel that is only
    /// failed: anyone). Another node counts only with a fresh `node_notifiers` row (see
    /// [`NOTIFIERS_FRESH_MS`]) that covers the channel; this node, if one of its providers can
    /// deliver it.
    fn owns(
        &self,
        n: &Notification,
        channel: Option<&ChannelSpec>,
        candidates: &[NodeId],
        notifiers: &BTreeMap<NodeId, NodeNotifiers>,
        fresh: &BTreeSet<NodeId>,
    ) -> bool {
        let mut eligible: Vec<NodeId> = candidates
            .iter()
            .filter(|c| **c != self.me)
            .filter(|c| fresh.contains(c))
            .filter_map(|c| notifiers.get(c))
            .filter(|row| channel.is_none_or(|s| holds(&s.target, row)))
            .map(|row| row.node_id)
            .collect();
        if channel.is_none_or(|s| self.providers.can_deliver(s)) {
            eligible.push(self.me);
        }
        owner(n.notification_id.as_str().as_bytes(), &eligible) == Some(self.me)
    }

    /// Sends one notification and records the attempt.
    async fn deliver(&self, n: &Notification, channel: &ChannelSpec, retries: u32) {
        let outcome = match self.providers.pick(channel) {
            None => SendOutcome::Retry {
                detail: "no provider".into(),
                retry_after_ms: None,
            },
            Some(provider) => tokio::time::timeout(SEND_DEADLINE, provider.send(n, channel))
                .await
                .unwrap_or_else(|_| SendOutcome::Retry {
                    detail: "timed out".into(),
                    retry_after_ms: None,
                }),
        };
        let (outcome, detail, retry_after_ms) = match outcome {
            SendOutcome::Delivered { detail } => (Outcome::Delivered, detail, None),
            SendOutcome::Retry {
                detail,
                retry_after_ms,
            } => (Outcome::Retry, detail, retry_after_ms),
            SendOutcome::Failed { detail } => (Outcome::Failed, detail, None),
        };
        let dead = outcome == Outcome::Retry && retries + 1 >= self.cfg.policy.max_attempts;
        self.record(
            &n.notification_id,
            Some(channel),
            outcome,
            detail,
            retry_after_ms,
            dead,
        )
        .await;
    }

    /// Writes one attempt row. When the write fails the attempt is kept and written again by
    /// a later tick, and the notification is not sent again meanwhile.
    async fn record(
        &self,
        id: &NotificationId,
        channel: Option<&ChannelSpec>,
        outcome: Outcome,
        detail: String,
        retry_after_ms: Option<i64>,
        dead: bool,
    ) {
        let attempt = Attempt {
            attempt_id: AttemptId::from_uuid(Uuid::now_v7()),
            notification_id: id.clone(),
            node_id: self.me,
            at: self.clock.now(),
            outcome,
            detail: detail.chars().take(MAX_DETAIL_CHARS).collect(),
            retry_after_ms,
        };
        let entry = Unrecorded {
            attempt,
            provider: kind(channel),
            dead,
        };
        if !self.write_attempt(&entry).await {
            self.unrecorded().insert(id.clone(), entry);
        }
    }

    /// Writes an attempt row (insert-only, so a repeat is harmless); true when written.
    async fn write_attempt(&self, entry: &Unrecorded) -> bool {
        let attempt = &entry.attempt;
        match self
            .store
            .apply_alerting(&[AlertingWrite::InsertAttempt(attempt.clone())])
            .await
        {
            Ok(_) => {
                metrics::counter!(names::NOTIFICATIONS_TOTAL, "provider" => entry.provider, "outcome" => attempt.outcome.as_str())
                    .increment(1);
                if entry.dead {
                    metrics::counter!(names::NOTIFICATIONS_TOTAL, "provider" => entry.provider, "outcome" => "dead")
                        .increment(1);
                }
                true
            }
            Err(error) => {
                metrics::counter!(names::DISPATCH_ERRORS_TOTAL).increment(1);
                tracing::warn!(notification = %attempt.notification_id, %error, "recording a delivery attempt failed; trying again on a later pass");
                false
            }
        }
    }

    /// Tries again to write the outcomes that could not be written.
    async fn flush_unrecorded(&self) {
        let held: Vec<NotificationId> = self.unrecorded().keys().cloned().collect();
        for id in held {
            let Some(entry) = self.unrecorded().remove(&id) else {
                continue;
            };
            if !self.write_attempt(&entry).await {
                self.unrecorded().insert(id, entry);
            }
        }
    }
}

/// The provider label of a channel in metrics.
fn kind(channel: Option<&ChannelSpec>) -> &'static str {
    match channel.map(|c| &c.target) {
        Some(ChannelTarget::Webhook { .. }) => "webhook",
        Some(ChannelTarget::Slack { .. }) => "slack",
        Some(ChannelTarget::Discord { .. }) => "discord",
        Some(ChannelTarget::Email { .. }) => "email",
        None => "none",
    }
}

/// The `opened` notifications that fall within `cooldown_ms` of an earlier one that was not
/// itself suppressed, for the same channel and a shared monitor. Pure over the rows: every
/// node suppresses the same ones. `rows` are in `(created_at, id)` order.
fn cooldown_suppressed<'a>(
    rows: impl Iterator<Item = &'a Notification>,
    cooldown_ms: i64,
) -> BTreeSet<NotificationId> {
    let mut last_sent: BTreeMap<(ConfigDocId, MonitorId), i64> = BTreeMap::new();
    let mut out = BTreeSet::new();
    for n in rows.filter(|n| n.on == NotifyOn::Opened) {
        let within = n.monitor_ids.iter().any(|m| {
            last_sent
                .get(&(n.channel_id, *m))
                .is_some_and(|at| n.created_at.0 - at <= cooldown_ms)
        });
        if within {
            out.insert(n.notification_id.clone());
        } else {
            for m in &n.monitor_ids {
                last_sent.insert((n.channel_id, *m), n.created_at.0);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use meshuptime_domain::config_doc::{DocChange, DocType};
    use meshuptime_domain::notify::{MonitorSelector, backoff_ms, default_events};
    use meshuptime_domain::time::TimestampMs;
    use meshuptime_storage::contract::{doc_event, doc_identity, node_notifiers, notification};
    use meshuptime_storage::memory::MemoryStore;
    use meshuptime_storage::pack_alerting;
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    const T0: i64 = 1_800_000_000_000;
    const SEC: i64 = 1000;

    struct TestClock(AtomicI64);
    impl TestClock {
        fn set(&self, ms: i64) {
            self.0.store(ms, Ordering::SeqCst);
        }
    }
    impl Clock for TestClock {
        fn now(&self) -> TimestampMs {
            TimestampMs(self.0.load(Ordering::SeqCst))
        }
    }

    fn node(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    fn webhook(secret_ref: Option<&str>) -> ChannelSpec {
        ChannelSpec {
            name: "ops".into(),
            enabled: true,
            target: ChannelTarget::Webhook {
                url: "https://hooks.example.com/x".into(),
                secret_ref: secret_ref.map(str::to_string),
            },
            monitors: MonitorSelector::All,
            events: default_events(),
        }
    }

    fn slack(url_ref: &str) -> ChannelSpec {
        ChannelSpec {
            target: ChannelTarget::Slack {
                url_ref: url_ref.into(),
            },
            ..webhook(None)
        }
    }

    /// Records what it is asked to send; answers from a script, then with `fallback`.
    struct Fake {
        can: bool,
        script: Mutex<VecDeque<SendOutcome>>,
        fallback: SendOutcome,
        sent: Mutex<Vec<NotificationId>>,
        running: AtomicUsize,
        peak: AtomicUsize,
        hold: Duration,
        /// Sends for this channel never answer within the deadline.
        hang: Option<ConfigDocId>,
        /// Every send waits for a permit from this.
        gate: Option<Arc<tokio::sync::Notify>>,
    }

    impl Fake {
        fn new(fallback: SendOutcome) -> Arc<Fake> {
            Arc::new(Fake {
                can: true,
                script: Mutex::new(VecDeque::new()),
                fallback,
                sent: Mutex::new(Vec::new()),
                running: AtomicUsize::new(0),
                peak: AtomicUsize::new(0),
                hold: Duration::ZERO,
                hang: None,
                gate: None,
            })
        }
        fn delivered() -> Arc<Fake> {
            Fake::new(SendOutcome::Delivered {
                detail: "status 200".into(),
            })
        }
        fn retrying() -> Arc<Fake> {
            Fake::new(SendOutcome::Retry {
                detail: "status 503".into(),
                retry_after_ms: None,
            })
        }
        fn sent(&self) -> Vec<NotificationId> {
            self.sent.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl Provider for Fake {
        fn can_deliver(&self, _: &ChannelSpec) -> bool {
            self.can
        }
        async fn send(&self, n: &Notification, _: &ChannelSpec) -> SendOutcome {
            let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(now, Ordering::SeqCst);
            self.sent.lock().unwrap().push(n.notification_id.clone());
            if let Some(gate) = &self.gate {
                gate.notified().await;
            }
            if self.hang == Some(n.channel_id) {
                tokio::time::sleep(Duration::from_secs(3600)).await;
            }
            tokio::time::sleep(self.hold).await;
            self.running.fetch_sub(1, Ordering::SeqCst);
            self.script
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| self.fallback.clone())
        }
    }

    struct Owners(Mutex<Vec<NodeId>>);
    #[async_trait]
    impl OwnerSource for Owners {
        async fn candidates(&self) -> Vec<NodeId> {
            self.0.lock().unwrap().clone()
        }
    }
    fn owners(nodes: &[u128]) -> Arc<Owners> {
        Arc::new(Owners(Mutex::new(nodes.iter().map(|n| node(*n)).collect())))
    }

    async fn seed(store: &MemoryStore, writes: Vec<AlertingWrite>) {
        for batch in pack_alerting(writes).unwrap() {
            store.apply_alerting(&batch).await.unwrap();
        }
    }

    /// A live channel document.
    fn channel_doc(n: u128, spec: &ChannelSpec) -> Vec<AlertingWrite> {
        vec![
            AlertingWrite::InsertDoc(doc_identity(n, DocType::Channel)),
            AlertingWrite::InsertDocEvent(doc_event(
                1000 + n,
                n,
                10,
                DocChange::Set(spec.canonical_json().unwrap()),
            )),
        ]
    }

    fn insert(n: Notification) -> AlertingWrite {
        AlertingWrite::InsertNotification(n)
    }

    fn dispatcher(
        store: &Arc<MemoryStore>,
        me: u128,
        sees: &Arc<Owners>,
        provider: &Arc<Fake>,
        clock: &Arc<TestClock>,
    ) -> Arc<Dispatcher> {
        Arc::new(Dispatcher::new(
            store.clone(),
            sees.clone(),
            Providers::new(vec![provider.clone()]),
            node(me),
            clock.clone(),
            DispatchConfig::default(),
        ))
    }

    async fn attempts_of(store: &MemoryStore, n: &Notification) -> Vec<Attempt> {
        store
            .attempts(std::slice::from_ref(&n.notification_id))
            .await
            .unwrap()
            .into_iter()
            .map(Result::unwrap)
            .collect()
    }

    trait Ticked {
        /// One tick, then every send it started has finished.
        async fn ticked(&self);
    }
    impl Ticked for Arc<Dispatcher> {
        async fn ticked(&self) {
            self.tick().await;
            self.settle().await;
        }
    }

    fn clock_at(ms: i64) -> Arc<TestClock> {
        Arc::new(TestClock(AtomicI64::new(ms)))
    }

    #[tokio::test(start_paused = true)]
    async fn retries_back_off_then_die() {
        let store = Arc::new(MemoryStore::new());
        let n = notification(1, 1, T0);
        seed(&store, channel_doc(1, &webhook(None))).await;
        seed(&store, vec![insert(n.clone())]).await;
        let clock = clock_at(T0);
        let provider = Fake::retrying();
        let d = dispatcher(&store, 1, &owners(&[1]), &provider, &clock);
        let policy = DeliveryPolicy::default();

        let mut last_at = T0;
        for retry in 1..=8u32 {
            d.ticked().await;
            let attempts = attempts_of(&store, &n).await;
            assert_eq!(attempts.len(), retry as usize, "one send per due time");
            let state = delivery_state(n.created_at, &attempts, &policy);
            if retry == 8 {
                assert_eq!(state, DeliveryState::Dead);
                break;
            }
            let DeliveryState::Pending {
                due_at_ms,
                attempts: counted,
            } = state
            else {
                panic!("{state:?}");
            };
            assert_eq!(counted, retry);
            // The wait is the policy's backoff for this retry: half to all of 30 s * 2^(n-1).
            let full = ((30 * SEC) << (retry - 1)).min(3_600_000);
            let wait = due_at_ms - last_at;
            assert!(
                wait >= full / 2 && wait <= full,
                "retry {retry}: waited {wait}, {full}"
            );
            assert_eq!(wait, backoff_ms(retry, jitter_of(&attempts)));
            // Not due yet: nothing is sent.
            clock.set(due_at_ms - 1);
            d.ticked().await;
            assert_eq!(attempts_of(&store, &n).await.len(), retry as usize);
            clock.set(due_at_ms);
            last_at = due_at_ms;
        }
        // Dead: a day on, still nothing more is sent.
        clock.set(last_at + 24 * 3_600 * SEC);
        d.ticked().await;
        d.ticked().await;
        assert_eq!(provider.sent().len(), 8);
        assert_eq!(attempts_of(&store, &n).await.len(), 8);
    }

    /// The jitter seed `delivery_state` takes from the last attempt.
    fn jitter_of(attempts: &[Attempt]) -> u64 {
        let last = attempts
            .iter()
            .max_by_key(|a| (a.at, a.attempt_id))
            .unwrap();
        let mut seed = [0u8; 8];
        seed.copy_from_slice(&last.attempt_id.as_uuid().as_bytes()[8..16]);
        u64::from_be_bytes(seed)
    }

    /// A row's `created_at` is its writer's clock: a writer an hour ahead must not hold the
    /// first send back for an hour on a node whose clock is right. Retries still wait.
    #[tokio::test(start_paused = true)]
    async fn a_new_notification_is_due_at_once_whatever_its_writers_clock() {
        let store = Arc::new(MemoryStore::new());
        let n = notification(1, 1, T0 + 3_600 * SEC);
        seed(&store, channel_doc(1, &webhook(None))).await;
        seed(&store, vec![insert(n.clone())]).await;
        let clock = clock_at(T0);
        let provider = Fake::retrying();
        let d = dispatcher(&store, 1, &owners(&[1]), &provider, &clock);
        d.ticked().await;
        assert_eq!(provider.sent(), vec![n.notification_id.clone()]);
        // The retry is due at the attempt (this node's clock) plus its backoff.
        clock.set(T0 + 14 * SEC);
        d.ticked().await;
        assert_eq!(provider.sent().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_owner_delivers_and_a_departed_owner_is_replaced() {
        let store = Arc::new(MemoryStore::new());
        let n = notification(1, 1, T0);
        seed(&store, channel_doc(1, &webhook(None))).await;
        seed(&store, vec![insert(n.clone())]).await;
        seed(
            &store,
            (1..=3)
                .map(|i| AlertingWrite::PutNodeNotifiers(node_notifiers(i, &[], false, T0)))
                .collect(),
        )
        .await;
        let clock = clock_at(T0);
        let sees = owners(&[1, 2, 3]);
        let fakes: Vec<Arc<Fake>> = (0..3).map(|_| Fake::retrying()).collect();
        let nodes: Vec<Arc<Dispatcher>> = (1..=3u128)
            .map(|id| dispatcher(&store, id, &sees, &fakes[id as usize - 1], &clock))
            .collect();
        let key = n.notification_id.as_str().as_bytes();
        let all: Vec<NodeId> = (1..=3).map(node).collect();
        let first = owner(key, &all).unwrap();

        for d in &nodes {
            d.ticked().await;
        }
        let sent_by: Vec<usize> = fakes.iter().map(|f| f.sent().len()).collect();
        for (i, count) in sent_by.iter().enumerate() {
            assert_eq!(
                *count,
                usize::from(node(i as u128 + 1) == first),
                "node {}",
                i + 1
            );
        }

        // The owner leaves; the others stop seeing it. At the retry's due time the next node by
        // score delivers it, and only that one.
        let rest: Vec<NodeId> = all.iter().copied().filter(|x| *x != first).collect();
        let second = owner(key, &rest).unwrap();
        *sees.0.lock().unwrap() = rest;
        let state = delivery_state(
            n.created_at,
            &attempts_of(&store, &n).await,
            &DeliveryPolicy::default(),
        );
        let DeliveryState::Pending { due_at_ms, .. } = state else {
            panic!("{state:?}")
        };
        clock.set(due_at_ms);
        for (i, d) in nodes.iter().enumerate() {
            if node(i as u128 + 1) != first {
                d.ticked().await;
            }
        }
        for (i, f) in fakes.iter().enumerate() {
            let id = node(i as u128 + 1);
            let expected = usize::from(id == first) + usize::from(id == second);
            assert_eq!(f.sent().len(), expected, "node {}", i + 1);
        }
        assert_eq!(attempts_of(&store, &n).await.len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_node_holding_the_ref_may_own_a_channel() {
        let store = Arc::new(MemoryStore::new());
        let n = notification(1, 1, T0);
        seed(&store, channel_doc(1, &slack("ops"))).await;
        seed(&store, vec![insert(n.clone())]).await;
        // Node 2 alone holds the ref.
        seed(
            &store,
            vec![
                AlertingWrite::PutNodeNotifiers(node_notifiers(1, &[], false, 1)),
                AlertingWrite::PutNodeNotifiers(node_notifiers(2, &["ops"], false, 1)),
                AlertingWrite::PutNodeNotifiers(node_notifiers(3, &["other"], true, 1)),
            ],
        )
        .await;
        let clock = clock_at(T0);
        let sees = owners(&[1, 2, 3]);
        let mut cannot = Fake::delivered();
        Arc::get_mut(&mut cannot).unwrap().can = false;
        let holder = Fake::delivered();
        let d1 = dispatcher(&store, 1, &sees, &cannot, &clock);
        let d2 = dispatcher(&store, 2, &sees, &holder, &clock);
        let mut other = Fake::delivered();
        Arc::get_mut(&mut other).unwrap().can = false;
        let d3 = dispatcher(&store, 3, &sees, &other, &clock);
        for d in [&d1, &d3, &d2] {
            d.ticked().await;
        }
        assert!(cannot.sent().is_empty() && other.sent().is_empty());
        assert_eq!(holder.sent(), vec![n.notification_id.clone()]);
        assert_eq!(attempts_of(&store, &n).await.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn cooldown_suppresses_repeat_opens_but_not_recoveries() {
        let store = Arc::new(MemoryStore::new());
        seed(&store, channel_doc(1, &webhook(None))).await;
        let opened = |event: u128, at: i64| notification(event, 1, at);
        let mut recovery = notification(5, 1, T0 + 110 * SEC);
        recovery.on = NotifyOn::Resolved;
        recovery.payload.status = NotifyOn::Resolved;
        let rows = [
            opened(1, T0),
            opened(2, T0 + 100 * SEC),
            recovery.clone(),
            opened(3, T0 + 250 * SEC),
            // More than 300 s after the last one that went out (T0): goes out.
            opened(4, T0 + 400 * SEC),
        ];
        seed(&store, rows.iter().cloned().map(insert).collect()).await;
        let clock = clock_at(T0 + 500 * SEC);
        let provider = Fake::delivered();
        let d = dispatcher(&store, 1, &owners(&[1]), &provider, &clock);
        d.ticked().await;

        let sent: BTreeSet<NotificationId> = provider.sent().into_iter().collect();
        let expect: BTreeSet<NotificationId> = [&rows[0], &rows[2], &rows[4]]
            .iter()
            .map(|n| n.notification_id.clone())
            .collect();
        assert_eq!(sent, expect);
        for suppressed in [&rows[1], &rows[3]] {
            let attempts = attempts_of(&store, suppressed).await;
            assert_eq!(attempts.len(), 1);
            assert_eq!(attempts[0].outcome, Outcome::Suppressed);
            assert_eq!(attempts[0].node_id, node(1));
        }
        // Nothing more on later ticks.
        d.ticked().await;
        assert_eq!(provider.sent().len(), 3);
    }

    #[tokio::test(start_paused = true)]
    async fn rate_limit_defers_without_counting() {
        let store = Arc::new(MemoryStore::new());
        seed(&store, channel_doc(1, &webhook(None))).await;
        // Seven different alerts, all due, on one channel (distinct monitors: no cooldown).
        let rows: Vec<Notification> = (1..=7u128)
            .map(|i| {
                let mut n = notification(i, 1, T0 + i as i64);
                n.on = NotifyOn::Updated;
                n.payload.status = NotifyOn::Updated;
                n
            })
            .collect();
        seed(&store, rows.iter().cloned().map(insert).collect()).await;
        let clock = clock_at(T0 + 10 * SEC);
        let provider = Fake::delivered();
        let d = dispatcher(&store, 1, &owners(&[1]), &provider, &clock);

        d.ticked().await;
        assert_eq!(provider.sent().len(), 5, "a burst of five");
        d.ticked().await;
        assert_eq!(
            provider.sent().len(),
            5,
            "an empty bucket sends nothing more"
        );
        let mut deferred = 0;
        for n in &rows {
            let attempts = attempts_of(&store, n).await;
            if attempts.is_empty() {
                deferred += 1;
                assert_eq!(
                    delivery_state(n.created_at, &attempts, &DeliveryPolicy::default()),
                    DeliveryState::Pending {
                        due_at_ms: n.created_at.0,
                        attempts: 0
                    },
                    "a deferral is not an attempt"
                );
            }
        }
        assert_eq!(deferred, 2);

        // Three seconds is one token (20 a minute).
        clock.set(T0 + 13 * SEC);
        d.ticked().await;
        assert_eq!(provider.sent().len(), 6);
        clock.set(T0 + 16 * SEC);
        d.ticked().await;
        assert_eq!(provider.sent().len(), 7);
        let sent: BTreeSet<_> = provider.sent().into_iter().collect();
        assert_eq!(sent.len(), 7, "each notification once");
    }

    #[tokio::test(start_paused = true)]
    async fn at_most_eight_sends_run_at_once() {
        let store = Arc::new(MemoryStore::new());
        // Twelve notifications over three channels (four each: inside every burst).
        let mut writes = Vec::new();
        for c in 1..=3u128 {
            writes.extend(channel_doc(c, &webhook(None)));
        }
        let rows: Vec<Notification> = (1..=12u128)
            .map(|i| {
                let mut n = notification(i, i % 3 + 1, T0 + i as i64);
                n.on = NotifyOn::Updated;
                n.payload.status = NotifyOn::Updated;
                n
            })
            .collect();
        writes.extend(rows.iter().cloned().map(insert));
        seed(&store, writes).await;
        let clock = clock_at(T0 + 10 * SEC);
        let mut slow = Fake::delivered();
        Arc::get_mut(&mut slow).unwrap().hold = Duration::from_secs(5);
        let d = dispatcher(&store, 1, &owners(&[1]), &slow, &clock);
        d.ticked().await;
        assert_eq!(slow.sent().len(), 8);
        assert_eq!(slow.peak.load(Ordering::SeqCst), 8);
        d.ticked().await;
        assert_eq!(slow.sent().len(), 12);
        assert_eq!(slow.sent().into_iter().collect::<BTreeSet<_>>().len(), 12);
        assert!(slow.peak.load(Ordering::SeqCst) <= MAX_CONCURRENT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_deleted_or_disabled_channel_fails_its_notifications_and_an_unreadable_one_waits() {
        let store = Arc::new(MemoryStore::new());
        let mut disabled = webhook(None);
        disabled.enabled = false;
        seed(&store, channel_doc(2, &disabled)).await;
        // Channel 1 has no document here yet; channel 3 was deleted; channel 4 is a version
        // this build cannot parse (a newer release wrote it); channel 5's identity arrived
        // without its first version.
        seed(&store, channel_doc(3, &webhook(None))).await;
        seed(
            &store,
            vec![AlertingWrite::InsertDocEvent(doc_event(
                9,
                3,
                20,
                DocChange::Deleted,
            ))],
        )
        .await;
        let newer =
            webhook(None)
                .canonical_json()
                .unwrap()
                .replacen('{', r#"{"priority":"high","#, 1);
        assert!(ChannelSpec::parse_canonical(&newer).is_err());
        seed(
            &store,
            vec![
                AlertingWrite::InsertDoc(doc_identity(4, DocType::Channel)),
                AlertingWrite::InsertDocEvent(doc_event(1004, 4, 10, DocChange::Set(newer))),
                AlertingWrite::InsertDoc(doc_identity(5, DocType::Channel)),
            ],
        )
        .await;
        let rows: Vec<Notification> = (1..=5u128).map(|c| notification(c, c, T0)).collect();
        seed(&store, rows.iter().cloned().map(insert).collect()).await;
        let (recorder, metrics) = meshuptime_observability::build_recorder();
        let _local = ::metrics::set_default_local_recorder(&recorder);
        let clock = clock_at(T0 + SEC);
        let provider = Fake::delivered();
        let d = dispatcher(&store, 1, &owners(&[1]), &provider, &clock);
        d.ticked().await;
        clock.set(T0 + 2 * SEC);
        d.ticked().await;
        assert!(provider.sent().is_empty());
        // The unparsable version counts once, not on every tick.
        let invalid = "meshuptime_replicated_rows_invalid_total{table=\"config_doc_events\"} 1";
        assert!(metrics.render().contains(invalid), "{}", metrics.render());
        for (n, why) in rows.iter().zip([
            None,
            Some("channel disabled"),
            Some("channel removed"),
            None,
            None,
        ]) {
            let attempts = attempts_of(&store, n).await;
            match why {
                None => assert!(attempts.is_empty(), "{}: {attempts:?}", n.channel_id),
                Some(why) => {
                    assert_eq!(attempts.len(), 1);
                    assert_eq!(attempts[0].outcome, Outcome::Failed);
                    assert_eq!(attempts[0].detail, why);
                }
            }
        }

        // Once the channel's rows arrive, its notification goes out.
        seed(&store, channel_doc(1, &webhook(None))).await;
        clock.set(T0 + 3 * SEC);
        d.ticked().await;
        assert_eq!(provider.sent(), vec![rows[0].notification_id.clone()]);
    }

    /// Testing a channel before enabling it is the point of a test send: a disabled channel
    /// still gets its test notifications, and nothing else.
    #[tokio::test(start_paused = true)]
    async fn a_disabled_channel_still_gets_its_test_notifications() {
        let store = Arc::new(MemoryStore::new());
        let mut disabled = webhook(None);
        disabled.enabled = false;
        seed(&store, channel_doc(2, &disabled)).await;
        let test = Notification::for_test(
            ConfigDocId::from_uuid(Uuid::from_u128(2)),
            Uuid::from_u128(77),
            node(1),
            TimestampMs(T0),
            meshuptime_domain::notify::render_test(TimestampMs(T0)),
        );
        let opened = notification(1, 2, T0);
        seed(&store, vec![insert(test.clone()), insert(opened.clone())]).await;
        let clock = clock_at(T0 + SEC);
        let provider = Fake::delivered();
        let d = dispatcher(&store, 1, &owners(&[1]), &provider, &clock);
        d.ticked().await;

        assert_eq!(provider.sent(), vec![test.notification_id.clone()]);
        let tested = attempts_of(&store, &test).await;
        assert_eq!(tested.len(), 1);
        assert_eq!(tested[0].outcome, Outcome::Delivered);
        let failed = attempts_of(&store, &opened).await;
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].outcome, Outcome::Failed);
        assert_eq!(failed[0].detail, "channel disabled");
    }

    #[tokio::test(start_paused = true)]
    async fn outcomes_become_attempts_and_details_stay_short() {
        let store = Arc::new(MemoryStore::new());
        seed(&store, channel_doc(1, &webhook(None))).await;
        let mut rows: Vec<Notification> = (1..=3u128)
            .map(|i| {
                let mut n = notification(i, 1, T0 + i as i64);
                n.on = NotifyOn::Updated;
                n.payload.status = NotifyOn::Updated;
                n
            })
            .collect();
        rows.sort_by_key(|n| (n.created_at, n.notification_id.clone()));
        seed(&store, rows.iter().cloned().map(insert).collect()).await;
        let clock = clock_at(T0 + 10 * SEC);
        let provider = Fake::delivered();
        *provider.script.lock().unwrap() = VecDeque::from([
            SendOutcome::Delivered {
                detail: "d".repeat(500),
            },
            SendOutcome::Failed {
                detail: "status 400".into(),
            },
            SendOutcome::Retry {
                detail: "status 429".into(),
                retry_after_ms: Some(120_000),
            },
        ]);
        let d = dispatcher(&store, 1, &owners(&[1]), &provider, &clock);
        d.ticked().await;
        let mut by_outcome: BTreeMap<&str, Attempt> = BTreeMap::new();
        for n in &rows {
            for a in attempts_of(&store, n).await {
                by_outcome.insert(a.outcome.as_str(), a);
            }
        }
        assert_eq!(
            by_outcome["delivered"].detail.chars().count(),
            MAX_DETAIL_CHARS
        );
        assert_eq!(by_outcome["failed"].detail, "status 400");
        assert_eq!(by_outcome["retry"].retry_after_ms, Some(120_000));
        assert_eq!(by_outcome["retry"].node_id, node(1));
        // Delivered and failed are final; the retry waits at least the receiver's 120 s.
        clock.set(T0 + 100 * SEC);
        d.ticked().await;
        assert_eq!(provider.sent().len(), 3);
        clock.set(T0 + 131 * SEC);
        d.ticked().await;
        assert_eq!(provider.sent().len(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_attempt_write_is_retried_without_sending_again() {
        let store = Arc::new(MemoryStore::new());
        let n = notification(1, 1, T0);
        seed(&store, channel_doc(1, &webhook(None))).await;
        seed(&store, vec![insert(n.clone())]).await;
        let clock = clock_at(T0);
        let provider = Fake::delivered();
        let d = dispatcher(&store, 1, &owners(&[1]), &provider, &clock);
        store.set_write_failure(Some(meshuptime_storage::StorageError::Unavailable(
            "disk full".into(),
        )));
        for i in 0..4 {
            clock.set(T0 + i * SEC);
            d.ticked().await;
        }
        assert_eq!(provider.sent().len(), 1, "sent once while the write fails");
        assert!(attempts_of(&store, &n).await.is_empty());

        store.set_write_failure(None);
        clock.set(T0 + 5 * SEC);
        d.ticked().await;
        d.ticked().await;
        assert_eq!(
            provider.sent().len(),
            1,
            "the outcome is written, not resent"
        );
        let attempts = attempts_of(&store, &n).await;
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].outcome, Outcome::Delivered);
    }

    #[tokio::test(start_paused = true)]
    async fn a_hanging_channel_does_not_delay_another_and_is_not_sent_twice() {
        let store = Arc::new(MemoryStore::new());
        seed(&store, channel_doc(1, &webhook(None))).await;
        seed(&store, channel_doc(2, &webhook(None))).await;
        let (slow, quick) = (notification(1, 1, T0), notification(2, 2, T0));
        seed(&store, vec![insert(slow.clone()), insert(quick.clone())]).await;
        let clock = clock_at(T0 + SEC);
        let mut fake = Fake::delivered();
        Arc::get_mut(&mut fake).unwrap().hang = Some(slow.channel_id);
        let d = dispatcher(&store, 1, &owners(&[1]), &fake, &clock);

        d.tick().await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(
            attempts_of(&store, &quick).await.len(),
            1,
            "the other channel is delivered"
        );
        assert!(
            attempts_of(&store, &slow).await.is_empty(),
            "the hung send is still out"
        );
        for i in 2..6 {
            clock.set(T0 + i * SEC);
            d.tick().await;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(
            fake.sent().len(),
            2,
            "nothing is sent while it is in flight, or twice"
        );
        // At the deadline the hung send becomes a retry.
        tokio::time::sleep(SEND_DEADLINE).await;
        d.settle().await;
        let attempts = attempts_of(&store, &slow).await;
        assert_eq!(attempts.len(), 1);
        assert_eq!(attempts[0].outcome, Outcome::Retry);
    }

    /// A store that counts the notifications whose attempts are read.
    struct Counting {
        inner: Arc<MemoryStore>,
        attempt_reads: AtomicUsize,
        /// When set, the second `node_notifiers` call first releases the gated provider, then
        /// waits until this notification's attempt has been written.
        release: Option<(Arc<tokio::sync::Notify>, NotificationId)>,
        notifier_calls: AtomicUsize,
    }

    #[async_trait]
    impl AlertingState for Counting {
        async fn apply_alerting(
            &self,
            w: &[AlertingWrite],
        ) -> Result<meshuptime_storage::WriteReceipt, meshuptime_storage::StorageError> {
            self.inner.apply_alerting(w).await
        }
        async fn incident(
            &self,
            id: meshuptime_domain::ids::IncidentId,
        ) -> Result<
            Option<meshuptime_storage::Loaded<meshuptime_domain::incident::IncidentIdentity>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.incident(id).await
        }
        async fn incidents(
            &self,
            after: Option<String>,
            limit: u32,
        ) -> Result<
            meshuptime_storage::KeysetPage<meshuptime_domain::incident::IncidentIdentity, String>,
            meshuptime_storage::StorageError,
        > {
            self.inner.incidents(after, limit).await
        }
        async fn incident_events(
            &self,
            ids: &[meshuptime_domain::ids::IncidentId],
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_domain::incident::IncidentEvent>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.incident_events(ids).await
        }
        async fn incident_events_since(
            &self,
            after: Option<(i64, meshuptime_domain::ids::IncidentEventId)>,
            limit: u32,
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_domain::incident::IncidentEvent>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.incident_events_since(after, limit).await
        }
        async fn config_docs(
            &self,
            t: DocType,
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_domain::config_doc::ConfigDocIdentity>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.config_docs(t).await
        }
        async fn config_doc_events(
            &self,
            docs: &[ConfigDocId],
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_domain::config_doc::ConfigDocEvent>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.config_doc_events(docs).await
        }
        async fn config_doc_heads(
            &self,
            t: DocType,
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_storage::DocHead>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.config_doc_heads(t).await
        }
        async fn config_doc_head(
            &self,
            t: DocType,
            id: ConfigDocId,
        ) -> Result<
            Option<meshuptime_storage::Loaded<meshuptime_storage::DocHead>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.config_doc_head(t, id).await
        }
        async fn config_doc_counts(
            &self,
            t: DocType,
        ) -> Result<meshuptime_storage::DocCounts, meshuptime_storage::StorageError> {
            self.inner.config_doc_counts(t).await
        }
        async fn notifications_since(
            &self,
            after: Option<(i64, NotificationId)>,
            limit: u32,
        ) -> Result<Vec<meshuptime_storage::Loaded<Notification>>, meshuptime_storage::StorageError>
        {
            self.inner.notifications_since(after, limit).await
        }
        async fn notifications_before(
            &self,
            before: Option<(i64, NotificationId)>,
            limit: u32,
        ) -> Result<Vec<meshuptime_storage::Loaded<Notification>>, meshuptime_storage::StorageError>
        {
            self.inner.notifications_before(before, limit).await
        }
        async fn notification(
            &self,
            id: &NotificationId,
        ) -> Result<
            Option<meshuptime_storage::Loaded<Notification>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.notification(id).await
        }
        async fn attempts(
            &self,
            ids: &[NotificationId],
        ) -> Result<Vec<meshuptime_storage::Loaded<Attempt>>, meshuptime_storage::StorageError>
        {
            self.attempt_reads.fetch_add(ids.len(), Ordering::SeqCst);
            self.inner.attempts(ids).await
        }
        async fn node_notifiers(
            &self,
        ) -> Result<Vec<meshuptime_storage::Loaded<NodeNotifiers>>, meshuptime_storage::StorageError>
        {
            let call = self.notifier_calls.fetch_add(1, Ordering::SeqCst);
            if let (1, Some((gate, id))) = (call, &self.release) {
                gate.notify_one();
                for _ in 0..50 {
                    if !self
                        .inner
                        .attempts(std::slice::from_ref(id))
                        .await?
                        .is_empty()
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
            }
            self.inner.node_notifiers().await
        }
    }

    #[tokio::test(start_paused = true)]
    async fn settled_notifications_cost_no_attempt_reads_and_a_requeue_waits_for_the_full_rescan() {
        let mem = Arc::new(MemoryStore::new());
        seed(&mem, channel_doc(1, &webhook(None))).await;
        let rows: Vec<Notification> = (1..=3u128)
            .map(|i| {
                let mut n = notification(i, 1, T0 + i as i64);
                n.on = NotifyOn::Updated;
                n.payload.status = NotifyOn::Updated;
                n
            })
            .collect();
        // 1 is delivered, 2 failed; 3 waits an hour for its retry.
        seed(&mem, rows.iter().cloned().map(insert).collect()).await;
        let at = |n: u128, id: &Notification, when: i64, o: Outcome| {
            AlertingWrite::InsertAttempt(meshuptime_storage::contract::attempt(
                n,
                &id.notification_id,
                when,
                o,
            ))
        };
        let mut hour = meshuptime_storage::contract::attempt(
            4,
            &rows[2].notification_id,
            T0 + 10,
            Outcome::Retry,
        );
        hour.retry_after_ms = Some(3_600 * SEC);
        seed(
            &mem,
            vec![
                at(1, &rows[0], T0 + 10, Outcome::Delivered),
                at(2, &rows[1], T0 + 10, Outcome::Failed),
                AlertingWrite::InsertAttempt(hour),
            ],
        )
        .await;
        let store = Arc::new(Counting {
            inner: mem.clone(),
            attempt_reads: AtomicUsize::new(0),
            release: None,
            notifier_calls: AtomicUsize::new(0),
        });
        let clock = clock_at(T0 + 10 * SEC);
        let provider = Fake::delivered();
        let d = Arc::new(Dispatcher::new(
            store.clone(),
            owners(&[1]),
            Providers::new(vec![provider.clone()]),
            node(1),
            clock.clone(),
            DispatchConfig::default(),
        ));
        let reads = || store.attempt_reads.load(Ordering::SeqCst);

        d.ticked().await;
        assert_eq!(
            reads(),
            3,
            "the first scan reads every notification's attempts"
        );
        clock.set(T0 + 11 * SEC);
        d.ticked().await;
        assert_eq!(reads(), 4, "only the unsettled one is read again");

        // A row written later is found without a full scan.
        let mut fresh = notification(9, 1, T0 + 11 * SEC);
        fresh.on = NotifyOn::Updated;
        fresh.payload.status = NotifyOn::Updated;
        seed(&mem, vec![insert(fresh.clone())]).await;
        clock.set(T0 + 12 * SEC);
        d.ticked().await;
        assert_eq!(provider.sent(), vec![fresh.notification_id.clone()]);

        // A requeue of the failed one waits for the next full rescan (5 minutes).
        seed(
            &mem,
            vec![at(3, &rows[1], T0 + 20 * SEC, Outcome::Requeued)],
        )
        .await;
        clock.set(T0 + 100 * SEC);
        d.ticked().await;
        assert_eq!(provider.sent().len(), 1);
        clock.set(T0 + 10 * SEC + 301 * SEC);
        d.ticked().await;
        assert_eq!(provider.sent().len(), 2);
        assert_eq!(provider.sent()[1], rows[1].notification_id);
    }

    #[tokio::test(start_paused = true)]
    async fn a_candidate_without_a_fresh_row_never_owns() {
        let all: Vec<NodeId> = (1..=3).map(node).collect();
        // A notification that node 2 would own if every candidate counted.
        let n = (1..200u128)
            .map(|e| notification(e, 1, T0))
            .find(|n| owner(n.notification_id.as_str().as_bytes(), &all) == Some(node(2)))
            .unwrap();
        let run = |rows: Vec<AlertingWrite>| {
            let n = n.clone();
            async move {
                let store = Arc::new(MemoryStore::new());
                seed(&store, channel_doc(1, &webhook(None))).await;
                seed(&store, vec![insert(n)]).await;
                seed(&store, rows).await;
                let clock = clock_at(T0 + 3_600 * SEC);
                let fake = Fake::delivered();
                let d = dispatcher(&store, 1, &owners(&[1, 2, 3]), &fake, &clock);
                d.ticked().await;
                fake.sent().len()
            }
        };
        let put =
            |n: u128, at: i64| AlertingWrite::PutNodeNotifiers(node_notifiers(n, &[], false, at));
        let now = T0 + 3_600 * SEC;
        // No row: node 2 is not eligible, node 1 delivers.
        assert_eq!(run(vec![]).await, 1);
        // A row from a minute ago: node 2 owns it and node 1 leaves it be.
        assert_eq!(run(vec![put(2, now - 60 * SEC)]).await, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_send_that_finishes_during_a_pass_is_not_sent_again() {
        let mem = Arc::new(MemoryStore::new());
        let n = notification(1, 1, T0);
        seed(&mem, channel_doc(1, &webhook(None))).await;
        seed(&mem, vec![insert(n.clone())]).await;
        let gate = Arc::new(tokio::sync::Notify::new());
        let mut fake = Fake::delivered();
        Arc::get_mut(&mut fake).unwrap().gate = Some(gate.clone());
        let store = Arc::new(Counting {
            inner: mem.clone(),
            attempt_reads: AtomicUsize::new(0),
            release: Some((gate, n.notification_id.clone())),
            notifier_calls: AtomicUsize::new(0),
        });
        let clock = clock_at(T0 + SEC);
        let d = Arc::new(Dispatcher::new(
            store,
            owners(&[1]),
            Providers::new(vec![fake.clone()]),
            node(1),
            clock,
            DispatchConfig::default(),
        ));
        d.tick().await;
        // The second pass reads the attempts (none yet); while it reads the node rows the
        // send finishes and records itself.
        d.tick().await;
        d.settle().await;
        assert_eq!(fake.sent().len(), 1, "sent once");
        assert_eq!(attempts_of(&mem, &n).await.len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_outage_pauses_sending_instead_of_dropping_outcomes() {
        let store = Arc::new(MemoryStore::new());
        let mut writes = Vec::new();
        for c in 1..=10u128 {
            writes.extend(channel_doc(c, &webhook(None)));
            writes.push(insert(notification(c, c, T0)));
        }
        seed(&store, writes).await;
        let clock = clock_at(T0 + SEC);
        let provider = Fake::delivered();
        let d = Arc::new(Dispatcher::new(
            store.clone(),
            owners(&[1]),
            Providers::new(vec![provider.clone()]),
            node(1),
            clock.clone(),
            DispatchConfig {
                max_unrecorded: 3,
                ..DispatchConfig::default()
            },
        ));
        store.set_write_failure(Some(meshuptime_storage::StorageError::Unavailable(
            "disk full".into(),
        )));
        for i in 0..6 {
            clock.set(T0 + (1 + i) * SEC);
            d.ticked().await;
            assert!(d.unrecorded_len() <= 3, "bounded: {}", d.unrecorded_len());
        }
        let sent = provider.sent();
        let unique: BTreeSet<_> = sent.iter().cloned().collect();
        assert_eq!(sent.len(), unique.len(), "nothing is sent twice");
        assert_eq!(sent.len(), 3, "sending paused at the cap");

        store.set_write_failure(None);
        for i in 0..20 {
            clock.set(T0 + (10 + i) * SEC);
            d.ticked().await;
        }
        let sent = provider.sent();
        let unique: BTreeSet<_> = sent.iter().cloned().collect();
        assert_eq!(
            (sent.len(), unique.len()),
            (10, 10),
            "every one exactly once"
        );
        assert_eq!(d.unrecorded_len(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_peer_is_fresh_while_its_row_keeps_changing_whatever_its_clock_says() {
        let all: Vec<NodeId> = (1..=2).map(node).collect();
        // A notification node 2 owns whenever it is eligible.
        let n = (1..200u128)
            .map(|e| notification(e, 1, T0))
            .find(|n| owner(n.notification_id.as_str().as_bytes(), &all) == Some(node(2)))
            .unwrap();
        let store = Arc::new(MemoryStore::new());
        seed(&store, channel_doc(1, &webhook(None))).await;
        seed(&store, vec![insert(n.clone())]).await;
        let start = T0 + 3_600 * SEC;
        let clock = clock_at(start);
        let fake = Fake::delivered();
        let d = dispatcher(&store, 1, &owners(&[1, 2]), &fake, &clock);
        // Node 2's clock is an hour slow; it publishes every four minutes.
        let publish = |slow_ms: i64| {
            let store = store.clone();
            async move {
                seed(
                    &store,
                    vec![AlertingWrite::PutNodeNotifiers(node_notifiers(
                        2,
                        &[],
                        false,
                        slow_ms,
                    ))],
                )
                .await;
            }
        };
        publish(T0 + 1).await;
        d.ticked().await;
        assert!(
            fake.sent().is_empty(),
            "fresh from first sight, despite the skew"
        );
        for minutes in [4, 8, 12] {
            clock.set(start + minutes * 60 * SEC);
            publish(T0 + 1 + minutes * 60 * SEC).await;
            d.ticked().await;
            assert!(fake.sent().is_empty(), "still publishing at {minutes} min");
        }
        // It stops: still fresh for five minutes of local time, then stale.
        clock.set(start + 16 * 60 * SEC);
        d.ticked().await;
        assert!(fake.sent().is_empty());
        clock.set(start + 17 * 60 * SEC + 1);
        d.ticked().await;
        assert_eq!(
            fake.sent().len(),
            1,
            "stale after five minutes without a change"
        );
    }
}
