//! The status board (design D13): one [`PageSnapshot`] per live page (drafts included, for the
//! admin `live` block and previews), recomputed from in-memory sources only: the health
//! watcher's snapshot, the incident projection and the catalog. Public reads are map lookups.
//!
//! A pass runs on a new health snapshot, a change of the projection's or the catalog's
//! generation, and every [`BOARD_TICK`] (clock-driven changes: maintenance phases, announcement
//! windows), and at most once every [`BOARD_COALESCE`]: changes during that second are taken
//! by one pass after it. The uptime bars, the costly part, are computed again only when the
//! projection or the catalog changed, a monitor's creation time became known, or the minute
//! (`as_of`) moved; otherwise each (monitor, days) keeps its bars.
//!
//! A pass reads storage only to learn a monitor's creation time, once per monitor
//! (`MonitorService::created_at`, its identity's: a deleted monitor keeps it, so every node
//! shows a deleted monitor's history alike, whenever it first looked). A known time is kept for
//! good (identities are written once); an unknown monitor is asked again after
//! [`CREATED_RETRY_MS`] (its identity may still be replicating); a failed read stops that
//! pass's lookups, to be tried by a later pass. Until it is known the monitor's bars show no
//! data. A time a preview learns makes the next pass compute the bars again, as one a pass
//! learns does. These reads are made without the board's work lock, so a preview never waits
//! behind a slow storage read; only the computation, which reads memory, holds it.
//!
//! A page whose summary is equal to its last snapshot's, of the same version, keeps that
//! snapshot: a pass that changes nothing about a page serializes and hashes nothing for it,
//! and its bytes, ETag and any HTML rendered from them stay valid.
//!
//! Two boards over the same rows, the same health snapshot and the same clock produce the same
//! snapshot bytes and ETags (F13): every input is put in a total order by the domain.

use crate::config_docs::LiveDoc;
use crate::incidents::IncidentProjection;
use crate::monitors::MonitorService;
use crate::ports::Clock;
use crate::status_pages::catalog::StatusCatalog;
use crate::watcher::HealthSnapshot;
use bytes::Bytes;
use meshuptime_domain::ids::{ConfigDocEventId, ConfigDocId, IncidentId, MonitorId};
use meshuptime_domain::incident::IncidentDetail;
use meshuptime_domain::monitor::HealthState;
use meshuptime_domain::status::{
    AnnouncementDoc, AnnouncementSpec, DAY_MS, FEED_WINDOW_MS, FeedInput, FeedItem, Hostname,
    MAX_UPTIME_DAYS, PageFeed, PublicHistories, PublicIncidentDetail, PublicSummary,
    StatusPageLive, StatusPageSpec, SummaryInput, UptimeIndex, UptimeSummary, page_feed, summarize,
    summarize_with_uptime, summary_etag,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_observability::names::{STATUS_BOARD_RECOMPUTE_SECONDS, STATUS_PAGES};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{Mutex, watch};
use tokio_util::sync::CancellationToken;
mod signals;
use signals::{AnnouncementMark, Change, PageWatch};

/// Passes for clock-driven changes.
pub const BOARD_TICK: Duration = Duration::from_secs(15);
/// At most one pass this often.
pub const BOARD_COALESCE: Duration = Duration::from_secs(1);
/// A monitor whose identity is not found is looked up again after this long.
pub const CREATED_RETRY_MS: i64 = 60 * 1000;
const MINUTE_MS: i64 = 60 * 1000;

/// One page as the board computed it.
#[derive(Debug)]
pub struct PageSnapshot {
    pub page_id: ConfigDocId,
    /// `false`: a draft, never served publicly.
    pub public: bool,
    /// The page document's version (its ETag) this snapshot was computed from.
    pub version: ConfigDocEventId,
    pub updated_at: TimestampMs,
    pub summary: Arc<PublicSummary>,
    /// The summary's JSON: `summary.json`'s bytes.
    pub json: Bytes,
    /// `W/"<16 hex of SHA-256(json)>"`.
    pub etag: String,
    pub status_etag: String,
    pub live: StatusPageLive,
    pub feed: Arc<[FeedItem]>,
    pub details: Arc<BTreeMap<IncidentId, PublicIncidentDetail>>,
    /// Local render-cache generation; never used as a public validator.
    pub generation: u64,
}

/// How often the board has computed (for tests and diagnostics).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BoardStats {
    /// Passes that computed every page.
    pub passes: u64,
    /// Passes that computed the uptime bars again.
    pub uptime_passes: u64,
}

/// What the board knows of a monitor's creation.
#[derive(Clone, Copy)]
enum Created {
    /// From its identity: final, deleted or not.
    At(TimestampMs),
    /// Not found here; asked again from `retry_at` on.
    Missing { retry_at: i64 },
}

/// What passes keep between them.
#[derive(Default)]
struct Work {
    projection_generation: Option<u64>,
    since: i64,
    incidents: Arc<Vec<IncidentDetail>>,
    histories: Arc<PublicHistories>,
    catalog_generation: Option<u64>,
    announcements: Arc<Vec<AnnouncementDoc>>,
    minute: Option<i64>,
    created: BTreeMap<MonitorId, Created>,
    /// A preview learned a creation time since the last pass: the bars are computed again.
    learned: bool,
    /// Shared with the snapshots: a kept summary is neither copied nor recomputed.
    uptime: HashMap<(MonitorId, u16), Arc<UptimeSummary>>,
}

impl Work {
    fn created_at(&self) -> BTreeMap<MonitorId, TimestampMs> {
        self.created
            .iter()
            .filter_map(|(m, c)| match c {
                Created::At(at) => Some((*m, *at)),
                _ => None,
            })
            .collect()
    }
}

/// The snapshots, and the published pages by the slugs and domains they own.
#[derive(Default)]
struct View {
    catalog_generation: u64,
    pages: BTreeMap<ConfigDocId, Arc<PageSnapshot>>,
    by_slug: HashMap<String, Arc<PageSnapshot>>,
    by_domain: HashMap<String, Arc<PageSnapshot>>,
    watches: BTreeMap<ConfigDocId, PageWatch>,
    announcements: BTreeMap<ConfigDocId, AnnouncementMark>,
}

pub struct StatusBoard {
    catalog: Arc<StatusCatalog>,
    health: watch::Receiver<Arc<HealthSnapshot>>,
    projection: Arc<IncidentProjection>,
    monitors: Arc<MonitorService>,
    clock: Arc<dyn Clock>,
    /// One pass (or preview) at a time.
    work: Mutex<Work>,
    view: RwLock<Arc<View>>,
    changes: tokio::sync::broadcast::Sender<Arc<Vec<Change>>>,
    ready: AtomicBool,
    passes: AtomicU64,
    uptime_passes: AtomicU64,
}

/// The first millisecond the longest uptime window (and the 14 days of recent incidents)
/// reaches, for bars ending at `as_of`.
fn window_start(as_of: TimestampMs) -> i64 {
    let today = as_of.0.div_euclid(DAY_MS) * DAY_MS;
    today - FEED_WINDOW_MS.max((i64::from(MAX_UPTIME_DAYS) - 1) * DAY_MS)
}

fn announcement_docs(live: &[LiveDoc<AnnouncementSpec>]) -> Vec<AnnouncementDoc> {
    live.iter()
        .map(|d| AnnouncementDoc {
            id: d.identity.doc_id,
            created_at: d.identity.created_at,
            updated_at: d.updated_at,
            spec: d.spec.clone(),
        })
        .collect()
}

fn health_states(snapshot: &HealthSnapshot) -> BTreeMap<MonitorId, HealthState> {
    snapshot
        .monitors
        .iter()
        .map(|(m, w)| (*m, w.health.state))
        .collect()
}

fn snapshot(
    doc: &LiveDoc<StatusPageSpec>,
    summary: PublicSummary,
    feed: PageFeed,
    generation: u64,
) -> PageSnapshot {
    let json = Bytes::from(serde_json::to_vec(&summary).unwrap_or_default());
    let etag = summary_etag(&json);
    PageSnapshot {
        page_id: doc.identity.doc_id,
        public: doc.spec.public,
        version: doc.etag,
        updated_at: doc.updated_at,
        live: summary.live(&etag),
        status_etag: summary.status_etag.clone(),
        summary: Arc::new(summary),
        json,
        etag,
        feed: feed.items.into(),
        details: Arc::new(feed.details),
        generation,
    }
}

fn floor_minute(t: TimestampMs) -> TimestampMs {
    TimestampMs(t.0 - t.0.rem_euclid(MINUTE_MS))
}

impl StatusBoard {
    pub fn new(
        catalog: Arc<StatusCatalog>,
        health: watch::Receiver<Arc<HealthSnapshot>>,
        projection: Arc<IncidentProjection>,
        monitors: Arc<MonitorService>,
        clock: Arc<dyn Clock>,
    ) -> StatusBoard {
        StatusBoard {
            catalog,
            health,
            projection,
            monitors,
            clock,
            work: Mutex::new(Work::default()),
            view: RwLock::new(Arc::new(View::default())),
            changes: tokio::sync::broadcast::channel(16).0,
            ready: AtomicBool::new(false),
            passes: AtomicU64::new(0),
            uptime_passes: AtomicU64::new(0),
        }
    }

    /// The catalog the board computes from (services poke it after their writes).
    pub fn catalog(&self) -> &Arc<StatusCatalog> {
        &self.catalog
    }

    fn view(&self) -> Arc<View> {
        // A poisoned lock still holds a whole view: every write replaces it at once.
        self.view.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// True once a pass has computed every page: the first health snapshot has arrived and the
    /// catalog has loaded.
    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn stats(&self) -> BoardStats {
        BoardStats {
            passes: self.passes.load(Ordering::Relaxed),
            uptime_passes: self.uptime_passes.load(Ordering::Relaxed),
        }
    }

    /// A live page's snapshot, draft or published, once the board has computed it.
    pub fn snapshot(&self, page: ConfigDocId) -> Option<Arc<PageSnapshot>> {
        self.view().pages.get(&page).cloned()
    }

    pub(super) fn current_preview(&self, page: ConfigDocId) -> Option<Arc<PageSnapshot>> {
        let view = self.view();
        (view.catalog_generation == *self.catalog.generation().borrow())
            .then(|| view.pages.get(&page).cloned())
            .flatten()
    }

    /// The published page that owns `slug`. A slug a draft owns, or only a conflict loser
    /// claims, is no page.
    pub fn published_by_slug(&self, slug: &str) -> Option<Arc<PageSnapshot>> {
        self.view().by_slug.get(slug).cloned()
    }

    /// The published page that owns `host`, as for [`StatusBoard::published_by_slug`].
    pub fn published_by_domain(&self, host: &Hostname) -> Option<Arc<PageSnapshot>> {
        self.view().by_domain.get(host.as_str()).cloned()
    }

    /// The monitors among `monitors` whose creation time is due to be read (see the module
    /// doc).
    fn due(work: &Work, monitors: impl IntoIterator<Item = MonitorId>, now: i64) -> Vec<MonitorId> {
        monitors
            .into_iter()
            .filter(|m| match work.created.get(m) {
                None => true,
                Some(Created::Missing { retry_at }) => *retry_at <= now,
                Some(Created::At(_)) => false,
            })
            .collect()
    }

    /// Reads the creation times of `due`, holding no lock; stops at the first failed read.
    async fn read_created(&self, due: Vec<MonitorId>) -> Vec<(MonitorId, Option<TimestampMs>)> {
        let mut read = Vec::with_capacity(due.len());
        for m in due {
            match self.monitors.created_at(m).await {
                Ok(at) => read.push((m, at)),
                Err(error) => {
                    tracing::warn!(monitor = %m, %error, "looking up a monitor for its uptime failed; a later pass tries again");
                    break;
                }
            }
        }
        read
    }

    /// Keeps what [`StatusBoard::read_created`] read; true when a time became known.
    fn record(work: &mut Work, read: Vec<(MonitorId, Option<TimestampMs>)>, now: i64) -> bool {
        let mut learned = false;
        for (m, at) in read {
            match at {
                Some(at) => {
                    learned |= !matches!(work.created.get(&m), Some(Created::At(_)));
                    work.created.insert(m, Created::At(at));
                }
                None => {
                    // A time another reader learned meanwhile is final: keep it.
                    if !matches!(work.created.get(&m), Some(Created::At(_))) {
                        work.created.insert(
                            m,
                            Created::Missing {
                                retry_at: now + CREATED_RETRY_MS,
                            },
                        );
                    }
                }
            }
        }
        learned
    }

    /// Learns the creation times of the monitors it does not know yet: the reads hold no lock,
    /// then what they read is kept under it. True when a time became known.
    async fn look_up(&self, monitors: Vec<MonitorId>, now: i64) -> bool {
        let due = Self::due(&*self.work.lock().await, monitors, now);
        if due.is_empty() {
            return false;
        }
        let read = self.read_created(due).await;
        Self::record(&mut *self.work.lock().await, read, now)
    }

    /// One pass: every live page's snapshot from the current health, incidents and catalog.
    /// Nothing until the first health snapshot has arrived and the catalog has loaded.
    pub async fn recompute(&self) {
        let started = std::time::Instant::now();
        if self.health.borrow().at_ms == 0 || !self.catalog.is_loaded() {
            return;
        }
        let now = self.clock.now();
        let minute = floor_minute(now);
        // Each generation is read before what it versions: a change after the read is
        // announced again and taken by the next pass.
        let catalog_generation = *self.catalog.generation().borrow();
        let pages = self.catalog.pages();
        let monitors: BTreeSet<MonitorId> = pages
            .live
            .iter()
            .flat_map(|d| d.spec.components().map(|(_, _, c)| c.monitor_id))
            .collect();
        // Storage first, without the lock; what a preview learned since the last pass counts
        // as learned here.
        let learned = self
            .look_up(monitors.iter().copied().collect(), now.0)
            .await;
        let mut work = self.work.lock().await;
        work.created.retain(|m, _| monitors.contains(m));
        let learned = learned | std::mem::take(&mut work.learned);
        let health = self.health.borrow().clone();
        let projection_generation = *self.projection.subscribe().borrow();
        let since = window_start(minute);
        let mut inputs_changed = false;
        if work.projection_generation != Some(projection_generation) || work.since != since {
            work.incidents = Arc::new(self.projection.overlapping(since));
            work.histories = Arc::new(PublicHistories::new(&work.incidents));
            work.projection_generation = Some(projection_generation);
            work.since = since;
            inputs_changed = true;
        }
        if work.catalog_generation != Some(catalog_generation) {
            work.announcements = Arc::new(announcement_docs(&self.catalog.announcements()));
            work.catalog_generation = Some(catalog_generation);
            inputs_changed = true;
        }
        if inputs_changed || learned || work.minute != Some(minute.0) {
            work.uptime.clear();
            work.minute = Some(minute.0);
            self.uptime_passes.fetch_add(1, Ordering::Relaxed);
        }
        let states = health_states(&health);
        let created = work.created_at();
        let incidents = work.incidents.clone();
        let announcements = work.announcements.clone();
        let histories = work.histories.clone();
        let mut index = None;
        let previous = self.view();
        let generation = self.passes.load(Ordering::Relaxed) + 1;
        let uptime = &mut work.uptime;
        let mut view = View {
            catalog_generation,
            ..View::default()
        };
        for doc in &pages.live {
            let days = doc.spec.uptime_days;
            let input = SummaryInput {
                page_id: doc.identity.doc_id,
                spec: &doc.spec,
                health: &states,
                incidents: &incidents,
                announcements: &announcements,
                monitor_created: &created,
                now,
                as_of_minute: minute,
            };
            let summary = summarize_with_uptime(&input, |m| {
                uptime
                    .entry((m, days))
                    .or_insert_with(|| {
                        Arc::new(
                            index
                                .get_or_insert_with(|| UptimeIndex::new(&incidents))
                                .component(m, days, created.get(&m).copied(), minute),
                        )
                    })
                    .clone()
            });
            // Equal summaries of one version are equal bytes: keep them (kept uptime blocks
            // are the same `Arc`s, so the comparison is cheap).
            let feed = page_feed(
                &FeedInput {
                    page_id: input.page_id,
                    spec: input.spec,
                    incidents: &incidents,
                    histories: &histories,
                    announcements: &announcements,
                    now,
                },
                &summary,
            );
            let kept = previous
                .pages
                .get(&doc.identity.doc_id)
                .filter(|p| {
                    p.version == doc.etag
                        && *p.summary == summary
                        && p.feed.as_ref() == feed.items
                        && *p.details == feed.details
                })
                .cloned();
            let snap = kept.unwrap_or_else(|| Arc::new(snapshot(doc, summary, feed, generation)));
            view.pages.insert(doc.identity.doc_id, snap);
        }
        let (mut published, mut conflicted) = (0usize, 0usize);
        for doc in &pages.live {
            let id = doc.identity.doc_id;
            if !pages.claims.conflicts(id).is_empty() {
                conflicted += 1;
            }
            if !doc.spec.public {
                continue;
            }
            published += 1;
            let Some(snap) = view.pages.get(&id).cloned() else {
                continue;
            };
            if pages.claims.slug_owner(doc.spec.slug.as_str()) == Some(id) {
                view.by_slug.insert(doc.spec.slug.to_string(), snap.clone());
            }
            for domain in &doc.spec.domains {
                if pages.claims.domain_owner(domain.as_str()) == Some(id) {
                    view.by_domain.insert(domain.to_string(), snap.clone());
                }
            }
        }
        view.announcements = self
            .catalog
            .announcements()
            .iter()
            .map(|d| {
                (
                    d.identity.doc_id,
                    (d.etag, d.spec.state(now), d.spec.severity),
                )
            })
            .collect();
        signals::update_watches(&previous, &mut view);
        // Compute changes before the swap, publish after it so an invalidated REST read can see the new view.
        let changes = self
            .is_ready()
            .then(|| signals::diff(&previous, &view, now));
        let view = Arc::new(view);
        *self.view.write().unwrap_or_else(|e| e.into_inner()) = view.clone();
        signals::notify_watches(&view);
        if let Some(changes) = changes
            && !changes.is_empty()
        {
            let _ = self.changes.send(Arc::new(changes));
        }
        self.ready.store(true, Ordering::Release);
        self.passes.fetch_add(1, Ordering::Relaxed);
        drop(work);
        #[allow(clippy::cast_precision_loss)]
        {
            metrics::gauge!(STATUS_PAGES, "state" => "published").set(published as f64);
            metrics::gauge!(STATUS_PAGES, "state" => "draft")
                .set((pages.live.len() - published) as f64);
            metrics::gauge!(STATUS_PAGES, "state" => "conflicted").set(conflicted as f64);
        }
        metrics::histogram!(STATUS_BOARD_RECOMPUTE_SECONDS).record(started.elapsed().as_secs_f64());
    }

    /// The summary `spec` would have now, as page `page` (`None`: an unsaved page, whose
    /// component ids use the nil id and which only `all` announcements reach). Computed on
    /// demand from the same sources as a pass; nothing is kept. It reads storage only for a
    /// monitor no pass has looked up, and never waits for a pass's reads.
    pub async fn preview(&self, spec: &StatusPageSpec, page: Option<ConfigDocId>) -> PublicSummary {
        let now = self.clock.now();
        let minute = floor_minute(now);
        let monitors: Vec<MonitorId> = spec.components().map(|(_, _, c)| c.monitor_id).collect();
        let learned = self.look_up(monitors, now.0).await;
        let since = window_start(minute);
        let projection_generation = *self.projection.subscribe().borrow();
        let (created, incidents) = {
            let mut work = self.work.lock().await;
            work.learned |= learned;
            let cached = (work.projection_generation == Some(projection_generation)
                && work.since == since)
                .then(|| work.incidents.clone());
            (work.created_at(), cached)
        };
        let states = health_states(&self.health.borrow().clone());
        let incidents = incidents.unwrap_or_else(|| Arc::new(self.projection.overlapping(since)));
        let announcements = announcement_docs(&self.catalog.announcements());
        summarize(&SummaryInput {
            page_id: page.unwrap_or_else(|| ConfigDocId::from_uuid(uuid::Uuid::nil())),
            spec,
            health: &states,
            incidents: &incidents,
            announcements: &announcements,
            monitor_created: &created,
            now,
            as_of_minute: minute,
        })
    }

    /// Passes until `cancel` fires: at once, then on each change of health, the projection or
    /// the catalog and on the tick, at most once every [`BOARD_COALESCE`].
    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        let mut health = self.health.clone();
        let mut projection = self.projection.subscribe();
        let mut catalog = self.catalog.generation();
        let mut tick =
            tokio::time::interval_at(tokio::time::Instant::now() + BOARD_TICK, BOARD_TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let (mut health_open, mut projection_open, mut catalog_open) = (true, true, true);
        loop {
            // What this pass takes is seen; anything newer wakes the next one.
            health.borrow_and_update();
            projection.borrow_and_update();
            catalog.borrow_and_update();
            self.recompute().await;
            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(BOARD_COALESCE) => {}
            }
            tokio::select! {
                () = cancel.cancelled() => break,
                r = health.changed(), if health_open => health_open = r.is_ok(),
                r = projection.changed(), if projection_open => projection_open = r.is_ok(),
                r = catalog.changed(), if catalog_open => catalog_open = r.is_ok(),
                _ = tick.tick() => {}
            }
        }
    }
}
