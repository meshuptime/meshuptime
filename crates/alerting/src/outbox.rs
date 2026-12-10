//! The outbox (design Part A §A5): one `notification_outbox` row per notifiable incident
//! event and matching channel.
//!
//! [`materialize`] is pure: every node derives the same rows from the same events, channels
//! and monitor names (the payload is rendered at the event's own clock, never the local time),
//! so rows written by different nodes are identical and writing is insert-only.
//!
//! [`Materializer`] runs two passes. The author pass writes the rows for events this node
//! authored, as soon as the projection sees them; the repair pass, every minute, writes any
//! row missing for an event older than a minute, whoever authored it (the author crashed, or
//! the channel was set up on another side of a partition).
//!
//! Announcements (status pages design §D6) have a pass of their own, every
//! [`ANNOUNCEMENT_EVERY`]: [`materialize_announcement`] is pure in the same way (one row per
//! opted-in channel for the announcement's [`publication`], rendered from that event's spec),
//! the author writes them at once and any other node once the publication is a minute old.
//! The pass reads announcements' histories only when it has to: it probes the documents'
//! counts, reads their heads only when the counts change (and every
//! [`ANNOUNCEMENT_RELOAD_MS`] regardless), and loads the events of the documents whose head is
//! new or changed within the window, plus those still pending. While anything is pending it
//! also rereads every channel's whole history (`load_channel_events`, as the incident passes
//! do) to route by the channels as they were: every 5 s for as long as something is pending.
//! After a write of an announcement, that is about a minute on every node (until its head
//! is a minute old, or until another node's publication is a minute old and its rows are
//! written), except on the author of a publication, which writes its rows at once. Nothing
//! pending, no channel read.

use meshuptime_application::{
    HealthSnapshot, IncidentDetail, IncidentProjection, load_channel_events,
};
use meshuptime_domain::config_doc::{
    ConfigDocEvent, ConfigDocIdentity, DocState, DocType, reduce_doc,
};
use meshuptime_domain::ids::{
    ConfigDocEventId, ConfigDocId, IncidentEventId, MonitorId, NodeId, NotificationId,
};
use meshuptime_domain::incident::{IncidentKind, fold};
use meshuptime_domain::notify::{
    ChannelSpec, Notification, NotificationSource, judged_against, notifiable, publication, render,
    render_announcement,
};
use meshuptime_domain::status::AnnouncementSpec;
use meshuptime_domain::time::TimestampMs;
use meshuptime_observability::names;
use meshuptime_storage::{AlertingState, AlertingWrite, DocCounts, pack_alerting};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// Events older than this are no longer materialized.
pub const WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// The repair pass leaves an event this young to its author.
pub const REPAIR_AFTER_MS: i64 = 60_000;
/// How often the repair pass runs.
pub const REPAIR_EVERY: Duration = Duration::from_secs(60);
/// Ids of rows this node wrote that it remembers (older than [`WINDOW_MS`] are forgotten
/// first; past this many the oldest go regardless).
pub const MAX_WRITTEN: usize = 50_000;
/// Rows per read of the outbox.
const READ_PAGE: u32 = 1000;
/// How often the announcement pass runs.
pub const ANNOUNCEMENT_EVERY: Duration = Duration::from_secs(5);
/// The announcement pass reads every head again this often, whatever the count probe says.
pub const ANNOUNCEMENT_RELOAD_MS: i64 = 5 * 60 * 1000;

/// What an unnamed monitor is called: the start of its id.
fn fallback_name(id: MonitorId) -> String {
    format!(
        "monitor {}",
        id.to_string().chars().take(8).collect::<String>()
    )
}

/// What a channel was over time: its spec as in force at any clock, from the document's
/// events. An event is routed by the channel as of the event's own clock, so a channel that
/// was off, narrower or not yet created when something happened never hears of it later, and
/// every node decides the same.
#[derive(Clone, Debug, Default)]
pub struct ChannelTimeline {
    /// `(clock, spec)` in clock order; `None` while deleted or unparsable.
    versions: Vec<(i64, Option<ChannelSpec>)>,
}

impl ChannelTimeline {
    pub fn new(events: &[ConfigDocEvent]) -> ChannelTimeline {
        let mut clocks: Vec<i64> = events.iter().map(|e| e.clock.0).collect();
        clocks.sort_unstable();
        clocks.dedup();
        let versions = clocks
            .into_iter()
            .map(|clock| {
                let known: Vec<ConfigDocEvent> = events
                    .iter()
                    .filter(|e| e.clock.0 <= clock)
                    .cloned()
                    .collect();
                let spec = match reduce_doc(&known) {
                    DocState::Live { json, .. } => ChannelSpec::parse_canonical(&json).ok(),
                    DocState::Missing | DocState::Deleted => None,
                };
                (clock, spec)
            })
            .collect();
        ChannelTimeline { versions }
    }

    /// A channel that has always been `spec`.
    pub fn fixed(spec: ChannelSpec) -> ChannelTimeline {
        ChannelTimeline {
            versions: vec![(i64::MIN, Some(spec))],
        }
    }

    /// The spec in force at `clock`: the last version at or before it.
    pub fn at(&self, clock: i64) -> Option<&ChannelSpec> {
        let after = self.versions.partition_point(|(c, _)| *c <= clock);
        self.versions.get(after.checked_sub(1)?)?.1.as_ref()
    }
}

/// The notifications an incident's events cause for `channels`, each event routed by the
/// channel as of that event's clock (a disabled one routes nothing). Walks the events in
/// fold order; each is judged against the state before it, a merge against the duplicate's
/// own history ([`judged_against`]): a duplicate that was announced and not resolved is
/// announced as resolved by its merge. `names` supplies the monitors' names; a monitor
/// without one renders as `monitor <first 8 characters of its id>`.
///
/// A merge row is stamped `opened_at + 1` of the duplicate and authored by the node that
/// created it, so its notification is written by that node's author pass if it sees the
/// merge, and otherwise by any node's repair pass once the stamp is a minute old (it usually
/// already is: only a confirmed duplicate is announced, `incidents.confirm_secs` after it
/// opened, 60 s by default; with a shorter `confirm_secs` the repair waits out the rest of the
/// minute); a duplicate opened more than 24 hours before its merge is outside the window and
/// its merge announces nothing.
pub fn materialize(
    incident: &IncidentDetail,
    channels: &[(ConfigDocId, ChannelTimeline)],
    names: &BTreeMap<MonitorId, String>,
) -> Vec<Notification> {
    let identity = &incident.identity;
    let mut out = Vec::new();
    for (i, event) in incident.events.iter().enumerate() {
        let Some(before) = judged_against(identity, &incident.events, i) else {
            continue;
        };
        let Some(on) = notifiable(identity.kind, &event.change, &before) else {
            continue;
        };
        let after = fold(identity, &incident.events[..=i]);
        let monitors: Vec<MonitorId> = match (identity.kind, identity.monitor_id) {
            (IncidentKind::Auto, Some(id)) => vec![id],
            _ => after.monitors.clone(),
        };
        let mut known = names.clone();
        for id in &monitors {
            known.entry(*id).or_insert_with(|| fallback_name(*id));
        }
        let at = TimestampMs(event.clock.0);
        let payload = render(identity, &after, &event.change, on, &known, at);
        for (channel_id, timeline) in channels {
            if timeline
                .at(event.clock.0)
                .is_some_and(|spec| spec.routes(&monitors, on))
            {
                out.push(Notification::for_incident(
                    *channel_id,
                    identity,
                    event,
                    on,
                    monitors.clone(),
                    payload.clone(),
                ));
            }
        }
    }
    out
}

/// The notifications an announcement's events cause for `channels`: one per channel that,
/// as it was at the publication's clock, routes announcements ([`ChannelSpec::routes_announcement`]:
/// enabled and opted in; a channel created or opted in later hears nothing). Empty when no
/// event is a publication ([`publication`]: only the first notifies; edits and a late
/// `notify` never do). The payload is rendered from the publication's own spec at its clock,
/// and the rows carry its clock and author, so every node holding the same events and
/// channels derives identical rows.
pub fn materialize_announcement(
    identity: &ConfigDocIdentity,
    events: &[ConfigDocEvent],
    channels: &[(ConfigDocId, ChannelTimeline)],
) -> Vec<Notification> {
    let Some(event) = publication(identity, events) else {
        return Vec::new();
    };
    let meshuptime_domain::config_doc::DocChange::Set(json) = &event.change else {
        return Vec::new();
    };
    let Ok(spec) = AnnouncementSpec::parse_canonical(json) else {
        return Vec::new();
    };
    let payload = render_announcement(&spec, TimestampMs(event.clock.0));
    channels
        .iter()
        .filter(|(_, timeline)| {
            timeline
                .at(event.clock.0)
                .is_some_and(ChannelSpec::routes_announcement)
        })
        .map(|(channel_id, _)| {
            Notification::for_announcement(*channel_id, identity, event, payload.clone())
        })
        .collect()
}

/// What the announcement pass remembers between runs.
#[derive(Default)]
struct AnnouncementWatch {
    /// The count probe at the last read of the heads.
    counts: Option<DocCounts>,
    /// When the heads were last read (this node's clock).
    reloaded_at: Option<i64>,
    /// Each live document's head at that read, to tell which changed.
    heads: BTreeMap<ConfigDocId, ConfigDocEventId>,
    /// Documents whose rows are not all written: their events are read every pass.
    pending: BTreeMap<ConfigDocId, (ConfigDocIdentity, i64)>,
    deferred: bool,
}

pub struct Materializer {
    store: Arc<dyn AlertingState>,
    projection: Arc<IncidentProjection>,
    snapshots: watch::Receiver<Arc<HealthSnapshot>>,
    me: NodeId,
    clock: Arc<dyn meshuptime_application::Clock>,
    /// Rows this node has written (or found), by `created_at_ms`: the author pass skips them.
    written: Mutex<BTreeMap<NotificationId, i64>>,
    /// The announcement pass's memory; held for the whole pass.
    announcements: tokio::sync::Mutex<AnnouncementWatch>,
    catalog: Option<Arc<meshuptime_application::StatusCatalog>>,
}

impl Materializer {
    pub fn new(
        store: Arc<dyn AlertingState>,
        projection: Arc<IncidentProjection>,
        snapshots: watch::Receiver<Arc<HealthSnapshot>>,
        me: NodeId,
        clock: Arc<dyn meshuptime_application::Clock>,
    ) -> Materializer {
        Materializer {
            store,
            projection,
            snapshots,
            me,
            clock,
            written: Mutex::new(BTreeMap::new()),
            announcements: tokio::sync::Mutex::new(AnnouncementWatch::default()),
            catalog: None,
        }
    }

    /// The node's running catalog already probes announcement rows on its five-second tick.
    pub fn with_catalog(mut self, catalog: Arc<meshuptime_application::StatusCatalog>) -> Self {
        self.catalog = Some(catalog);
        self
    }

    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        let mut generations = self.projection.subscribe();
        let mut repair = tokio::time::interval(REPAIR_EVERY);
        repair.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            self.author_pass().await;
            tokio::select! {
                () = cancel.cancelled() => break,
                changed = generations.changed() => if changed.is_err() { break },
                _ = repair.tick() => self.repair_pass().await,
            }
        }
    }

    /// Runs the announcement pass now and then every [`ANNOUNCEMENT_EVERY`], until `cancel`
    /// fires. A loop of its own, beside [`Materializer::run`], so neither delays the other.
    pub async fn run_announcements(self: Arc<Self>, cancel: CancellationToken) {
        let mut every = tokio::time::interval(ANNOUNCEMENT_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = every.tick() => self.announcement_pass().await,
            }
        }
    }

    /// Writes the rows of announcements' publications: this node's own at once, any other
    /// once it is [`REPAIR_AFTER_MS`] old (the rows another node already wrote are found and
    /// not written again), within [`WINDOW_MS`] of when it was written.
    ///
    /// A document is considered when its head is new or changed (by event id) and its clock is
    /// within the window (a publication's clock is never after its document's head's, and
    /// never before its own `created_at`), and stays pending until its rows are written or
    /// its publication leaves the window. One without a publication stays pending until its
    /// head is [`REPAIR_AFTER_MS`] old. A deleted document is dropped: its rows are written
    /// only if some node wrote them before the deletion.
    ///
    /// A node can hold part of a document's history, and the part decides two things:
    ///
    /// - **A different publication.** Events that sort before the publication this node chose
    ///   arrive later (a partition): another node chooses another one, so channels get two
    ///   notifications under two ids, the duplicate design D6 accepts.
    /// - **No publication yet.** A later event (a draft, or `notify` off) arrives before the
    ///   publication it follows. The publication's arrival does not change the head, so the
    ///   document is not considered again; waiting until the head is a minute old before
    ///   settling on "none" lets it arrive. A publication that replicates later than that, and
    ///   whose author wrote no rows, is still missed by this node.
    pub async fn announcement_pass(&self) {
        let now = self.clock.now().0;
        self.prune(now);
        let since = now - WINDOW_MS;
        let mut watch = self.announcements.lock().await;
        let counts = match self.catalog.as_ref().and_then(|c| c.announcement_counts()) {
            Some(counts) => counts,
            None => match self.store.config_doc_counts(DocType::Announcement).await {
                Ok(counts) => counts,
                Err(error) => return self.failed(&error, "probing the announcements failed"),
            },
        };
        let stale = watch
            .reloaded_at
            .is_none_or(|at| (now - at).abs() >= ANNOUNCEMENT_RELOAD_MS);
        if watch.counts != Some(counts) || stale || watch.deferred {
            let heads = match self.store.config_doc_heads(DocType::Announcement).await {
                Ok(heads) => heads,
                Err(error) => return self.failed(&error, "reading the announcements failed"),
            };
            let mut seen = BTreeMap::new();
            watch.deferred = false;
            for head in heads.into_iter().filter_map(Result::ok) {
                let id = head.identity.doc_id;
                let Some(event) = head.head.filter(|_| !head.deleted) else {
                    continue;
                };
                if watch.heads.get(&id) != Some(&event.event_id) && event.clock.0 >= since {
                    if !watch.pending.contains_key(&id)
                        && watch.pending.len() >= meshuptime_domain::status::MAX_ANNOUNCEMENTS
                    {
                        // Do not acknowledge this head yet. A partition can temporarily take
                        // the mesh above its admission cap; pick it up as slots free.
                        watch.deferred = true;
                        continue;
                    }
                    watch.pending.insert(id, (head.identity, now));
                }
                seen.insert(id, event.event_id);
            }
            // Deleted (or no longer readable) documents are not pending.
            watch.pending.retain(|id, _| seen.contains_key(id));
            watch.heads = seen;
            watch.counts = Some(counts);
            watch.reloaded_at = Some(now);
        }
        if watch.pending.is_empty() {
            return;
        }
        let ids: Vec<ConfigDocId> = watch.pending.keys().copied().collect();
        let mut events: BTreeMap<ConfigDocId, Vec<ConfigDocEvent>> = BTreeMap::new();
        match self.store.config_doc_events(&ids).await {
            Ok(rows) => {
                for event in rows.into_iter().filter_map(Result::ok) {
                    events.entry(event.doc_id).or_default().push(event);
                }
            }
            Err(error) => return self.failed(&error, "reading announcements' events failed"),
        }
        let channels: Vec<(ConfigDocId, ChannelTimeline)> =
            match load_channel_events(&*self.store).await {
                Ok(docs) => docs
                    .into_iter()
                    .map(|(doc, events)| (doc.doc_id, ChannelTimeline::new(&events)))
                    .collect(),
                Err(error) => return self.failed(&error, "reading the channels failed"),
            };
        for (id, (identity, seen_at)) in watch.pending.clone() {
            let of = events.remove(&id).unwrap_or_default();
            if self
                .announcement_rows(&identity, &of, &channels, now, seen_at)
                .await
            {
                watch.pending.remove(&id);
            }
        }
    }

    /// Writes what is missing of one announcement's rows; true when nothing is left to do
    /// for it (written, found, none due, or out of the window), false to try again.
    async fn announcement_rows(
        &self,
        identity: &ConfigDocIdentity,
        events: &[ConfigDocEvent],
        channels: &[(ConfigDocId, ChannelTimeline)],
        now: i64,
        seen_at: i64,
    ) -> bool {
        if events
            .iter()
            .any(|e| e.change == meshuptime_domain::config_doc::DocChange::Deleted)
        {
            return true;
        }
        let Some(event) = publication(identity, events) else {
            // Settled only once the head is a minute old: a publication that sorts before it
            // may still be on its way, and its arrival would not change the head.
            return events
                .iter()
                .filter(|e| matches!(e.change, meshuptime_domain::config_doc::DocChange::Set(_)))
                .map(|e| e.clock.0)
                .max()
                .is_none_or(|head| head.min(seen_at) <= now - REPAIR_AFTER_MS);
        };
        if event.created_at.0 < now - WINDOW_MS {
            return true;
        }
        let mine = event.author.node_id == self.me;
        if !mine && event.created_at.0.min(seen_at) > now - REPAIR_AFTER_MS {
            return false;
        }
        let mut missing: Vec<Notification> = {
            let written = self.remembered();
            materialize_announcement(identity, events, channels)
                .into_iter()
                .filter(|n| !written.contains_key(&n.notification_id))
                .collect()
        };
        if !mine {
            // The author (or another repairer) usually wrote them already.
            let mut absent = Vec::new();
            for n in missing {
                match self.store.notification(&n.notification_id).await {
                    Ok(Some(_)) => {
                        self.remembered()
                            .insert(n.notification_id.clone(), n.created_at.0);
                    }
                    Ok(None) => absent.push(n),
                    Err(error) => {
                        self.failed(&error, "reading the outbox failed");
                        return false;
                    }
                }
            }
            missing = absent;
        }
        let ids: Vec<NotificationId> = missing.iter().map(|n| n.notification_id.clone()).collect();
        self.write(missing).await;
        let written = self.remembered();
        ids.iter().all(|id| written.contains_key(id))
    }

    /// Writes the rows for events this node authored in the last 24 hours that it has not
    /// written yet.
    pub async fn author_pass(&self) {
        self.pass(Pass::Author).await;
    }

    /// Writes every row missing for an event older than a minute (and within 24 hours).
    pub async fn repair_pass(&self) {
        self.pass(Pass::Repair).await;
    }

    /// Ids this node remembers writing.
    pub fn written_len(&self) -> usize {
        self.remembered().len()
    }

    fn remembered(&self) -> std::sync::MutexGuard<'_, BTreeMap<NotificationId, i64>> {
        self.written
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Forgets rows that left the window, then the oldest past [`MAX_WRITTEN`].
    fn prune(&self, now: i64) {
        let mut written = self.remembered();
        written.retain(|_, at| *at >= now - WINDOW_MS);
        if written.len() > MAX_WRITTEN {
            let mut by_age: Vec<(i64, NotificationId)> =
                written.iter().map(|(id, at)| (*at, id.clone())).collect();
            by_age.sort();
            for (_, id) in by_age.into_iter().take(written.len() - MAX_WRITTEN) {
                written.remove(&id);
            }
        }
    }

    fn failed(&self, error: &dyn std::fmt::Display, what: &str) {
        metrics::counter!(names::OUTBOX_ERRORS_TOTAL).increment(1);
        tracing::warn!(%error, "{what}; the next pass tries again");
    }

    async fn pass(&self, pass: Pass) {
        let now = self.clock.now().0;
        self.prune(now);
        if !self.projection.is_loaded() {
            return;
        }
        // Until the watcher has published once, no monitor has a name, and a row's payload
        // is permanent.
        let snapshot = self.snapshots.borrow().clone();
        if snapshot.at_ms == 0 {
            return;
        }
        let names: BTreeMap<MonitorId, String> = snapshot
            .monitors
            .iter()
            .map(|(id, w)| (*id, w.name.clone()))
            .collect();
        let channels: Vec<(ConfigDocId, ChannelTimeline)> =
            match load_channel_events(&*self.store).await {
                Ok(docs) => docs
                    .into_iter()
                    .map(|(doc, events)| (doc.doc_id, ChannelTimeline::new(&events)))
                    .collect(),
                Err(error) => return self.failed(&error, "reading the channels failed"),
            };

        let since = now - WINDOW_MS;
        let selected = |e: &meshuptime_domain::incident::IncidentEvent| match pass {
            Pass::Author => e.author.node_id == self.me && e.created_at.0 >= since,
            Pass::Repair => e.created_at.0 >= since && e.created_at.0 <= now - REPAIR_AFTER_MS,
        };
        let mut wanted: Vec<Notification> = Vec::new();
        for detail in self.projection.changed_since(since) {
            let events: BTreeSet<IncidentEventId> = detail
                .events
                .iter()
                .filter(|e| selected(e))
                .map(|e| e.event_id)
                .collect();
            wanted.extend(
                materialize(&detail, &channels, &names)
                    .into_iter()
                    .filter(|n| match n.source {
                        NotificationSource::Incident { event_id, .. } => events.contains(&event_id),
                        NotificationSource::Test { .. }
                        | NotificationSource::Announcement { .. } => false,
                    }),
            );
        }
        let missing: Vec<Notification> = match pass {
            Pass::Author => {
                let written = self.remembered();
                wanted
                    .into_iter()
                    .filter(|n| !written.contains_key(&n.notification_id))
                    .collect()
            }
            Pass::Repair => {
                let Some(oldest) = wanted.iter().map(|n| n.created_at.0).min() else {
                    return;
                };
                let existing = match self.existing_from(oldest).await {
                    Ok(existing) => existing,
                    Err(error) => return self.failed(&error, "reading the outbox failed"),
                };
                let mut written = self.remembered();
                for n in &wanted {
                    if existing.contains(&n.notification_id) {
                        written.insert(n.notification_id.clone(), n.created_at.0);
                    }
                }
                drop(written);
                wanted
                    .into_iter()
                    .filter(|n| !existing.contains(&n.notification_id))
                    .collect()
            }
        };
        self.write(missing).await;
    }

    /// The ids of the outbox rows created at or after `from_ms`.
    async fn existing_from(
        &self,
        from_ms: i64,
    ) -> Result<BTreeSet<NotificationId>, meshuptime_storage::StorageError> {
        let rows = notifications_from(&*self.store, from_ms).await?;
        Ok(rows.into_iter().map(|n| n.notification_id).collect())
    }

    async fn write(&self, rows: Vec<Notification>) {
        if rows.is_empty() {
            return;
        }
        let writes: Vec<AlertingWrite> = rows
            .iter()
            .cloned()
            .map(AlertingWrite::InsertNotification)
            .collect();
        let batches = match pack_alerting(writes) {
            Ok(batches) => batches,
            Err(error) => return self.failed(&error, "packing outbox rows failed"),
        };
        let mut done = rows.iter();
        for batch in batches {
            let rows_in_batch: Vec<&Notification> = done.by_ref().take(batch.len()).collect();
            match self.store.apply_alerting(&batch).await {
                Ok(_) => {
                    let mut written = self.remembered();
                    for n in rows_in_batch {
                        written.insert(n.notification_id.clone(), n.created_at.0);
                    }
                }
                Err(error) => self.failed(&error, "writing outbox rows failed"),
            }
        }
    }
}

/// Every valid outbox row created at or after `from_ms`, in `(created_at, id)` order.
pub(crate) async fn notifications_from(
    store: &dyn AlertingState,
    from_ms: i64,
) -> Result<Vec<Notification>, meshuptime_storage::StorageError> {
    let mut rows = Vec::new();
    let zero = NotificationId::parse(&"0".repeat(32))
        .map_err(|e| meshuptime_storage::StorageError::Internal(e.to_string()))?;
    let mut after = Some((from_ms, zero));
    loop {
        let page = store.notifications_since(after.clone(), READ_PAGE).await?;
        let short = page.len() < READ_PAGE as usize;
        let valid: Vec<Notification> = page.into_iter().filter_map(Result::ok).collect();
        let last = valid
            .last()
            .map(|n| (n.created_at.0, n.notification_id.clone()));
        rows.extend(valid);
        match last {
            Some(position) if !short && after.as_ref() != Some(&position) => {
                after = Some(position);
            }
            // A short page is the end; a page that cannot advance would loop forever.
            _ => return Ok(rows),
        }
    }
}

#[derive(Clone, Copy)]
enum Pass {
    Author,
    Repair,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use meshuptime_application::{Clock, WatchedHealth};
    use meshuptime_domain::config_doc::{DocChange, DocType};
    use meshuptime_domain::ids::{IncidentId, PrincipalId, RevisionId};
    use meshuptime_domain::incident::{
        Detected, Impact, IncidentChange, IncidentEvent, IncidentIdentity, Opened, Resolution,
        ResolvedBy,
    };
    use meshuptime_domain::monitor::{Author, HealthState, MonitorHealth, MonitorType};
    use meshuptime_domain::notify::{ChannelTarget, MonitorSelector, NotifyOn, default_events};
    use meshuptime_domain::time::RevisionClock;
    use meshuptime_storage::contract::{doc_event, doc_identity, notification_cursor};
    use meshuptime_storage::memory::MemoryStore;
    use std::sync::atomic::{AtomicI64, Ordering};
    use uuid::Uuid;

    const T0: i64 = 1_800_000_000_000;
    const SEC: i64 = 1000;

    struct TestClock(AtomicI64);
    impl Clock for TestClock {
        fn now(&self) -> TimestampMs {
            TimestampMs(self.0.load(Ordering::SeqCst))
        }
    }

    fn mon(n: u128) -> MonitorId {
        MonitorId::from_uuid(Uuid::from_u128(n))
    }
    fn node(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    fn identity(n: u128, monitor: Option<u128>, at: i64) -> IncidentIdentity {
        IncidentIdentity {
            incident_id: IncidentId::from_uuid(Uuid::from_u128(n)),
            kind: if monitor.is_some() {
                IncidentKind::Auto
            } else {
                IncidentKind::Manual
            },
            monitor_id: monitor.map(mon),
            opened_at: TimestampMs(at),
            created_by_node: node(7),
            created_by: PrincipalId::system(),
            created_op: None,
        }
    }

    fn event(n: u128, incident: u128, at: i64, change: IncidentChange, by: u128) -> IncidentEvent {
        IncidentEvent {
            event_id: IncidentEventId::from_uuid(Uuid::from_u128(n)),
            incident_id: IncidentId::from_uuid(Uuid::from_u128(incident)),
            clock: RevisionClock(at),
            change,
            author: Author {
                node_id: node(by),
                principal: PrincipalId::system(),
            },
            created_at: TimestampMs(at),
        }
    }

    fn detected() -> IncidentChange {
        IncidentChange::Detected(Detected {
            state: "down".into(),
            reason: "rule_met".into(),
        })
    }

    fn resolved() -> IncidentChange {
        IncidentChange::Resolved(Resolution {
            by: ResolvedBy::Auto,
            message: None,
        })
    }

    fn channel(monitors: MonitorSelector, events: Vec<NotifyOn>, enabled: bool) -> ChannelSpec {
        ChannelSpec {
            name: "ops".into(),
            enabled,
            target: ChannelTarget::Webhook {
                url: "https://hooks.example.com/secret-path".into(),
                secret_ref: None,
            },
            monitors,
            events,
        }
    }

    /// Channels 1 (everything), 2 (monitor 1, opened only), 3 (monitor 9), 4 (disabled).
    fn channels() -> Vec<(u128, ChannelSpec)> {
        vec![
            (1, channel(MonitorSelector::All, default_events(), true)),
            (
                2,
                channel(
                    MonitorSelector::Only(vec![mon(1)]),
                    vec![NotifyOn::Opened],
                    true,
                ),
            ),
            (
                3,
                channel(MonitorSelector::Only(vec![mon(9)]), default_events(), true),
            ),
            (4, channel(MonitorSelector::All, default_events(), false)),
        ]
    }

    fn doc_id(n: u128) -> ConfigDocId {
        ConfigDocId::from_uuid(Uuid::from_u128(n))
    }

    /// Incident 1: auto on monitor 1, confirmed after a minute, resolved after five.
    /// Incident 2: manual over monitors 1 and 2, opened. Incident 3: auto on monitor 3 that
    /// flapped (detected, resolved: never confirmed). Every event authored by node 7.
    fn incident_rows() -> Vec<AlertingWrite> {
        use AlertingWrite::{InsertIncident, InsertIncidentEvent};
        vec![
            InsertIncident(identity(1, Some(1), T0)),
            InsertIncidentEvent(event(11, 1, T0, detected(), 7)),
            InsertIncidentEvent(event(12, 1, T0 + 60 * SEC, IncidentChange::Confirmed, 7)),
            InsertIncidentEvent(event(13, 1, T0 + 300 * SEC, resolved(), 7)),
            InsertIncident(identity(2, None, T0 + 10 * SEC)),
            InsertIncidentEvent(event(
                21,
                2,
                T0 + 10 * SEC,
                IncidentChange::Opened(Opened {
                    title: "Database maintenance overrun".into(),
                    impact: Impact::Major,
                    monitors: vec![mon(1), mon(2)],
                    message: None,
                }),
                7,
            )),
            InsertIncident(identity(3, Some(3), T0)),
            InsertIncidentEvent(event(31, 3, T0, detected(), 7)),
            InsertIncidentEvent(event(32, 3, T0 + 20 * SEC, resolved(), 7)),
        ]
    }

    fn channel_rows(set_at: Option<i64>) -> Vec<AlertingWrite> {
        let mut writes = Vec::new();
        for (n, spec) in channels() {
            writes.push(AlertingWrite::InsertDoc(doc_identity(n, DocType::Channel)));
            writes.push(AlertingWrite::InsertDocEvent(doc_event(
                100 + n,
                n,
                set_at.unwrap_or(10),
                DocChange::Set(spec.canonical_json().unwrap()),
            )));
        }
        writes
    }

    async fn seed(store: &MemoryStore, writes: Vec<AlertingWrite>) {
        for batch in pack_alerting(writes).unwrap() {
            store.apply_alerting(&batch).await.unwrap();
        }
    }

    fn snapshot(at_ms: i64) -> Arc<HealthSnapshot> {
        let watched = |name: &str| WatchedHealth {
            name: name.into(),
            monitor_type: MonitorType::Tcp,
            revision_id: RevisionId::from_uuid(Uuid::from_u128(1)),
            health: MonitorHealth {
                state: HealthState::Down,
                reason: None,
                counted: 0,
                failing: 0,
                probes: Vec::new(),
                last_run: None,
            },
            operational_since_ms: None,
            down_since_ms: None,
        };
        Arc::new(HealthSnapshot {
            at_ms,
            monitors: [(mon(1), watched("Checkout")), (mon(2), watched("Billing"))]
                .into_iter()
                .collect(),
        })
    }

    struct Peer {
        store: Arc<MemoryStore>,
        projection: Arc<IncidentProjection>,
        materializer: Materializer,
        _snapshots: watch::Sender<Arc<HealthSnapshot>>,
    }

    impl Peer {
        async fn new(
            me: u128,
            store: Arc<MemoryStore>,
            clock: Arc<TestClock>,
            snap: Arc<HealthSnapshot>,
        ) -> Peer {
            let projection = Arc::new(IncidentProjection::new(store.clone(), clock.clone()));
            projection.refresh().await.unwrap();
            let (tx, rx) = watch::channel(snap);
            let materializer =
                Materializer::new(store.clone(), projection.clone(), rx, node(me), clock);
            Peer {
                store,
                projection,
                materializer,
                _snapshots: tx,
            }
        }
    }

    async fn outbox(store: &MemoryStore) -> Vec<Notification> {
        store
            .notifications_since(notification_cursor(0), 10_000)
            .await
            .unwrap()
            .into_iter()
            .map(Result::unwrap)
            .collect()
    }

    fn clock_at(ms: i64) -> Arc<TestClock> {
        Arc::new(TestClock(AtomicI64::new(ms)))
    }

    async fn seeded_store(channels_created_at: Option<i64>) -> Arc<MemoryStore> {
        let store = Arc::new(MemoryStore::new());
        seed(&store, incident_rows()).await;
        seed(&store, channel_rows(channels_created_at)).await;
        store
    }

    #[tokio::test]
    async fn notifications_exist_once_per_event_and_channel() {
        // Incident 1 confirms (channels 1 and 2) and resolves (channel 1); incident 2 opens
        // (channels 1 and 2: it names monitor 1); incident 3 never confirmed; channel 3 does
        // not route monitors 1 and 2; channel 4 is disabled.
        let now = clock_at(T0 + 600 * SEC);
        let a = Peer::new(7, seeded_store(None).await, now.clone(), snapshot(T0)).await;
        let b = Peer::new(8, seeded_store(None).await, now.clone(), snapshot(T0)).await;

        a.materializer.author_pass().await;
        b.materializer.author_pass().await;
        assert_eq!(outbox(&a.store).await.len(), 5);
        assert!(
            outbox(&b.store).await.is_empty(),
            "node 8 authored nothing, so the author pass writes nothing"
        );

        // Node 8 repairs: every event is older than a minute. Its rows are byte-identical to
        // the author's.
        b.materializer.repair_pass().await;
        let (rows_a, rows_b) = (outbox(&a.store).await, outbox(&b.store).await);
        assert_eq!(rows_a, rows_b);
        let mut ids: Vec<_> = rows_a.iter().map(|n| n.notification_id.clone()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 5);
        let channels_of = |on: NotifyOn| {
            let mut c: Vec<u128> = rows_a
                .iter()
                .filter(|n| n.on == on)
                .map(|n| n.channel_id.as_uuid().as_u128())
                .collect();
            c.sort();
            c
        };
        assert_eq!(channels_of(NotifyOn::Opened), vec![1, 1, 2, 2]);
        assert_eq!(channels_of(NotifyOn::Resolved), vec![1]);
        assert!(
            rows_a
                .iter()
                .all(|n| n.created_at.0 == n.payload.occurred_at.0),
            "rendered at the event's own clock"
        );

        // Both nodes writing into one store, in any order and any number of times, add
        // nothing.
        let shared = seeded_store(None).await;
        let c = Peer::new(7, shared.clone(), now.clone(), snapshot(T0)).await;
        let d = Peer::new(8, shared.clone(), now.clone(), snapshot(T0)).await;
        d.materializer.repair_pass().await;
        c.materializer.author_pass().await;
        c.materializer.repair_pass().await;
        d.materializer.repair_pass().await;
        c.materializer.author_pass().await;
        assert_eq!(outbox(&shared).await, rows_a);
        assert_eq!(c.projection.changed_since(0).len(), 3);
    }

    #[tokio::test]
    async fn payloads_name_monitors_and_never_the_target() {
        let now = clock_at(T0 + 600 * SEC);
        let a = Peer::new(7, seeded_store(None).await, now, snapshot(T0)).await;
        a.materializer.author_pass().await;
        let rows = outbox(&a.store).await;
        let json: String = rows
            .iter()
            .map(|n| n.payload.canonical_json().unwrap())
            .collect();
        assert!(json.contains("Checkout is down"), "{json}");
        assert!(json.contains("Billing"), "{json}");
        assert!(!json.contains("hooks.example.com") && !json.contains("secret-path"));
        // A monitor the watcher does not know renders by the start of its id.
        let detail = a
            .projection
            .get(IncidentId::from_uuid(Uuid::from_u128(1)))
            .unwrap();
        let named = materialize(
            &detail,
            &[(doc_id(1), ChannelTimeline::fixed(channels().remove(0).1))],
            &BTreeMap::new(),
        );
        assert!(
            named[0].payload.title.contains("monitor 00000000"),
            "{}",
            named[0].payload.title
        );
    }

    #[tokio::test]
    async fn nothing_is_written_before_the_first_health_snapshot_names_the_monitors() {
        let now = clock_at(T0 + 600 * SEC);
        let a = Peer::new(
            7,
            seeded_store(None).await,
            now,
            Arc::new(HealthSnapshot::default()),
        )
        .await;
        a.materializer.author_pass().await;
        a.materializer.repair_pass().await;
        assert!(outbox(&a.store).await.is_empty());
    }

    #[tokio::test]
    async fn repair_leaves_young_events_to_their_author_and_a_new_channel_gets_no_history() {
        // Events are 30 s old: not repaired.
        let young = clock_at(T0 + 30 * SEC);
        let b = Peer::new(8, seeded_store(None).await, young, snapshot(T0)).await;
        b.materializer.repair_pass().await;
        assert!(outbox(&b.store).await.is_empty());

        // Channels created after every event hear about none of them.
        let late = clock_at(T0 + 600 * SEC);
        let c = Peer::new(
            8,
            seeded_store(Some(T0 + 500 * SEC)).await,
            late,
            snapshot(T0),
        )
        .await;
        c.materializer.repair_pass().await;
        assert!(outbox(&c.store).await.is_empty());
    }

    #[tokio::test]
    async fn the_written_set_forgets_what_leaves_the_window() {
        let now = clock_at(T0 + 600 * SEC);
        let a = Peer::new(7, seeded_store(None).await, now.clone(), snapshot(T0)).await;
        a.materializer.author_pass().await;
        assert_eq!(a.materializer.written_len(), 5);
        now.0.store(T0 + WINDOW_MS + 600 * SEC, Ordering::SeqCst);
        a.materializer.author_pass().await;
        assert_eq!(a.materializer.written_len(), 0);
    }

    /// A channel document with one `set` per `(clock, spec)`.
    fn channel_versions(n: u128, versions: &[(i64, ChannelSpec)]) -> Vec<AlertingWrite> {
        let mut writes = vec![AlertingWrite::InsertDoc(doc_identity(n, DocType::Channel))];
        for (i, (clock, spec)) in versions.iter().enumerate() {
            writes.push(AlertingWrite::InsertDocEvent(doc_event(
                500 + i as u128,
                n,
                *clock,
                DocChange::Set(spec.canonical_json().unwrap()),
            )));
        }
        writes
    }

    /// Incident 1 (auto, monitor 1): confirmed at T0 + 60 s, resolved at T0 + 300 s; incident 2
    /// (manual, monitors 1 and 2): opened at T0 + 10 s.
    async fn store_with_channel(versions: &[(i64, ChannelSpec)]) -> Arc<MemoryStore> {
        let store = Arc::new(MemoryStore::new());
        let mut rows = incident_rows();
        rows.retain(|w| match w {
            AlertingWrite::InsertIncident(i) => i.incident_id.as_uuid().as_u128() != 3,
            AlertingWrite::InsertIncidentEvent(e) => e.incident_id.as_uuid().as_u128() != 3,
            _ => true,
        });
        seed(&store, rows).await;
        seed(&store, channel_versions(1, versions)).await;
        store
    }

    async fn outbox_events(store: &Arc<MemoryStore>) -> Vec<i64> {
        let mut at: Vec<i64> = outbox(store).await.iter().map(|n| n.created_at.0).collect();
        at.sort();
        at
    }

    #[tokio::test]
    async fn a_channel_that_was_disabled_hears_nothing_from_that_time_after_re_enabling() {
        let on = || channel(MonitorSelector::All, default_events(), true);
        let off = || channel(MonitorSelector::All, default_events(), false);
        // Disabled from T0 - 100 s to T0 + 200 s: the manual open (T0 + 10 s) and the confirm
        // (T0 + 60 s) fall inside, the resolve (T0 + 300 s) after it.
        let store =
            store_with_channel(&[(10, on()), (T0 - 100 * SEC, off()), (T0 + 200 * SEC, on())])
                .await;
        let a = Peer::new(7, store.clone(), clock_at(T0 + 600 * SEC), snapshot(T0)).await;
        a.materializer.author_pass().await;
        a.materializer.repair_pass().await;
        assert_eq!(outbox_events(&store).await, vec![T0 + 300 * SEC]);
    }

    #[tokio::test]
    async fn widening_a_channel_does_not_backfill_and_an_earlier_change_applies() {
        let only_9 = || channel(MonitorSelector::Only(vec![mon(9)]), default_events(), true);
        let all = || channel(MonitorSelector::All, default_events(), true);
        // Widened at T0 + 200 s: the earlier events are not announced, the later one is.
        let store = store_with_channel(&[(10, only_9()), (T0 + 200 * SEC, all())]).await;
        let a = Peer::new(7, store.clone(), clock_at(T0 + 600 * SEC), snapshot(T0)).await;
        a.materializer.author_pass().await;
        a.materializer.repair_pass().await;
        assert_eq!(outbox_events(&store).await, vec![T0 + 300 * SEC]);

        // Widened at T0 - 100 s and narrowed again at T0 + 400 s: what was in force at each
        // event decides, so all three notifiable events route.
        let store = store_with_channel(&[
            (10, only_9()),
            (T0 - 100 * SEC, all()),
            (T0 + 400 * SEC, only_9()),
        ])
        .await;
        let b = Peer::new(8, store.clone(), clock_at(T0 + 600 * SEC), snapshot(T0)).await;
        b.materializer.repair_pass().await;
        assert_eq!(
            outbox_events(&store).await,
            vec![T0 + 10 * SEC, T0 + 60 * SEC, T0 + 300 * SEC]
        );
    }

    // ---- Announcements (status pages design §D6) ----

    use meshuptime_domain::config_doc::{ConfigDocEvent, ConfigDocIdentity};
    use meshuptime_domain::ids::ConfigDocEventId;
    use meshuptime_domain::status::{AnnouncementSpec, PageSelector, Severity};
    use std::sync::atomic::AtomicUsize;

    fn notice(published: bool, notify: bool) -> AnnouncementSpec {
        AnnouncementSpec {
            title: "Planned database upgrade".into(),
            body: "Expect brief errors.".into(),
            severity: Severity::Warning,
            pages: PageSelector::All,
            published,
            starts_at_ms: Some(T0 + 3_600 * SEC),
            ends_at_ms: Some(T0 + 7_200 * SEC),
            notify,
        }
    }

    /// A `set` of announcement `doc` at `clock`, written by node `by`.
    fn ann_event(
        n: u128,
        doc: u128,
        clock: i64,
        spec: &AnnouncementSpec,
        by: u128,
    ) -> ConfigDocEvent {
        ConfigDocEvent {
            event_id: ConfigDocEventId::from_uuid(Uuid::from_u128(n)),
            doc_id: doc_id(doc),
            clock: RevisionClock(clock),
            change: DocChange::Set(spec.canonical_json().unwrap()),
            author: Author {
                node_id: node(by),
                principal: PrincipalId::system(),
            },
            created_at: TimestampMs(clock),
        }
    }

    fn ann_identity(doc: u128) -> ConfigDocIdentity {
        doc_identity(doc, DocType::Announcement)
    }

    fn announcement_rows(doc: u128, events: Vec<ConfigDocEvent>) -> Vec<AlertingWrite> {
        let mut writes = vec![AlertingWrite::InsertDoc(ann_identity(doc))];
        writes.extend(events.into_iter().map(AlertingWrite::InsertDocEvent));
        writes
    }

    fn hears_announcements(enabled: bool, monitors: MonitorSelector) -> ChannelSpec {
        channel(
            monitors,
            vec![NotifyOn::Resolved, NotifyOn::Announcement],
            enabled,
        )
    }

    /// Channels created at `at`: 201 (opted in), 202 (the default events: not opted in),
    /// 203 (opted in, disabled), 204 (opted in, narrowed to monitor 9: the selector does not
    /// apply to announcements).
    fn announcement_channels(at: i64) -> Vec<AlertingWrite> {
        let specs = [
            (201, hears_announcements(true, MonitorSelector::All)),
            (202, channel(MonitorSelector::All, default_events(), true)),
            (203, hears_announcements(false, MonitorSelector::All)),
            (
                204,
                hears_announcements(true, MonitorSelector::Only(vec![mon(9)])),
            ),
        ];
        let mut writes = Vec::new();
        for (n, spec) in specs {
            writes.push(AlertingWrite::InsertDoc(doc_identity(n, DocType::Channel)));
            writes.push(AlertingWrite::InsertDocEvent(doc_event(
                n + 1000,
                n,
                at,
                DocChange::Set(spec.canonical_json().unwrap()),
            )));
        }
        writes
    }

    fn channel_ids(rows: &[Notification]) -> Vec<u128> {
        let mut ids: Vec<u128> = rows
            .iter()
            .map(|n| n.channel_id.as_uuid().as_u128())
            .collect();
        ids.sort();
        ids
    }

    /// A store that counts what the announcement pass reads and writes.
    struct Counted {
        inner: Arc<MemoryStore>,
        counts: AtomicUsize,
        heads: AtomicUsize,
        event_reads: Mutex<Vec<Vec<ConfigDocId>>>,
        writes: AtomicUsize,
        /// While set, reads of announcements' events fail.
        fail_events: std::sync::atomic::AtomicBool,
        /// While set, reads of channels' events fail.
        fail_channels: std::sync::atomic::AtomicBool,
    }

    impl Counted {
        fn new(inner: Arc<MemoryStore>) -> Arc<Counted> {
            Arc::new(Counted {
                inner,
                counts: AtomicUsize::new(0),
                heads: AtomicUsize::new(0),
                event_reads: Mutex::new(Vec::new()),
                writes: AtomicUsize::new(0),
                fail_events: std::sync::atomic::AtomicBool::new(false),
                fail_channels: std::sync::atomic::AtomicBool::new(false),
            })
        }

        /// (count probes, head reads, announcement event reads, writes) so far.
        fn tally(&self) -> (usize, usize, usize, usize) {
            (
                self.counts.load(Ordering::SeqCst),
                self.heads.load(Ordering::SeqCst),
                self.event_reads.lock().unwrap().len(),
                self.writes.load(Ordering::SeqCst),
            )
        }

        fn last_event_read(&self) -> Vec<u128> {
            self.event_reads
                .lock()
                .unwrap()
                .last()
                .map(|ids| ids.iter().map(|d| d.as_uuid().as_u128()).collect())
                .unwrap_or_default()
        }
    }

    #[async_trait::async_trait]
    impl AlertingState for Counted {
        async fn apply_alerting(
            &self,
            w: &[AlertingWrite],
        ) -> Result<meshuptime_storage::WriteReceipt, meshuptime_storage::StorageError> {
            self.writes.fetch_add(1, Ordering::SeqCst);
            self.inner.apply_alerting(w).await
        }
        async fn incident(
            &self,
            id: IncidentId,
        ) -> Result<
            Option<meshuptime_storage::Loaded<IncidentIdentity>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.incident(id).await
        }
        async fn incidents(
            &self,
            after: Option<String>,
            limit: u32,
        ) -> Result<
            meshuptime_storage::KeysetPage<IncidentIdentity, String>,
            meshuptime_storage::StorageError,
        > {
            self.inner.incidents(after, limit).await
        }
        async fn incident_events(
            &self,
            ids: &[IncidentId],
        ) -> Result<Vec<meshuptime_storage::Loaded<IncidentEvent>>, meshuptime_storage::StorageError>
        {
            self.inner.incident_events(ids).await
        }
        async fn incident_events_since(
            &self,
            after: Option<(i64, IncidentEventId)>,
            limit: u32,
        ) -> Result<Vec<meshuptime_storage::Loaded<IncidentEvent>>, meshuptime_storage::StorageError>
        {
            self.inner.incident_events_since(after, limit).await
        }
        async fn config_docs(
            &self,
            t: DocType,
        ) -> Result<
            Vec<meshuptime_storage::Loaded<ConfigDocIdentity>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.config_docs(t).await
        }
        async fn config_doc_events(
            &self,
            d: &[ConfigDocId],
        ) -> Result<Vec<meshuptime_storage::Loaded<ConfigDocEvent>>, meshuptime_storage::StorageError>
        {
            // Channel timelines read channels' events; only announcements' are counted.
            let channels = [201, 202, 203, 204, 205].map(doc_id);
            let down = || {
                Err(meshuptime_storage::StorageError::Unavailable(
                    "the replica is down".into(),
                ))
            };
            if d.iter().all(|id| channels.contains(id)) {
                if self.fail_channels.load(Ordering::SeqCst) {
                    return down();
                }
            } else {
                self.event_reads.lock().unwrap().push(d.to_vec());
                if self.fail_events.load(Ordering::SeqCst) {
                    return down();
                }
            }
            self.inner.config_doc_events(d).await
        }
        async fn config_doc_heads(
            &self,
            t: DocType,
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_storage::DocHead>>,
            meshuptime_storage::StorageError,
        > {
            self.heads.fetch_add(1, Ordering::SeqCst);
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
            self.counts.fetch_add(1, Ordering::SeqCst);
            self.inner.config_doc_counts(t).await
        }
        async fn notifications_since(
            &self,
            a: Option<(i64, NotificationId)>,
            l: u32,
        ) -> Result<Vec<meshuptime_storage::Loaded<Notification>>, meshuptime_storage::StorageError>
        {
            self.inner.notifications_since(a, l).await
        }
        async fn notifications_before(
            &self,
            b: Option<(i64, NotificationId)>,
            l: u32,
        ) -> Result<Vec<meshuptime_storage::Loaded<Notification>>, meshuptime_storage::StorageError>
        {
            self.inner.notifications_before(b, l).await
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
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_domain::notify::Attempt>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.attempts(ids).await
        }
        async fn node_notifiers(
            &self,
        ) -> Result<
            Vec<meshuptime_storage::Loaded<meshuptime_domain::notify::NodeNotifiers>>,
            meshuptime_storage::StorageError,
        > {
            self.inner.node_notifiers().await
        }
    }

    /// Node `me`'s materializer over `store`. The announcement pass needs neither the incident
    /// projection nor monitor names.
    fn materializer_over(
        store: Arc<dyn AlertingState>,
        me: u128,
        clock: Arc<TestClock>,
    ) -> Materializer {
        let projection = Arc::new(IncidentProjection::new(store.clone(), clock.clone()));
        let (_, rx) = watch::channel(Arc::new(HealthSnapshot::default()));
        Materializer::new(store, projection, rx, node(me), clock)
    }

    async fn announcement_store(writes: Vec<Vec<AlertingWrite>>) -> Arc<MemoryStore> {
        let store = Arc::new(MemoryStore::new());
        for w in writes {
            seed(&store, w).await;
        }
        store
    }

    #[tokio::test]
    async fn the_author_writes_announcement_rows_at_once() {
        let store = announcement_store(vec![
            announcement_channels(10),
            announcement_rows(300, vec![ann_event(301, 300, T0, &notice(true, true), 7)]),
        ])
        .await;
        let clock = clock_at(T0 + SEC);
        let author = materializer_over(store.clone(), 7, clock.clone());
        author.announcement_pass().await;
        let rows = outbox(&store).await;
        // The opted-in, enabled channels; the monitor selector does not narrow it.
        assert_eq!(channel_ids(&rows), vec![201, 204]);
        let identity = ann_identity(300);
        let event = ann_event(301, 300, T0, &notice(true, true), 7);
        for n in &rows {
            assert_eq!(
                n.source,
                NotificationSource::Announcement {
                    announcement_id: doc_id(300),
                    event_id: event.event_id,
                }
            );
            assert_eq!(n.on, NotifyOn::Announcement);
            assert!(n.monitor_ids.is_empty());
            assert_eq!(n.created_at, TimestampMs(T0), "the publication's clock");
            assert_eq!(n.created_by_node, node(7), "its author");
            assert_eq!(n.payload.title, "Announcement: Planned database upgrade");
            assert!(n.payload.text.starts_with("Expect brief errors."));
            assert!(!n.payload.text.contains("hooks.example.com"));
            assert_eq!(n.payload.incident_id, None);
        }
        assert_eq!(rows, {
            let mut want = materialize_announcement(
                &identity,
                &[event],
                &[
                    (
                        doc_id(201),
                        ChannelTimeline::fixed(hears_announcements(true, MonitorSelector::All)),
                    ),
                    (
                        doc_id(204),
                        ChannelTimeline::fixed(hears_announcements(
                            true,
                            MonitorSelector::Only(vec![mon(9)]),
                        )),
                    ),
                ],
            );
            want.sort_by_key(|n| (n.created_at, n.notification_id.clone()));
            want
        });
        assert_eq!(author.written_len(), 2);

        // An edit (it changes the head) notifies nobody again; a draft notifies nobody.
        let mut edited = notice(true, true);
        edited.body = "A typo fixed.".into();
        seed(
            &store,
            vec![AlertingWrite::InsertDocEvent(ann_event(
                302,
                300,
                T0 + 2 * SEC,
                &edited,
                7,
            ))],
        )
        .await;
        seed(
            &store,
            announcement_rows(
                310,
                vec![ann_event(311, 310, T0 + 2 * SEC, &notice(false, true), 7)],
            ),
        )
        .await;
        clock.0.store(T0 + 3 * SEC, Ordering::SeqCst);
        author.announcement_pass().await;
        assert_eq!(outbox(&store).await, rows);
        // Published later with notify: that is the second announcement's publication.
        seed(
            &store,
            vec![AlertingWrite::InsertDocEvent(ann_event(
                312,
                310,
                T0 + 4 * SEC,
                &notice(true, true),
                7,
            ))],
        )
        .await;
        clock.0.store(T0 + 5 * SEC, Ordering::SeqCst);
        author.announcement_pass().await;
        let later = outbox(&store).await;
        assert_eq!(later.len(), 4);
        assert!(
            later
                .iter()
                .filter(|n| n.created_at == TimestampMs(T0 + 4 * SEC))
                .count()
                == 2
        );
    }

    #[tokio::test]
    async fn other_nodes_repair_after_a_minute() {
        let rows = || {
            vec![
                announcement_channels(10),
                announcement_rows(300, vec![ann_event(301, 300, T0, &notice(true, true), 7)]),
                // Published, then deleted before anyone wrote its rows: nothing to send.
                announcement_rows(
                    320,
                    vec![
                        ann_event(321, 320, T0, &notice(true, true), 7),
                        doc_event(322, 320, T0 + 10 * SEC, DocChange::Deleted),
                    ],
                ),
            ]
        };
        let store = announcement_store(rows()).await;
        let clock = clock_at(T0 + 30 * SEC);
        let other = materializer_over(store.clone(), 8, clock.clone());
        other.announcement_pass().await;
        assert!(
            outbox(&store).await.is_empty(),
            "left to its author for a minute"
        );
        clock.0.store(T0 + 61 * SEC, Ordering::SeqCst);
        other.announcement_pass().await;
        let repaired = outbox(&store).await;
        assert_eq!(channel_ids(&repaired), vec![201, 204]);
        assert!(
            repaired.iter().all(|n| n.created_by_node == node(7)),
            "the author's rows"
        );

        // Where the author already wrote them, the repair finds them and writes nothing.
        let shared = announcement_store(rows()).await;
        let author = materializer_over(shared.clone(), 7, clock_at(T0 + SEC));
        author.announcement_pass().await;
        assert_eq!(outbox(&shared).await, repaired, "the same rows");
        let counted = Counted::new(shared.clone());
        let late = materializer_over(counted.clone(), 8, clock_at(T0 + 61 * SEC));
        late.announcement_pass().await;
        assert_eq!(counted.tally().3, 0, "nothing written");
        assert_eq!(late.written_len(), 2, "but remembered");
        assert_eq!(outbox(&shared).await, repaired);
    }

    /// A channel document with one `set` per `(clock, spec)`, its event ids its own.
    fn channel_history(n: u128, versions: &[(i64, ChannelSpec)]) -> Vec<AlertingWrite> {
        let mut writes = vec![AlertingWrite::InsertDoc(doc_identity(n, DocType::Channel))];
        for (i, (clock, spec)) in versions.iter().enumerate() {
            writes.push(AlertingWrite::InsertDocEvent(doc_event(
                n * 100 + i as u128,
                n,
                *clock,
                DocChange::Set(spec.canonical_json().unwrap()),
            )));
        }
        writes
    }

    #[tokio::test]
    async fn a_channel_created_after_publication_hears_nothing() {
        let opted_in = hears_announcements(true, MonitorSelector::All);
        let store = announcement_store(vec![
            // 201 opted in before; 202 created after the publication.
            channel_history(201, &[(10, opted_in.clone())]),
            channel_history(202, &[(T0 + 10 * SEC, opted_in.clone())]),
            // 205 existed but opted in only after it.
            channel_history(
                205,
                &[
                    (10, channel(MonitorSelector::All, default_events(), true)),
                    (T0 + 10 * SEC, opted_in.clone()),
                ],
            ),
            announcement_rows(300, vec![ann_event(301, 300, T0, &notice(true, true), 7)]),
        ])
        .await;
        let author = materializer_over(store.clone(), 7, clock_at(T0 + 20 * SEC));
        author.announcement_pass().await;
        assert_eq!(channel_ids(&outbox(&store).await), vec![201]);
        // A node that repairs decides the same.
        let other = materializer_over(store.clone(), 8, clock_at(T0 + 120 * SEC));
        other.announcement_pass().await;
        assert_eq!(channel_ids(&outbox(&store).await), vec![201]);
    }

    #[tokio::test]
    async fn publications_older_than_the_window_are_ignored() {
        let late = T0 + WINDOW_MS + SEC;
        let mut edited = notice(true, true);
        edited.body = "Edited a day later.".into();
        let store = announcement_store(vec![
            announcement_channels(10),
            // Published a day ago, edited just now: the head is new, the publication is not.
            announcement_rows(
                300,
                vec![
                    ann_event(301, 300, T0, &notice(true, true), 7),
                    ann_event(302, 300, late - SEC, &edited, 7),
                ],
            ),
            announcement_rows(310, vec![ann_event(311, 310, T0, &notice(true, true), 8)]),
        ])
        .await;
        for me in [7, 8, 9] {
            let m = materializer_over(store.clone(), me, clock_at(late));
            m.announcement_pass().await;
        }
        assert!(outbox(&store).await.is_empty());
        // One just inside the window is still written.
        seed(
            &store,
            announcement_rows(
                330,
                vec![ann_event(
                    331,
                    330,
                    late - WINDOW_MS + SEC,
                    &notice(true, true),
                    8,
                )],
            ),
        )
        .await;
        let m = materializer_over(store.clone(), 9, clock_at(late));
        m.announcement_pass().await;
        assert_eq!(outbox(&store).await.len(), 2);
    }

    #[tokio::test]
    async fn unchanged_heads_load_no_history() {
        let store = announcement_store(vec![
            announcement_channels(10),
            announcement_rows(300, vec![ann_event(301, 300, T0, &notice(true, true), 7)]),
        ])
        .await;
        let counted = Counted::new(store.clone());
        let clock = clock_at(T0 + SEC);
        let m = materializer_over(counted.clone(), 7, clock.clone());
        let pass = |ms: i64| {
            clock.0.store(ms, Ordering::SeqCst);
            m.announcement_pass()
        };
        // First pass: the probe, the heads, the new document's events, its rows.
        pass(T0 + SEC).await;
        assert_eq!(counted.tally(), (1, 1, 1, 1));
        assert_eq!(counted.last_event_read(), vec![300]);
        // Nothing changed: the probe alone.
        pass(T0 + 6 * SEC).await;
        pass(T0 + 11 * SEC).await;
        assert_eq!(counted.tally(), (3, 1, 1, 1));
        // A new announcement changes the count: the heads are read again, and only the new
        // document's history.
        seed(
            &store,
            announcement_rows(
                310,
                vec![ann_event(311, 310, T0 + 12 * SEC, &notice(false, true), 9)],
            ),
        )
        .await;
        pass(T0 + 16 * SEC).await;
        assert_eq!(counted.tally(), (4, 2, 2, 1));
        assert_eq!(counted.last_event_read(), vec![310]);
        // A head without a publication stays pending until it is a minute old (an earlier
        // publication may still be on its way), then settles.
        pass(T0 + 21 * SEC).await;
        assert_eq!(counted.tally(), (5, 2, 3, 1), "a young draft: read again");
        pass(T0 + 12 * SEC + REPAIR_AFTER_MS).await;
        assert_eq!(counted.tally(), (6, 2, 4, 1));
        pass(T0 + 17 * SEC + REPAIR_AFTER_MS).await;
        assert_eq!(
            counted.tally(),
            (7, 2, 4, 1),
            "a draft a minute old is settled"
        );
        // Every five minutes the heads are read again regardless; unchanged ones load nothing.
        pass(T0 + 16 * SEC + ANNOUNCEMENT_RELOAD_MS).await;
        assert_eq!(counted.tally(), (8, 3, 4, 1));
        // Another node's young publication stays pending: its events are read each pass
        // until its rows are written, a minute after it.
        let t = T0 + 16 * SEC + ANNOUNCEMENT_RELOAD_MS;
        seed(
            &store,
            vec![AlertingWrite::InsertDocEvent(ann_event(
                312,
                310,
                t + SEC,
                &notice(true, true),
                9,
            ))],
        )
        .await;
        pass(t + 5 * SEC).await;
        assert_eq!(counted.tally(), (9, 4, 5, 1));
        pass(t + 10 * SEC).await;
        assert_eq!(counted.tally(), (10, 4, 6, 1), "pending: read again");
        assert_eq!(counted.last_event_read(), vec![310]);
        pass(t + 62 * SEC).await;
        assert_eq!(counted.tally(), (11, 4, 7, 2), "repaired");
        pass(t + 67 * SEC).await;
        assert_eq!(counted.tally(), (12, 4, 7, 2), "no longer pending");
    }

    #[tokio::test]
    async fn two_nodes_write_identical_rows() {
        let events = vec![
            ann_event(301, 300, T0 - 10 * SEC, &notice(false, true), 9),
            ann_event(302, 300, T0, &notice(true, true), 9),
            ann_event(303, 300, T0 + 5 * SEC, &notice(true, false), 9),
        ];
        let mut reversed = events.clone();
        reversed.reverse();
        // The same rows, replicated in different orders.
        let a = announcement_store(vec![
            announcement_channels(10),
            announcement_rows(300, events.clone()),
        ])
        .await;
        let b = announcement_store(vec![
            announcement_rows(300, reversed),
            announcement_channels(10),
        ])
        .await;
        materializer_over(a.clone(), 7, clock_at(T0 + 70 * SEC))
            .announcement_pass()
            .await;
        materializer_over(b.clone(), 8, clock_at(T0 + 90 * SEC))
            .announcement_pass()
            .await;
        let (rows_a, rows_b) = (outbox(&a).await, outbox(&b).await);
        assert_eq!(rows_a.len(), 2);
        assert_eq!(rows_a, rows_b);
        let bytes = |rows: &[Notification]| -> Vec<String> {
            rows.iter()
                .map(|n| n.payload.canonical_json().unwrap())
                .collect()
        };
        assert_eq!(bytes(&rows_a), bytes(&rows_b));
        for n in &rows_a {
            assert_eq!(
                n.source,
                NotificationSource::Announcement {
                    announcement_id: doc_id(300),
                    event_id: ConfigDocEventId::from_uuid(Uuid::from_u128(302)),
                },
                "the publication, not the draft or the edit"
            );
            assert_eq!(n.created_by_node, node(9));
            assert_eq!(n.payload.occurred_at, TimestampMs(T0));
        }
        // Both writing into one store add nothing.
        materializer_over(a.clone(), 8, clock_at(T0 + 90 * SEC))
            .announcement_pass()
            .await;
        assert_eq!(outbox(&a).await, rows_a);
    }

    /// A node that receives a later event (a draft, or one with `notify` off) before the
    /// publication it follows does not settle on "no publication" at once: the document stays
    /// pending until its head is a minute old, so the publication that arrives meanwhile is
    /// written even though the head never changes (here its author wrote nothing).
    #[tokio::test]
    async fn a_publication_that_arrives_after_a_later_event_is_still_written() {
        for later in [notice(false, true), notice(true, false)] {
            let store = announcement_store(vec![
                announcement_channels(10),
                announcement_rows(300, vec![ann_event(302, 300, T0 + 5 * SEC, &later, 9)]),
            ])
            .await;
            let clock = clock_at(T0 + 10 * SEC);
            let other = materializer_over(store.clone(), 8, clock.clone());
            other.announcement_pass().await;
            seed(
                &store,
                vec![AlertingWrite::InsertDocEvent(ann_event(
                    301,
                    300,
                    T0,
                    &notice(true, true),
                    9,
                ))],
            )
            .await;
            clock.0.store(T0 + 20 * SEC, Ordering::SeqCst);
            other.announcement_pass().await;
            assert!(
                outbox(&store).await.is_empty(),
                "left to its author for a minute"
            );
            clock.0.store(T0 + 61 * SEC, Ordering::SeqCst);
            other.announcement_pass().await;
            let rows = outbox(&store).await;
            assert_eq!(channel_ids(&rows), vec![201, 204], "{later:?}");
            assert!(rows.iter().all(|n| n.source
                == NotificationSource::Announcement {
                    announcement_id: doc_id(300),
                    event_id: ConfigDocEventId::from_uuid(Uuid::from_u128(301)),
                }));
        }
    }

    /// A failed read of the announcements' events, or of the channels, leaves the document
    /// pending: the next pass reads it again and writes its rows, without a change of head.
    #[tokio::test]
    async fn a_failed_read_keeps_the_announcement_pending() {
        for channels_fail in [false, true] {
            let store = announcement_store(vec![
                announcement_channels(10),
                announcement_rows(300, vec![ann_event(301, 300, T0, &notice(true, true), 7)]),
            ])
            .await;
            let counted = Counted::new(store.clone());
            let flag = if channels_fail {
                &counted.fail_channels
            } else {
                &counted.fail_events
            };
            flag.store(true, Ordering::SeqCst);
            let clock = clock_at(T0 + SEC);
            let author = materializer_over(counted.clone(), 7, clock.clone());
            author.announcement_pass().await;
            assert!(outbox(&store).await.is_empty());
            flag.store(false, Ordering::SeqCst);
            clock.0.store(T0 + 6 * SEC, Ordering::SeqCst);
            author.announcement_pass().await;
            assert_eq!(
                channel_ids(&outbox(&store).await),
                vec![201, 204],
                "channels failed: {channels_fail}"
            );
            assert_eq!(
                counted.tally().1,
                1,
                "retried as pending, not by a new head read"
            );
        }
    }

    /// Design D6 at the pass: only the first publication notifies, so unpublishing and
    /// publishing again with `notify` sends nothing more; an announcement first published
    /// without `notify` notifies when it is published again with it.
    #[tokio::test]
    async fn a_republication_notifies_only_as_d6_says() {
        let rows = || {
            vec![
                announcement_channels(10),
                announcement_rows(
                    300,
                    vec![
                        ann_event(301, 300, T0, &notice(true, true), 7),
                        ann_event(302, 300, T0 + 5 * SEC, &notice(false, true), 7),
                        ann_event(303, 300, T0 + 10 * SEC, &notice(true, true), 7),
                    ],
                ),
                announcement_rows(
                    310,
                    vec![
                        ann_event(311, 310, T0, &notice(true, false), 7),
                        ann_event(312, 310, T0 + 5 * SEC, &notice(false, true), 7),
                        ann_event(313, 310, T0 + 10 * SEC, &notice(true, true), 7),
                    ],
                ),
            ]
        };
        let events_of = |rows: &[Notification]| -> Vec<u128> {
            let mut ids: Vec<u128> = rows
                .iter()
                .map(|n| match n.source {
                    NotificationSource::Announcement { event_id, .. } => {
                        event_id.as_uuid().as_u128()
                    }
                    _ => 0,
                })
                .collect();
            ids.sort();
            ids
        };
        // The author, at once.
        let store = announcement_store(rows()).await;
        materializer_over(store.clone(), 7, clock_at(T0 + 20 * SEC))
            .announcement_pass()
            .await;
        assert_eq!(events_of(&outbox(&store).await), vec![301, 301, 313, 313]);
        // Another node, after a minute, decides the same.
        let other = announcement_store(rows()).await;
        materializer_over(other.clone(), 8, clock_at(T0 + 80 * SEC))
            .announcement_pass()
            .await;
        assert_eq!(outbox(&other).await, outbox(&store).await);
    }
}
