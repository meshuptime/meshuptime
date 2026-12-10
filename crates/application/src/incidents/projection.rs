//! The incident projection: every incident's identity, events and folded state, kept in
//! memory and refreshed by polling the replicated rows.
//!
//! A refresh reads the events created since the newest one seen, minus an overlap (rows
//! replicate late, and one node's `created_at` is its own clock), and merges them by event
//! id, so reading a row twice is harmless. A full reload every few minutes catches whatever
//! arrived later than the overlap. Reads never touch storage.

use crate::errors::{AppError, read_error};
use crate::ports::Clock;
use meshuptime_domain::ids::{IncidentEventId, IncidentId, MonitorId};
pub use meshuptime_domain::incident::IncidentDetail;
use meshuptime_domain::incident::{
    Impact, IncidentEvent, IncidentIdentity, IncidentKind, IncidentState, Lifecycle,
    MaintenancePhase, effective_lifecycle, fold_for_display, latest_message, maintenance_phase,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_observability::names::ALERTING_ERRORS_TOTAL;
use meshuptime_storage::{AlertingState, Loaded};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;
use tokio::sync::{broadcast, oneshot, watch};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

/// An incremental refresh starts this far before the newest event it has seen.
pub const OVERLAP_MS: i64 = 10 * 60 * 1000;
/// A refresh at least this long after the last full reload reloads everything.
pub const FULL_RELOAD_MS: i64 = 5 * 60 * 1000;
/// Rows per storage read.
const DEFAULT_PAGE: u32 = 1000;
/// Incidents whose events one storage read fetches.
const EVENT_CHUNK: usize = 200;
/// Announcements the change feed holds for a subscriber that has not read them yet.
const CHANGE_FEED: usize = 1024;

/// Which lifecycles a listing returns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LifecycleFilter {
    /// Provisional and open.
    Open,
    Resolved,
    #[default]
    All,
}

/// Which end of a listing comes first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IncidentOrder {
    /// By `(opened_at, id)` ascending.
    #[default]
    Oldest,
    /// By `(opened_at, id)` descending.
    Newest,
}

#[derive(Clone, Debug, Default)]
pub struct IncidentFilter {
    /// Judged by the [effective lifecycle](effective_lifecycle): a maintenance window that has
    /// ended or was cancelled is resolved.
    pub lifecycle: LifecycleFilter,
    pub kind: Option<IncidentKind>,
    /// Incidents of (automatic) or naming (manual, maintenance) this monitor.
    pub monitor: Option<MonitorId>,
    /// Merged duplicates are left out unless asked for.
    pub include_merged: bool,
    /// Maintenance windows in one of these phases now; empty for no filter. Incidents that are
    /// not maintenance windows never match a non-empty list.
    pub phases: Vec<MaintenancePhase>,
    pub order: IncidentOrder,
}

impl IncidentFilter {
    fn matches(
        &self,
        identity: &IncidentIdentity,
        state: &IncidentState,
        now: TimestampMs,
    ) -> bool {
        let lifecycle = match effective_lifecycle(state, identity.kind, now).0 {
            Lifecycle::Merged { .. } => return self.include_merged,
            Lifecycle::Provisional | Lifecycle::Open => LifecycleFilter::Open,
            Lifecycle::Resolved => LifecycleFilter::Resolved,
        };
        (self.lifecycle == LifecycleFilter::All || self.lifecycle == lifecycle)
            && self.kind.is_none_or(|k| k == identity.kind)
            && (self.phases.is_empty()
                || (identity.kind == IncidentKind::Maintenance
                    && maintenance_phase(state, now).is_some_and(|p| self.phases.contains(&p))))
            && self
                .monitor
                .is_none_or(|m| identity.monitor_id == Some(m) || state.monitors.contains(&m))
    }
}

/// Counts of the incidents an unfiltered default listing (open, merged left out) would show,
/// for one monitor or all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct IncidentSummary {
    /// Provisional or open (effective lifecycle), merged left out.
    pub open: u32,
    /// `open` by impact; incidents without one (automatic ones no update gave one, and
    /// maintenance windows) count as `none`.
    pub critical: u32,
    pub major: u32,
    pub minor: u32,
    pub none: u32,
    /// `open` by kind.
    pub auto: u32,
    pub manual: u32,
    pub maintenance: u32,
    /// Maintenance windows (open, not cancelled) that have not started / are under way.
    pub scheduled: u32,
    pub in_progress: u32,
}

/// Where a listing continues: the last incident returned and its opening time. The time is
/// carried so a node that has not replicated the incident yet can still continue; a position
/// without one (an older cursor) is looked up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IncidentPosition {
    pub id: IncidentId,
    pub opened_at: Option<TimestampMs>,
}

/// An incident that one refresh or observed write gave new events (or its identity), sent once
/// it can be read (it has both).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncidentTouched {
    pub incident_id: IncidentId,
    pub kind: IncidentKind,
    pub monitor_id: Option<MonitorId>,
    /// After the change.
    pub lifecycle: Lifecycle,
    /// The distinct kinds of the events it gained, in fold order; all of its events' when this
    /// change is what made it readable.
    pub new_event_kinds: Vec<&'static str>,
}

/// One incident of a listing: its identity, folded state and latest message
/// ([`latest_message`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncidentListItem {
    pub identity: IncidentIdentity,
    pub state: IncidentState,
    pub message: Option<String>,
}

#[derive(Default)]
struct Inner {
    identities: BTreeMap<IncidentId, IncidentIdentity>,
    /// The automatic incidents of each monitor: `incidents_of` runs for every owned monitor on
    /// every health snapshot and must not scan every incident.
    by_monitor: BTreeMap<MonitorId, BTreeSet<IncidentId>>,
    /// Events by incident, including those whose identity has not been seen yet.
    events: BTreeMap<IncidentId, BTreeMap<IncidentEventId, IncidentEvent>>,
    states: BTreeMap<IncidentId, IncidentState>,
    /// The largest `created_at_ms` seen.
    watermark: Option<i64>,
    last_full_ms: Option<i64>,
}

impl Inner {
    /// Holds an identity, indexed by its monitor when it is automatic.
    fn hold(&mut self, identity: IncidentIdentity) {
        if let (IncidentKind::Auto, Some(monitor)) = (identity.kind, identity.monitor_id) {
            self.by_monitor
                .entry(monitor)
                .or_default()
                .insert(identity.incident_id);
        }
        self.identities.insert(identity.incident_id, identity);
    }

    /// Folds every incident that has an identity and is in `which`; true when any state
    /// changed. A merged duplicate keeps the history it had on its own (`fold_for_display`):
    /// only its lifecycle says merged, so it never hides that it was announced.
    fn refold(&mut self, which: impl IntoIterator<Item = IncidentId>) -> bool {
        let mut changed = false;
        for id in which {
            let (Some(identity), Some(events)) = (self.identities.get(&id), self.events.get(&id))
            else {
                continue;
            };
            let events: Vec<IncidentEvent> = events.values().cloned().collect();
            let state = fold_for_display(identity, &events);
            if self.states.get(&id) != Some(&state) {
                self.states.insert(id, state);
                changed = true;
            }
        }
        changed
    }

    /// Takes rows in and refolds the incidents they bring something new to; returns whether any
    /// state changed, and what to announce.
    fn take(
        &mut self,
        identities: Vec<IncidentIdentity>,
        events: Vec<IncidentEvent>,
        now: TimestampMs,
    ) -> (bool, Vec<IncidentTouched>) {
        let mut gained: BTreeMap<IncidentId, BTreeSet<IncidentEventId>> = BTreeMap::new();
        for identity in identities {
            if !self.identities.contains_key(&identity.incident_id) {
                gained.entry(identity.incident_id).or_default();
                self.hold(identity);
            }
        }
        for e in events {
            self.watermark = self.watermark.max(Some(e.created_at.0));
            let (incident, event_id) = (e.incident_id, e.event_id);
            if self
                .events
                .entry(incident)
                .or_default()
                .insert(event_id, e)
                .is_none()
            {
                gained.entry(incident).or_default().insert(event_id);
            }
        }
        let readable: BTreeSet<IncidentId> = gained
            .keys()
            .filter(|id| self.states.contains_key(id))
            .copied()
            .collect();
        let changed = self.refold(gained.keys().copied());
        (
            changed,
            self.touched(gained, |id| readable.contains(id), now),
        )
    }

    /// The announcements for what a change brought (by incident, the ids of the events it
    /// inserted; none when it brought the identity): one per incident that can be read now,
    /// with the distinct kinds of those events in fold order, or of all its events when it
    /// could not be read before.
    fn touched(
        &self,
        gained: BTreeMap<IncidentId, BTreeSet<IncidentEventId>>,
        was_readable: impl Fn(&IncidentId) -> bool,
        now: TimestampMs,
    ) -> Vec<IncidentTouched> {
        gained
            .into_iter()
            .filter_map(|(id, new)| {
                let identity = self.identities.get(&id)?;
                let state = self.states.get(&id)?;
                let whole = !was_readable(&id);
                let mut events: Vec<&IncidentEvent> = self
                    .events
                    .get(&id)?
                    .values()
                    .filter(|e| whole || new.contains(&e.event_id))
                    .collect();
                events.sort_by_key(|e| (e.clock, e.event_id));
                let mut kinds: Vec<&'static str> = Vec::new();
                for e in events {
                    let kind = e.change.kind();
                    if !kinds.contains(&kind) {
                        kinds.push(kind);
                    }
                }
                Some(IncidentTouched {
                    incident_id: id,
                    kind: identity.kind,
                    monitor_id: identity.monitor_id,
                    lifecycle: effective_lifecycle(state, identity.kind, now).0,
                    new_event_kinds: kinds,
                })
            })
            .collect()
    }
}

pub struct IncidentProjection {
    store: Arc<dyn AlertingState>,
    clock: Arc<dyn Clock>,
    inner: RwLock<Inner>,
    /// One refresh at a time.
    refreshing: tokio::sync::Mutex<()>,
    generation: watch::Sender<u64>,
    changes: broadcast::Sender<IncidentTouched>,
    /// Subscribers to the change feed waiting for the first full load.
    after_load: Mutex<Vec<oneshot::Sender<broadcast::Receiver<IncidentTouched>>>>,
    refresh_errors: AtomicU64,
    page: u32,
}

fn rows<T>(rows: Vec<Loaded<T>>) -> Vec<T> {
    rows.into_iter().filter_map(Result::ok).collect()
}

/// An incident that has its identity and state, with its events in fold order.
fn detail(inner: &Inner, id: IncidentId) -> Option<IncidentDetail> {
    let identity = inner.identities.get(&id)?.clone();
    let state = inner.states.get(&id)?.clone();
    let mut events: Vec<IncidentEvent> = inner
        .events
        .get(&id)
        .map(|m| m.values().cloned().collect())
        .unwrap_or_default();
    events.sort_by_key(|e| (e.clock, e.event_id));
    Some(IncidentDetail {
        identity,
        state,
        events,
    })
}

impl IncidentProjection {
    pub fn new(store: Arc<dyn AlertingState>, clock: Arc<dyn Clock>) -> IncidentProjection {
        IncidentProjection {
            store,
            clock,
            inner: RwLock::new(Inner::default()),
            refreshing: tokio::sync::Mutex::new(()),
            generation: watch::channel(0).0,
            changes: broadcast::channel(CHANGE_FEED).0,
            after_load: Mutex::new(Vec::new()),
            refresh_errors: AtomicU64::new(0),
            page: DEFAULT_PAGE,
        }
    }

    /// Rows per storage read (small pages exercise the cursors in tests).
    pub fn with_page_size(mut self, rows: u32) -> IncidentProjection {
        self.page = rows.max(1);
        self
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, Inner> {
        // A poisoned lock still holds a consistent map: every write is one whole step.
        self.inner.read().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, Inner> {
        self.inner.write().unwrap_or_else(|e| e.into_inner())
    }

    /// A generation number, bumped whenever any incident's folded state changes.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }

    /// Every incident that gains events, including those that leave its folded state as it was
    /// (a note), or its identity. A subscriber that falls too far behind gets
    /// `RecvError::Lagged` and should reread everything.
    pub fn changes(&self) -> broadcast::Receiver<IncidentTouched> {
        self.changes.subscribe()
    }

    /// [`changes`](Self::changes) from the end of the first full load on, waiting for it: what
    /// that load reads (every incident there is, when a node starts) is not announced, and
    /// nothing announced after it is missed. `None` if the projection is dropped first.
    pub async fn changes_after_load(&self) -> Option<broadcast::Receiver<IncidentTouched>> {
        let loaded = {
            // Announcements are made under the write lock, so none slips between the check
            // and the subscription; the first load hands out the waiting subscriptions under
            // the same lock, right after its own announcements.
            let inner = self.read();
            if inner.last_full_ms.is_some() {
                return Some(self.changes.subscribe());
            }
            let (tx, rx) = oneshot::channel();
            self.after_load
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(tx);
            rx
        };
        loaded.await.ok()
    }

    /// True once a full reload has succeeded: until then the projection holds at most the rows
    /// this node observed itself, and a missing incident may only be unread.
    pub fn is_loaded(&self) -> bool {
        self.read().last_full_ms.is_some()
    }

    /// Refreshes that failed since start (the previous state kept being served).
    pub fn refresh_errors(&self) -> u64 {
        self.refresh_errors.load(Ordering::Relaxed)
    }

    fn bump(&self) {
        self.generation.send_modify(|g| *g += 1);
    }

    /// Sent while the change is still locked in, so announcements keep its order.
    fn announce(&self, touched: Vec<IncidentTouched>) {
        for t in touched {
            // An error only means nobody is subscribed.
            let _ = self.changes.send(t);
        }
    }

    /// Reads what changed (or, every few minutes, everything) and refolds. On an error the
    /// previous state stays as it was.
    pub async fn refresh(&self) -> Result<(), AppError> {
        let _one_at_a_time = self.refreshing.lock().await;
        let now = self.clock.now().0;
        let (watermark, last_full) = {
            let inner = self.read();
            (inner.watermark, inner.last_full_ms)
        };
        let full = last_full.is_none_or(|at| now - at >= FULL_RELOAD_MS);
        let changed = if full {
            self.full_reload(now).await?
        } else {
            self.incremental(watermark, now).await?
        };
        if changed {
            self.bump();
        }
        Ok(())
    }

    async fn full_reload(&self, now: i64) -> Result<bool, AppError> {
        let mut identities: BTreeMap<IncidentId, IncidentIdentity> = BTreeMap::new();
        let mut after = None;
        loop {
            let page = self
                .store
                .incidents(after, self.page)
                .await
                .map_err(read_error)?;
            let short = page.rows.len() < self.page as usize;
            identities.extend(rows(page.rows).into_iter().map(|i| (i.incident_id, i)));
            match page.last_key {
                Some(key) if !short => after = Some(key),
                _ => break,
            }
        }
        let ids: Vec<IncidentId> = identities.keys().copied().collect();
        let mut events: BTreeMap<IncidentId, BTreeMap<IncidentEventId, IncidentEvent>> =
            BTreeMap::new();
        for chunk in ids.chunks(EVENT_CHUNK) {
            let loaded = self
                .store
                .incident_events(chunk)
                .await
                .map_err(read_error)?;
            for e in rows(loaded) {
                events
                    .entry(e.incident_id)
                    .or_default()
                    .insert(e.event_id, e);
            }
        }
        let mut inner = self.write();
        // Rows are insert-only, so the union of the snapshot and what is held now is safe: a
        // row observed while the snapshot was being read must not be lost, and events whose
        // identity is still missing are kept, to be retried.
        for (id, identity) in &inner.identities {
            identities.entry(*id).or_insert_with(|| identity.clone());
        }
        for (id, kept) in &inner.events {
            let merged = events.entry(*id).or_default();
            for (event_id, e) in kept {
                merged.entry(*event_id).or_insert_with(|| e.clone());
            }
        }
        let ids: Vec<IncidentId> = identities.keys().copied().collect();
        let newest = events
            .values()
            .flat_map(|m| m.values().map(|e| e.created_at.0))
            .max();
        let mut next = Inner {
            identities: BTreeMap::new(),
            by_monitor: BTreeMap::new(),
            events,
            states: BTreeMap::new(),
            watermark: inner.watermark.max(newest),
            last_full_ms: Some(now),
        };
        for identity in identities.into_values() {
            next.hold(identity);
        }
        next.refold(ids);
        // What this reload read for the first time: rows that arrived later than every
        // incremental overlap.
        let mut gained: BTreeMap<IncidentId, BTreeSet<IncidentEventId>> = BTreeMap::new();
        for (id, events) in &next.events {
            let held = inner.events.get(id);
            let new: BTreeSet<IncidentEventId> = events
                .keys()
                .filter(|e| held.is_none_or(|h| !h.contains_key(e)))
                .copied()
                .collect();
            if !new.is_empty() {
                gained.insert(*id, new);
            }
        }
        for id in next.identities.keys() {
            if !inner.identities.contains_key(id) {
                gained.entry(*id).or_default();
            }
        }
        self.announce(next.touched(gained, |id| inner.states.contains_key(id), self.clock.now()));
        let changed = next.states != inner.states;
        let first = inner.last_full_ms.is_none();
        *inner = next;
        if first {
            let waiting = std::mem::take(
                &mut *self
                    .after_load
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            for subscriber in waiting {
                // An error only means the subscriber stopped waiting.
                let _ = subscriber.send(self.changes.subscribe());
            }
        }
        Ok(changed)
    }

    async fn incremental(&self, watermark: Option<i64>, now: i64) -> Result<bool, AppError> {
        // Capped at this node's clock: another node's clock running ahead must not push the
        // scan past events stamped correctly.
        let mut after = watermark.map(|w| {
            (
                w.min(now) - OVERLAP_MS,
                IncidentEventId::from_uuid(Uuid::nil()),
            )
        });
        let mut fetched: Vec<IncidentEvent> = Vec::new();
        loop {
            let page = self
                .store
                .incident_events_since(after, self.page)
                .await
                .map_err(read_error)?;
            let short = page.len() < self.page as usize;
            let valid = rows(page);
            let last = valid.last().map(|e| (e.created_at.0, e.event_id));
            fetched.extend(valid);
            match last {
                Some(position) if !short && after != Some(position) => after = Some(position),
                // A short page is the end; a page that cannot advance would loop forever.
                _ => break,
            }
        }

        // Identities of incidents that have events but no identity yet (new ones, and those
        // that were waiting).
        let missing: Vec<IncidentId> = {
            let inner = self.read();
            let mut missing: BTreeSet<IncidentId> = inner
                .events
                .keys()
                .filter(|id| !inner.identities.contains_key(id))
                .copied()
                .collect();
            missing.extend(
                fetched
                    .iter()
                    .map(|e| e.incident_id)
                    .filter(|id| !inner.identities.contains_key(id)),
            );
            missing.into_iter().collect()
        };
        let mut found: Vec<IncidentIdentity> = Vec::new();
        for id in missing {
            if let Some(Ok(identity)) = self.store.incident(id).await.map_err(read_error)? {
                found.push(identity);
            }
        }

        let mut inner = self.write();
        let (changed, touched) = inner.take(found, fetched, self.clock.now());
        self.announce(touched);
        Ok(changed)
    }

    /// Merges rows this node just wrote (or the reconciler just derived) into the state and
    /// refolds the incidents they touch, so reads see them without waiting for a poll.
    pub fn observe(&self, identity: Option<IncidentIdentity>, events: Vec<IncidentEvent>) {
        let mut inner = self.write();
        let (changed, touched) =
            inner.take(identity.into_iter().collect(), events, self.clock.now());
        self.announce(touched);
        drop(inner);
        if changed {
            self.bump();
        }
    }

    /// Refreshes every `every` until `cancel` fires, logging failures and carrying on.
    pub async fn run(self: Arc<Self>, every: Duration, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = tick.tick() => {}
            }
            if let Err(e) = self.refresh().await {
                metrics::counter!(ALERTING_ERRORS_TOTAL, "task" => "projection").increment(1);
                let failures = self.refresh_errors.fetch_add(1, Ordering::Relaxed) + 1;
                tracing::warn!(error = %e, failures, "refreshing the incident projection failed; retrying");
            }
        }
    }

    /// The incidents (every lifecycle, automatic ones only) of a monitor, by incident id.
    pub fn incidents_of(&self, monitor: MonitorId) -> Vec<(IncidentIdentity, IncidentState)> {
        let inner = self.read();
        let Some(ids) = inner.by_monitor.get(&monitor) else {
            return Vec::new();
        };
        ids.iter()
            .filter_map(|id| Some((inner.identities.get(id)?, inner.states.get(id)?)))
            // Identity rows are written once; this only guards the index.
            .filter(|(i, _)| i.kind == IncidentKind::Auto && i.monitor_id == Some(monitor))
            .map(|(i, s)| (i.clone(), s.clone()))
            .collect()
    }

    pub fn get(&self, id: IncidentId) -> Option<IncidentDetail> {
        detail(&self.read(), id)
    }

    /// Every incident with an event created at or after `since_ms`, in incident id order.
    pub fn changed_since(&self, since_ms: i64) -> Vec<IncidentDetail> {
        let inner = self.read();
        inner
            .events
            .iter()
            .filter(|(_, events)| events.values().any(|e| e.created_at.0 >= since_ms))
            .filter_map(|(id, _)| detail(&inner, *id))
            .collect()
    }

    /// Every incident whose activity reaches `since_ms` or later, in incident id order: one
    /// unresolved, one resolved at or after it, or a maintenance window ending (or cancelled)
    /// at or after it. Merged duplicates are left out: the incident they merged into carries
    /// their activity. What status pages are computed from (a window of days), whatever the
    /// age of the history.
    pub fn overlapping(&self, since_ms: i64) -> Vec<IncidentDetail> {
        let inner = self.read();
        inner
            .identities
            .iter()
            .filter(|(id, identity)| {
                inner
                    .states
                    .get(id)
                    .is_some_and(|state| match (identity.kind, &state.lifecycle) {
                        (_, Lifecycle::Merged { .. }) => false,
                        (IncidentKind::Maintenance, _) if state.cancelled => {
                            state.cancelled_at.is_some_and(|c| c.0 >= since_ms)
                        }
                        (IncidentKind::Maintenance, _) => {
                            state.window.is_some_and(|w| w.ends_at.0 >= since_ms)
                        }
                        (_, Lifecycle::Provisional | Lifecycle::Open) => true,
                        (_, Lifecycle::Resolved) => {
                            state.resolved_at.is_some_and(|r| r.0 >= since_ms)
                        }
                    })
            })
            .filter_map(|(id, _)| detail(&inner, *id))
            .collect()
    }

    /// Incidents matching `filter` by `(opened_at, id)` in its order, strictly after `after`
    /// (the last incident of the previous page); the second value is the position for the next
    /// page, when there is one. Lifecycle and phase are those of now. `None` when `after` has
    /// no opening time and names an incident this node does not hold: the listing cannot be
    /// continued from it (never an empty last page).
    pub fn list(
        &self,
        filter: IncidentFilter,
        after: Option<IncidentPosition>,
        limit: usize,
    ) -> Option<(Vec<IncidentListItem>, Option<IncidentPosition>)> {
        let now = self.clock.now();
        let inner = self.read();
        let mut matching: Vec<(i64, IncidentId, &IncidentIdentity, &IncidentState)> = inner
            .identities
            .iter()
            .filter_map(|(id, identity)| {
                let state = inner.states.get(id)?;
                filter.matches(identity, state, now).then_some((
                    identity.opened_at.0,
                    *id,
                    identity,
                    state,
                ))
            })
            .collect();
        let newest = filter.order == IncidentOrder::Newest;
        matching.sort_by_key(|(at, id, ..)| (*at, *id));
        if newest {
            matching.reverse();
        }
        if let Some(after) = after {
            let opened_at = match after.opened_at {
                Some(at) => at,
                None => inner.identities.get(&after.id)?.opened_at,
            };
            let position = (opened_at.0, after.id);
            matching
                .retain(|(at, id, ..)| ((*at, *id) < position) == newest && (*at, *id) != position);
        }
        let more = matching.len() > limit;
        matching.truncate(limit);
        let page: Vec<IncidentListItem> = matching
            .into_iter()
            .map(|(_, _, identity, state)| {
                let events: Vec<IncidentEvent> = inner
                    .events
                    .get(&identity.incident_id)
                    .map(|m| m.values().cloned().collect())
                    .unwrap_or_default();
                IncidentListItem {
                    identity: identity.clone(),
                    state: state.clone(),
                    message: latest_message(&events).map(str::to_string),
                }
            })
            .collect();
        let next = more
            .then(|| {
                page.last().map(|i| IncidentPosition {
                    id: i.identity.incident_id,
                    opened_at: Some(i.identity.opened_at),
                })
            })
            .flatten();
        Some((page, next))
    }

    /// Counts for the console's header, in one pass; `monitor` limits them to the incidents
    /// that list filters by the same monitor would show.
    pub fn summary(&self, monitor: Option<MonitorId>) -> IncidentSummary {
        let now = self.clock.now();
        let open = IncidentFilter {
            lifecycle: LifecycleFilter::Open,
            monitor,
            ..Default::default()
        };
        let inner = self.read();
        let mut out = IncidentSummary::default();
        for (id, identity) in &inner.identities {
            let Some(state) = inner.states.get(id) else {
                continue;
            };
            if !open.matches(identity, state, now) {
                continue;
            }
            out.open += 1;
            match state.impact {
                Some(Impact::Critical) => out.critical += 1,
                Some(Impact::Major) => out.major += 1,
                Some(Impact::Minor) => out.minor += 1,
                None => out.none += 1,
            }
            match identity.kind {
                IncidentKind::Auto => out.auto += 1,
                IncidentKind::Manual => out.manual += 1,
                IncidentKind::Maintenance => out.maintenance += 1,
            }
            if identity.kind == IncidentKind::Maintenance {
                match maintenance_phase(state, now) {
                    Some(MaintenancePhase::Scheduled) => out.scheduled += 1,
                    Some(MaintenancePhase::InProgress) => out.in_progress += 1,
                    _ => {}
                }
            }
        }
        out
    }

    /// The monitors a maintenance window covers at `now_ms`: in progress and not cancelled.
    pub fn maintenance_covering(&self, now_ms: i64) -> BTreeSet<MonitorId> {
        let inner = self.read();
        inner
            .identities
            .values()
            .filter(|i| i.kind == IncidentKind::Maintenance)
            .filter_map(|i| inner.states.get(&i.incident_id))
            .filter(|s| !matches!(s.lifecycle, Lifecycle::Merged { .. }))
            .filter(|s| {
                maintenance_phase(s, TimestampMs(now_ms)) == Some(MaintenancePhase::InProgress)
            })
            .flat_map(|s| s.monitors.iter().copied())
            .collect()
    }
}
