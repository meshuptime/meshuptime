//! Channels and notifications for the API (design Part A §A4-A6).
//!
//! A channel is a replicated config document: an identity row plus append-only `set` and
//! `deleted` events, reduced to the latest `set` by `(clock, event id)`. The id of the live
//! `set` event is the channel's ETag. A spec holds only secret *refs*; the secrets stay in
//! node-local files and are never read here, so nothing in a view can leak one.
//!
//! A keyed create derives the document id, and its first event's id, from the key, so a
//! replay (even on another node) finds what the first request wrote, and a retry on another
//! node before that replicated writes the same rows. A notification is an outbox row the dispatcher
//! delivers; the service lists them with the state their attempts fold to and requeues dead
//! or failed ones by appending a `requeued` attempt.

use crate::channels::{live_channel, load_channel_events};
use crate::errors::{read_error, write_error};
use crate::locks::KeyedLocks;
use crate::ports::{Clock, IdGenerator};
use crate::{
    AppError, RequestContext, keyed_config_doc_event_id, keyed_config_doc_id,
    keyed_test_request_id, op_id,
};
use meshuptime_domain::config_doc::{
    ConfigDocEvent, ConfigDocIdentity, DocChange, DocState, DocType, reduce_doc,
};
use meshuptime_domain::ids::{ConfigDocEventId, ConfigDocId, IncidentId, NodeId, NotificationId};
use meshuptime_domain::monitor::Author;
use meshuptime_domain::notify::{
    Attempt, ChannelSpec, DeliveryPolicy, DeliveryState, NodeNotifiers, Notification,
    NotificationSource, NotifyOn, Outcome, Payload, delivery_state, holds,
};
use meshuptime_domain::time::{RevisionClock, TimestampMs, next_clock};
use meshuptime_storage::{AlertingState, AlertingWrite, StorageError, pack_alerting};
use std::collections::BTreeMap;
use std::sync::Arc;
use uuid::Uuid;

/// Listing reaches back this far.
const WINDOW_MS: i64 = 7 * 24 * 60 * 60 * 1000;
/// Outbox rows one storage read fetches while a listing scans.
const SCAN_CHUNK: u32 = 200;

fn invalid(message: String) -> AppError {
    let field = [
        "name",
        // The longer names first: "url" is inside "url_ref".
        "secret_ref",
        "url_ref",
        "url",
        "address",
        "events",
        "monitors",
    ]
    .into_iter()
    .find(|f| message.contains(f))
    .unwrap_or("channel");
    AppError::InvalidInput { field, message }
}

fn clock_error(e: impl std::fmt::Display) -> AppError {
    AppError::Internal(format!("channel clock: {e}"))
}

fn valid<T>(rows: Vec<Result<T, meshuptime_storage::InvalidRow>>) -> Vec<T> {
    rows.into_iter().filter_map(Result::ok).collect()
}

/// Packing's rejections are storage-crate validation messages and safe to show; the store's
/// own errors may carry SQL and go through `write_error`.
async fn write(
    store: &dyn AlertingState,
    writes: Vec<AlertingWrite>,
    resource: impl std::fmt::Display + Copy,
) -> Result<bool, AppError> {
    let batches = pack_alerting(writes).map_err(|e| match e {
        StorageError::Rejected(m) => invalid(m),
        other => write_error(other, resource),
    })?;
    let mut applied = false;
    for batch in batches {
        applied |= store
            .apply_alerting(&batch)
            .await
            .map_err(|e| write_error(e, resource))?
            .applied;
    }
    Ok(applied)
}

#[derive(Clone, Debug)]
pub struct ChannelCreated {
    pub view: ChannelView,
    /// False for a keyed replay. True when this request wrote the first `set`, which includes
    /// completing an identity that replicated here without it.
    pub created: bool,
}

/// A queued test notification.
#[derive(Clone, Debug)]
pub struct TestQueued {
    pub id: NotificationId,
    /// False for a keyed replay that found the notification already written.
    pub created: bool,
}

/// A channel as the API shows it. The spec carries secret refs only.
#[derive(Clone, Debug)]
pub struct ChannelView {
    pub id: ConfigDocId,
    pub spec: ChannelSpec,
    /// The id of the event that set this version.
    pub etag: ConfigDocEventId,
    pub created_at: TimestampMs,
    pub updated_at: TimestampMs,
    /// Nodes whose published notifier row covers this channel (they hold the secret ref, or
    /// have SMTP), in node id order. This is a stateless read of the rows as last published:
    /// the dispatcher also requires that it has seen the row change recently, which only its
    /// own observation can judge, so a node listed here may still be skipped for a stale row.
    pub deliverable_by: Vec<NodeId>,
}

pub struct ChannelService {
    store: Arc<dyn AlertingState>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
    locks: KeyedLocks,
}

impl ChannelService {
    pub fn new(
        store: Arc<dyn AlertingState>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> ChannelService {
        ChannelService {
            store,
            clock,
            ids,
            locks: KeyedLocks::new(),
        }
    }

    /// Creates a channel (`Idempotency-Key` makes the document id deterministic, so a replay
    /// returns the channel it created).
    pub async fn create(
        &self,
        ctx: &RequestContext,
        spec: ChannelSpec,
    ) -> Result<ChannelCreated, AppError> {
        let json = spec.canonical_json().map_err(|e| invalid(e.to_string()))?;
        let keyed = keyed_config_doc_id(ctx);
        let id = keyed.unwrap_or_else(|| self.ids.config_doc_id());
        // A keyed create's first `set` has a keyed id too: a retry on another node before the
        // first write replicated writes the same row (the same ETag), never a second version.
        let event_id = keyed_config_doc_event_id(ctx, id);
        let _guard = match keyed {
            Some(k) => Some(self.locks.lock(&format!("channel-key:{k}")).await),
            None => None,
        };
        let existing = self.load(id).await?;
        if let Some((identity, events)) = &existing {
            // The same key, a different request.
            if identity.doc_type != DocType::Channel || identity.created_op != op_id(ctx) {
                return Err(AppError::IdempotencyKeyReused);
            }
            let first = event_id.and_then(|k| events.iter().find(|e| e.event_id == k));
            if let Some(first) = first {
                if first.change != DocChange::Set(json) {
                    return Err(AppError::IdempotencyKeyReused);
                }
                let view = self
                    .view_of(identity, events)
                    .await?
                    .ok_or(AppError::NotFound)?;
                return Ok(ChannelCreated {
                    view,
                    created: false,
                });
            }
        }
        // New, or an identity whose first event has not arrived: write what is missing, after
        // every event already stored.
        let now = self.clock.now();
        let write_identity = existing.is_none();
        let (identity, mut events) = existing.unwrap_or_else(|| {
            let identity = ConfigDocIdentity {
                doc_id: id,
                doc_type: DocType::Channel,
                created_at: now,
                created_by_node: ctx.node_id,
                created_by: ctx.principal.clone(),
                created_op: op_id(ctx),
            };
            (identity, Vec::new())
        });
        let event = self.event(ctx, id, &events, event_id, DocChange::Set(json), now)?;
        let mut writes = Vec::new();
        if write_identity {
            writes.push(AlertingWrite::InsertDoc(identity.clone()));
        }
        writes.push(AlertingWrite::InsertDocEvent(event.clone()));
        write(&*self.store, writes, id).await?;
        events.push(event);
        let view = self
            .view_of(&identity, &events)
            .await?
            .ok_or(AppError::NotFound)?;
        Ok(ChannelCreated {
            view,
            created: true,
        })
    }

    pub async fn get(&self, id: ConfigDocId) -> Result<ChannelView, AppError> {
        let (identity, events) = self.load(id).await?.ok_or(AppError::NotFound)?;
        self.view_of(&identity, &events)
            .await?
            .ok_or(AppError::NotFound)
    }

    /// Live channels by document id, strictly after `after`; the second value is the cursor
    /// for the next page (`None` on the last).
    pub async fn list(
        &self,
        after: Option<ConfigDocId>,
        limit: usize,
    ) -> Result<(Vec<ChannelView>, Option<ConfigDocId>), AppError> {
        let notifiers = self.notifiers().await?;
        let mut live: Vec<ChannelView> = load_channel_events(&*self.store)
            .await?
            .iter()
            .filter(|(doc, _)| after.is_none_or(|a| doc.doc_id > a))
            .filter_map(|(doc, events)| {
                live_channel(doc, events).map(|live| view(doc, live, &notifiers))
            })
            .collect();
        live.sort_by_key(|v| v.id);
        let more = live.len() > limit;
        live.truncate(limit);
        let next = if more {
            live.last().map(|v| v.id)
        } else {
            None
        };
        Ok((live, next))
    }

    /// Replaces the spec; `if_match` is the ETag the caller last saw.
    pub async fn replace(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        spec: ChannelSpec,
        if_match: Option<ConfigDocEventId>,
    ) -> Result<ChannelView, AppError> {
        let json = spec.canonical_json().map_err(|e| invalid(e.to_string()))?;
        let _guard = self.locks.lock(&format!("channel:{id}")).await;
        let (identity, events) = self.writable(id, if_match).await?;
        let event = self.event(
            ctx,
            id,
            &events,
            None,
            DocChange::Set(json),
            self.clock.now(),
        )?;
        write(
            &*self.store,
            vec![AlertingWrite::InsertDocEvent(event.clone())],
            id,
        )
        .await?;
        let mut events = events;
        events.push(event);
        self.view_of(&identity, &events)
            .await?
            .ok_or(AppError::NotFound)
    }

    /// Deletes the channel (terminal: the document id is never reused).
    pub async fn delete(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        if_match: Option<ConfigDocEventId>,
    ) -> Result<(), AppError> {
        let _guard = self.locks.lock(&format!("channel:{id}")).await;
        let (_, events) = self.writable(id, if_match).await?;
        let event = self.event(ctx, id, &events, None, DocChange::Deleted, self.clock.now())?;
        write(&*self.store, vec![AlertingWrite::InsertDocEvent(event)], id)
            .await
            .map(|_| ())
    }

    /// Queues a test notification for the channel; the dispatcher delivers it like any other.
    /// With a key, a replay queues the same notification.
    pub async fn test(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
    ) -> Result<TestQueued, AppError> {
        let channel = self.get(id).await?;
        let now = self.clock.now();
        let request_id = keyed_test_request_id(ctx, id).unwrap_or_else(Uuid::now_v7);
        let payload = Payload {
            title: "Test notification".into(),
            text: format!("Test notification from meshuptime: {}", channel.spec.name),
            status: NotifyOn::Test,
            incident_id: None,
            occurred_at: now,
        };
        let n = Notification::for_test(id, request_id, ctx.node_id, now, payload);
        let nid = n.notification_id.clone();
        let created = write(
            &*self.store,
            vec![AlertingWrite::InsertNotification(n)],
            &nid,
        )
        .await?;
        Ok(TestQueued { id: nid, created })
    }

    /// The identity and events as stored; `None` for an unknown id or another document type.
    async fn load(
        &self,
        id: ConfigDocId,
    ) -> Result<Option<(ConfigDocIdentity, Vec<ConfigDocEvent>)>, AppError> {
        let docs = self
            .store
            .config_docs(DocType::Channel)
            .await
            .map_err(read_error)?;
        let Some(identity) = valid(docs).into_iter().find(|d| d.doc_id == id) else {
            return Ok(None);
        };
        let events = valid(
            self.store
                .config_doc_events(&[id])
                .await
                .map_err(read_error)?,
        );
        Ok(Some((identity, events)))
    }

    /// A live channel's identity and events, provided `if_match` (when given) is its ETag.
    async fn writable(
        &self,
        id: ConfigDocId,
        if_match: Option<ConfigDocEventId>,
    ) -> Result<(ConfigDocIdentity, Vec<ConfigDocEvent>), AppError> {
        let (identity, events) = self.load(id).await?.ok_or(AppError::NotFound)?;
        let DocState::Live { event_id, .. } = reduce_doc(&events) else {
            return Err(AppError::NotFound);
        };
        if let Some(expected) = if_match
            && expected != event_id
        {
            return Err(AppError::EtagMismatch {
                current: event_id.to_string(),
            });
        }
        Ok((identity, events))
    }

    /// A new event whose clock follows every known one (the users' rule); `event_id` when
    /// given (a keyed create's first `set`), else a fresh id.
    fn event(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        known: &[ConfigDocEvent],
        event_id: Option<ConfigDocEventId>,
        change: DocChange,
        now: TimestampMs,
    ) -> Result<ConfigDocEvent, AppError> {
        let parent: Option<RevisionClock> = known.iter().map(|e| e.clock).max();
        Ok(ConfigDocEvent {
            event_id: event_id.unwrap_or_else(|| self.ids.config_doc_event_id()),
            doc_id: id,
            clock: next_clock(parent, now).map_err(clock_error)?,
            change,
            author: Author {
                node_id: ctx.node_id,
                principal: ctx.principal.clone(),
            },
            created_at: now,
        })
    }

    async fn notifiers(&self) -> Result<Vec<NodeNotifiers>, AppError> {
        Ok(valid(
            self.store.node_notifiers().await.map_err(read_error)?,
        ))
    }

    async fn view_of(
        &self,
        identity: &ConfigDocIdentity,
        events: &[ConfigDocEvent],
    ) -> Result<Option<ChannelView>, AppError> {
        let notifiers = self.notifiers().await?;
        Ok(live_channel(identity, events).map(|live| view(identity, live, &notifiers)))
    }
}

fn view(
    identity: &ConfigDocIdentity,
    (etag, updated_at, spec): (ConfigDocEventId, TimestampMs, ChannelSpec),
    notifiers: &[NodeNotifiers],
) -> ChannelView {
    let mut deliverable_by: Vec<NodeId> = notifiers
        .iter()
        .filter(|n| holds(&spec.target, n))
        .map(|n| n.node_id)
        .collect();
    deliverable_by.sort();
    ChannelView {
        id: identity.doc_id,
        spec,
        etag,
        created_at: identity.created_at,
        updated_at,
        deliverable_by,
    }
}

/// Where a notification is in its delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationState {
    Pending,
    Delivered,
    Failed,
    Dead,
    Suppressed,
}

impl From<DeliveryState> for NotificationState {
    fn from(s: DeliveryState) -> Self {
        match s {
            DeliveryState::Delivered => NotificationState::Delivered,
            DeliveryState::Failed => NotificationState::Failed,
            DeliveryState::Dead => NotificationState::Dead,
            DeliveryState::Suppressed => NotificationState::Suppressed,
            DeliveryState::Pending { .. } => NotificationState::Pending,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct NotificationFilter {
    pub state: Option<NotificationState>,
    pub channel: Option<ConfigDocId>,
    /// Only notifications of this event (`test` for test sends).
    pub on: Option<NotifyOn>,
    /// Only notifications of this announcement's publication.
    pub announcement: Option<ConfigDocId>,
}

/// Which end of the window a listing starts from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotificationOrder {
    /// By `(created_at, id)` ascending.
    #[default]
    Oldest,
    /// By `(created_at, id)` descending.
    Newest,
}

#[derive(Clone, Debug)]
pub struct NotificationView {
    pub id: NotificationId,
    pub channel_id: ConfigDocId,
    pub on: NotifyOn,
    /// The incident of an incident's notification.
    pub incident_id: Option<IncidentId>,
    /// The announcement of an announcement's notification.
    pub announcement_id: Option<ConfigDocId>,
    pub created_at: TimestampMs,
    pub state: NotificationState,
    /// Attempt rows written so far, requeues included.
    pub attempts: usize,
    /// The detail of the latest attempt, if there is one.
    pub last_detail: Option<String>,
    /// When a pending notification is next due: `now` for one with no retry since it was
    /// created or requeued (it goes out at its owner's next pass, whatever the row's
    /// `created_at`, which is its writer's clock), else when its backoff ends.
    pub next_attempt_at: Option<TimestampMs>,
}

/// A listing position: the `(created_at_ms, id)` of the last row returned.
pub type NotificationPosition = (i64, NotificationId);

pub struct NotificationService {
    store: Arc<dyn AlertingState>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
    locks: KeyedLocks,
}

fn announcement_of(n: &Notification) -> Option<ConfigDocId> {
    match n.source {
        NotificationSource::Announcement {
            announcement_id, ..
        } => Some(announcement_id),
        NotificationSource::Incident { .. } | NotificationSource::Test { .. } => None,
    }
}

fn notification_view(n: &Notification, attempts: &[Attempt], now: TimestampMs) -> NotificationView {
    let state = delivery_state(n.created_at, attempts, &DeliveryPolicy::default());
    let last = attempts.iter().max_by_key(|a| (a.at, a.attempt_id));
    NotificationView {
        id: n.notification_id.clone(),
        channel_id: n.channel_id,
        on: n.on,
        incident_id: match n.source {
            NotificationSource::Incident { incident_id, .. } => Some(incident_id),
            NotificationSource::Test { .. } | NotificationSource::Announcement { .. } => None,
        },
        announcement_id: announcement_of(n),
        created_at: n.created_at,
        state: state.into(),
        attempts: attempts.len(),
        last_detail: last.map(|a| a.detail.clone()),
        next_attempt_at: match state {
            // Sent at once, as the dispatcher does (`DeliveryState::is_due`).
            DeliveryState::Pending { attempts: 0, .. } => Some(now),
            DeliveryState::Pending { due_at_ms, .. } => Some(TimestampMs(due_at_ms)),
            _ => None,
        },
    }
}

impl NotificationService {
    pub fn new(
        store: Arc<dyn AlertingState>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> NotificationService {
        NotificationService {
            store,
            clock,
            ids,
            locks: KeyedLocks::new(),
        }
    }

    /// Notifications of the last 7 days that match `filter`, in `order`, strictly after
    /// `after` (the position of the previous page's last row, in that order: newest first
    /// pages go on with older rows). The second value is the position to resume from, `None`
    /// on the last page.
    pub async fn list(
        &self,
        filter: NotificationFilter,
        order: NotificationOrder,
        after: Option<NotificationPosition>,
        limit: usize,
    ) -> Result<(Vec<NotificationView>, Option<NotificationPosition>), AppError> {
        let nil = NotificationId::parse(&"0".repeat(32))
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let now = self.clock.now();
        let window_start = now.0 - WINDOW_MS;
        let mut position = match order {
            NotificationOrder::Oldest => Some(after.unwrap_or((window_start, nil))),
            NotificationOrder::Newest => after,
        };
        let mut out: Vec<(NotificationView, NotificationPosition)> = Vec::new();
        loop {
            let page = match order {
                NotificationOrder::Oldest => {
                    self.store
                        .notifications_since(position.clone(), SCAN_CHUNK)
                        .await
                }
                NotificationOrder::Newest => {
                    self.store
                        .notifications_before(position.clone(), SCAN_CHUNK)
                        .await
                }
            }
            .map_err(read_error)?;
            let full = page.len() >= SCAN_CHUNK as usize;
            let rows = valid(page);
            let Some(last) = rows.last() else {
                break;
            };
            position = Some((last.created_at.0, last.notification_id.clone()));
            // Newest first, the window ends the scan; oldest first, it is where it starts.
            let past_window = last.created_at.0 < window_start;
            let wanted: Vec<&Notification> = rows
                .iter()
                .filter(|n| order == NotificationOrder::Oldest || n.created_at.0 >= window_start)
                .filter(|n| filter.channel.is_none_or(|c| n.channel_id == c))
                .filter(|n| filter.on.is_none_or(|on| n.on == on))
                .filter(|n| {
                    filter
                        .announcement
                        .is_none_or(|a| announcement_of(n) == Some(a))
                })
                .collect();
            let ids: Vec<NotificationId> =
                wanted.iter().map(|n| n.notification_id.clone()).collect();
            let mut attempts: BTreeMap<NotificationId, Vec<Attempt>> = BTreeMap::new();
            for a in valid(self.store.attempts(&ids).await.map_err(read_error)?) {
                attempts
                    .entry(a.notification_id.clone())
                    .or_default()
                    .push(a);
            }
            for n in wanted {
                let v = notification_view(
                    n,
                    attempts
                        .get(&n.notification_id)
                        .map_or(&[][..], Vec::as_slice),
                    now,
                );
                if filter.state.is_none_or(|s| s == v.state) {
                    out.push((v, (n.created_at.0, n.notification_id.clone())));
                }
            }
            if out.len() > limit || !full || (order == NotificationOrder::Newest && past_window) {
                break;
            }
        }
        let more = out.len() > limit;
        out.truncate(limit);
        let next = if more {
            out.last().map(|(_, p)| p.clone())
        } else {
            None
        };
        Ok((out.into_iter().map(|(v, _)| v).collect(), next))
    }

    /// Requeues a dead or failed notification: an attempt row that restarts its delivery.
    pub async fn retry(
        &self,
        ctx: &RequestContext,
        id: &NotificationId,
    ) -> Result<NotificationView, AppError> {
        let _guard = self.locks.lock(&format!("notification:{id}")).await;
        let Some(Ok(n)) = self.store.notification(id).await.map_err(read_error)? else {
            return Err(AppError::NotFound);
        };
        let mut attempts = valid(
            self.store
                .attempts(std::slice::from_ref(id))
                .await
                .map_err(read_error)?,
        );
        let state = delivery_state(n.created_at, &attempts, &DeliveryPolicy::default());
        if !matches!(state, DeliveryState::Dead | DeliveryState::Failed) {
            return Err(AppError::Conflict {
                code: "notification-not-failed",
            });
        }
        // After every attempt known, whatever the clocks say, so the requeue ends the epoch.
        let now = self.clock.now();
        let at = attempts
            .iter()
            .map(|a| a.at.0 + 1)
            .max()
            .map_or(now, |after| TimestampMs(now.0.max(after)));
        let requeue = Attempt {
            attempt_id: self.ids.attempt_id(),
            notification_id: id.clone(),
            node_id: ctx.node_id,
            at,
            outcome: Outcome::Requeued,
            detail: "requeued by a user".into(),
            retry_after_ms: None,
        };
        write(
            &*self.store,
            vec![AlertingWrite::InsertAttempt(requeue.clone())],
            id,
        )
        .await?;
        attempts.push(requeue);
        Ok(notification_view(&n, &attempts, now))
    }
}
