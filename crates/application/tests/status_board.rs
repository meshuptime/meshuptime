#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What status pages are computed from and how: the incidents touching a window, the catalog of
//! live pages and announcements, and the board of per-page snapshots.

use meshuptime_application::{
    CATALOG_RELOAD_MS, CREATED_RETRY_MS, Clock, HealthSnapshot, IncidentProjection, MonitorService,
    RequestContext, StatusBoard, StatusCatalog, UuidV7Ids, WatchedHealth,
};
use meshuptime_domain::config_doc::{ConfigDocEvent, ConfigDocIdentity, DocChange, DocType};
use meshuptime_domain::ids::RevisionId;
use meshuptime_domain::ids::{
    ConfigDocEventId, ConfigDocId, IncidentEventId, IncidentId, MonitorId, NodeId, PrincipalId,
};
use meshuptime_domain::incident::{
    Detected, Impact, IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind, MergedInto,
    Opened, Resolution, ResolvedBy, Scheduled,
};
use meshuptime_domain::monitor::{Author, HealthState, MonitorHealth, MonitorType};
use meshuptime_domain::status::{
    AnnouncementSpec, Component, ComponentState, Hostname, PageSelector, Section, Severity,
    StatusPageInput, StatusPageSpec,
};
use meshuptime_domain::time::{RevisionClock, TimestampMs};
use meshuptime_observability::names::REPLICATED_ROWS_INVALID_TOTAL;
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{AlertingState, AlertingWrite};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

const T0: i64 = 1_800_000_000_000;
const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
const DAY: i64 = 24 * HOUR;

struct FixedClock(AtomicI64);

impl FixedClock {
    fn at(ms: i64) -> Arc<FixedClock> {
        Arc::new(FixedClock(AtomicI64::new(ms)))
    }

    fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for FixedClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.0.load(Ordering::SeqCst))
    }
}

fn incident(n: u128) -> IncidentId {
    IncidentId::from_uuid(Uuid::from_u128(0x1_0000 + n))
}

fn monitor_id(n: u128) -> MonitorId {
    MonitorId::from_uuid(Uuid::from_u128(n))
}

/// An incident's rows, built event by event.
struct Rows {
    identity: IncidentIdentity,
    events: Vec<IncidentEvent>,
}

impl Rows {
    fn new(n: u128, kind: IncidentKind, monitor: Option<MonitorId>, at: i64) -> Rows {
        Rows {
            identity: IncidentIdentity {
                incident_id: incident(n),
                kind,
                monitor_id: monitor,
                opened_at: TimestampMs(at),
                created_by_node: NodeId::from_uuid(Uuid::from_u128(9)),
                created_by: PrincipalId::system(),
                created_op: None,
            },
            events: Vec::new(),
        }
    }

    fn auto(n: u128, monitor: MonitorId, at: i64) -> Rows {
        Rows::new(n, IncidentKind::Auto, Some(monitor), at).push(
            at,
            IncidentChange::Detected(Detected {
                state: "down".into(),
                reason: "rule_met".into(),
            }),
        )
    }

    fn manual(n: u128, at: i64, impact: Impact, monitors: &[MonitorId]) -> Rows {
        Rows::new(n, IncidentKind::Manual, None, at).push(
            at,
            IncidentChange::Opened(Opened {
                title: format!("Incident {n}"),
                impact,
                monitors: monitors.to_vec(),
                message: None,
            }),
        )
    }

    fn maintenance(n: u128, at: i64, monitors: &[MonitorId], starts: i64, ends: i64) -> Rows {
        Rows::new(n, IncidentKind::Maintenance, None, at).push(
            at,
            IncidentChange::Scheduled(Scheduled {
                title: format!("Window {n}"),
                monitors: monitors.to_vec(),
                starts_at_ms: starts,
                ends_at_ms: ends,
                message: None,
            }),
        )
    }

    fn push(mut self, at: i64, change: IncidentChange) -> Rows {
        let seq = self.events.len() as u128 + 1;
        self.events.push(IncidentEvent {
            event_id: IncidentEventId::from_uuid(Uuid::from_u128(
                (self.identity.incident_id.as_uuid().as_u128() << 16) | seq,
            )),
            incident_id: self.identity.incident_id,
            clock: RevisionClock(at),
            change,
            author: Author {
                node_id: NodeId::from_uuid(Uuid::from_u128(9)),
                principal: PrincipalId::system(),
            },
            created_at: TimestampMs(at),
        });
        self
    }

    fn confirmed(self, at: i64) -> Rows {
        self.push(at, IncidentChange::Confirmed)
    }

    fn resolved(self, at: i64) -> Rows {
        self.push(
            at,
            IncidentChange::Resolved(Resolution {
                by: ResolvedBy::Auto,
                message: None,
            }),
        )
    }

    fn cancelled(self, at: i64) -> Rows {
        self.push(at, IncidentChange::Cancelled)
    }

    fn merged_into(self, into: IncidentId) -> Rows {
        let at = self.identity.opened_at.0 + 1;
        self.push(at, IncidentChange::Merged(MergedInto { into }))
    }

    fn writes(self) -> Vec<AlertingWrite> {
        std::iter::once(AlertingWrite::InsertIncident(self.identity))
            .chain(
                self.events
                    .into_iter()
                    .map(AlertingWrite::InsertIncidentEvent),
            )
            .collect()
    }
}

async fn put(store: &MemoryStore, rows: Vec<Rows>) {
    let writes: Vec<AlertingWrite> = rows.into_iter().flat_map(Rows::writes).collect();
    for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
        store.apply_alerting(&batch).await.unwrap();
    }
}

#[tokio::test]
async fn overlapping_returns_incidents_touching_the_window() {
    let store = Arc::new(MemoryStore::new());
    let clock = FixedClock::at(T0 + DAY);
    let since = T0;
    let m = monitor_id(1);
    put(
        &store,
        vec![
            // Unresolved, however old: in.
            Rows::auto(1, m, T0 - 30 * DAY).confirmed(T0 - 30 * DAY + MINUTE),
            Rows::auto(2, m, T0 - 30 * DAY),
            // Resolved just before: out; resolved at `since` or later: in.
            Rows::auto(3, m, T0 - DAY)
                .confirmed(T0 - DAY)
                .resolved(since - 1),
            Rows::auto(4, m, T0 - DAY)
                .confirmed(T0 - DAY)
                .resolved(since),
            Rows::manual(5, T0 - 2 * DAY, Impact::Major, &[m]).resolved(since + HOUR),
            // Windows: ending after `since` (one in progress there, one later), ending before.
            Rows::maintenance(6, T0 - 2 * DAY, &[m], T0 - HOUR, T0 + HOUR),
            Rows::maintenance(7, T0 - 2 * DAY, &[m], T0 + 3 * DAY, T0 + 4 * DAY),
            Rows::maintenance(8, T0 - 2 * DAY, &[m], T0 - 2 * HOUR, since - 1),
            // A cancelled window counts until its cancel.
            Rows::maintenance(9, T0 - 2 * DAY, &[m], T0 - HOUR, T0 + HOUR).cancelled(since - 1),
            Rows::maintenance(10, T0 - 2 * DAY, &[m], T0 - HOUR, T0 + HOUR).cancelled(since + 1),
            // A merged duplicate: its canonical incident carries it.
            Rows::auto(11, m, T0 + HOUR)
                .confirmed(T0 + HOUR + MINUTE)
                .merged_into(incident(1)),
        ],
    )
    .await;
    let projection = IncidentProjection::new(store.clone(), clock);
    projection.refresh().await.unwrap();
    let found = projection.overlapping(since);
    let ids: Vec<IncidentId> = found.iter().map(|d| d.identity.incident_id).collect();
    assert_eq!(
        ids,
        [1, 2, 4, 5, 6, 7, 10].map(incident),
        "in incident id order"
    );
    for d in &found {
        assert!(
            d.events
                .windows(2)
                .all(|w| (w[0].clock, w[0].event_id) <= (w[1].clock, w[1].event_id)),
            "events in fold order"
        );
        assert_eq!(Some(d), projection.get(d.identity.incident_id).as_ref());
    }
    assert!(
        projection.overlapping(T0 + 5 * DAY).iter().all(|d| {
            matches!(d.identity.incident_id, i if i == incident(1) || i == incident(2))
        })
    );
}

fn doc_id(n: u128) -> ConfigDocId {
    ConfigDocId::from_uuid(Uuid::from_u128(0xD0C0_0000 + n))
}

fn page_spec(
    slug: &str,
    public: bool,
    domains: &[&str],
    components: &[(MonitorId, &str)],
    uptime_days: u16,
) -> StatusPageSpec {
    StatusPageInput {
        slug: slug.into(),
        title: format!("{slug} title"),
        description: String::new(),
        home_url: None,
        public,
        uptime_days,
        domains: domains.iter().map(ToString::to_string).collect(),
        sections: vec![Section {
            name: "Services".into(),
            components: components
                .iter()
                .map(|(m, name)| Component {
                    monitor_id: *m,
                    name: (*name).into(),
                })
                .collect(),
        }],
    }
    .into_spec()
    .unwrap()
}

fn notice(title: &str, severity: Severity) -> AnnouncementSpec {
    AnnouncementSpec {
        title: title.into(),
        body: format!("{title} body"),
        severity,
        pages: PageSelector::All,
        published: true,
        starts_at_ms: None,
        ends_at_ms: None,
        notify: false,
    }
}

/// A document's identity and one `set` (written as replication would bring them).
fn doc_rows(n: u128, doc_type: DocType, created_at: i64, json: String) -> Vec<AlertingWrite> {
    vec![
        AlertingWrite::InsertDoc(ConfigDocIdentity {
            doc_id: doc_id(n),
            doc_type,
            created_at: TimestampMs(created_at),
            created_by_node: NodeId::from_uuid(Uuid::from_u128(9)),
            created_by: PrincipalId::cli(),
            created_op: None,
        }),
        set_row(n, 1, created_at, json),
    ]
}

fn set_row(n: u128, seq: u128, at: i64, json: String) -> AlertingWrite {
    AlertingWrite::InsertDocEvent(ConfigDocEvent {
        event_id: ConfigDocEventId::from_uuid(Uuid::from_u128(((0xD0C0_0000 + n) << 16) | seq)),
        doc_id: doc_id(n),
        clock: RevisionClock(at),
        change: DocChange::Set(json),
        author: Author {
            node_id: NodeId::from_uuid(Uuid::from_u128(9)),
            principal: PrincipalId::cli(),
        },
        created_at: TimestampMs(at),
    })
}

async fn apply(store: &dyn AlertingState, writes: Vec<AlertingWrite>) {
    for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
        store.apply_alerting(&batch).await.unwrap();
    }
}

async fn put_page(store: &dyn AlertingState, n: u128, created_at: i64, spec: &StatusPageSpec) {
    apply(
        store,
        doc_rows(
            n,
            DocType::StatusPage,
            created_at,
            spec.canonical_json().unwrap(),
        ),
    )
    .await;
}

async fn put_announcement(
    store: &dyn AlertingState,
    n: u128,
    created_at: i64,
    spec: &AnnouncementSpec,
) {
    apply(
        store,
        doc_rows(
            n,
            DocType::Announcement,
            created_at,
            spec.canonical_json().unwrap(),
        ),
    )
    .await;
}

/// The memory store, counting the catalog's reads.
struct Counting {
    inner: Arc<MemoryStore>,
    heads: [AtomicUsize; 2],
    probes: AtomicUsize,
}

impl Counting {
    fn new(inner: Arc<MemoryStore>) -> Arc<Counting> {
        Arc::new(Counting {
            inner,
            heads: [AtomicUsize::new(0), AtomicUsize::new(0)],
            probes: AtomicUsize::new(0),
        })
    }

    /// Head reads of pages and of announcements so far, and probes.
    fn reads(&self) -> (usize, usize, usize) {
        (
            self.heads[0].load(Ordering::SeqCst),
            self.heads[1].load(Ordering::SeqCst),
            self.probes.load(Ordering::SeqCst),
        )
    }
}

#[async_trait::async_trait]
impl AlertingState for Counting {
    async fn apply_alerting(
        &self,
        w: &[AlertingWrite],
    ) -> Result<meshuptime_storage::WriteReceipt, meshuptime_storage::StorageError> {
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
    ) -> Result<Vec<meshuptime_storage::Loaded<ConfigDocIdentity>>, meshuptime_storage::StorageError>
    {
        self.inner.config_docs(t).await
    }
    async fn config_doc_events(
        &self,
        d: &[ConfigDocId],
    ) -> Result<Vec<meshuptime_storage::Loaded<ConfigDocEvent>>, meshuptime_storage::StorageError>
    {
        self.inner.config_doc_events(d).await
    }
    async fn config_doc_heads(
        &self,
        t: DocType,
    ) -> Result<
        Vec<meshuptime_storage::Loaded<meshuptime_storage::DocHead>>,
        meshuptime_storage::StorageError,
    > {
        let i = usize::from(t == DocType::Announcement);
        self.heads[i].fetch_add(1, Ordering::SeqCst);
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
        self.probes.fetch_add(1, Ordering::SeqCst);
        self.inner.config_doc_counts(t).await
    }
    async fn notifications_since(
        &self,
        a: Option<(i64, meshuptime_domain::ids::NotificationId)>,
        l: u32,
    ) -> Result<
        Vec<meshuptime_storage::Loaded<meshuptime_domain::notify::Notification>>,
        meshuptime_storage::StorageError,
    > {
        self.inner.notifications_since(a, l).await
    }
    async fn notifications_before(
        &self,
        b: Option<(i64, meshuptime_domain::ids::NotificationId)>,
        l: u32,
    ) -> Result<
        Vec<meshuptime_storage::Loaded<meshuptime_domain::notify::Notification>>,
        meshuptime_storage::StorageError,
    > {
        self.inner.notifications_before(b, l).await
    }
    async fn notification(
        &self,
        id: &meshuptime_domain::ids::NotificationId,
    ) -> Result<
        Option<meshuptime_storage::Loaded<meshuptime_domain::notify::Notification>>,
        meshuptime_storage::StorageError,
    > {
        self.inner.notification(id).await
    }
    async fn attempts(
        &self,
        ids: &[meshuptime_domain::ids::NotificationId],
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

fn generation(catalog: &StatusCatalog) -> u64 {
    *catalog.generation().borrow()
}

/// The catalog probes two counts per refresh and reads heads only for a type whose counts
/// moved, plus everything every five minutes; it announces a new generation only when what it
/// holds changed (and once for its first load).
#[tokio::test]
async fn the_catalog_reloads_only_when_counts_change() {
    let store = Counting::new(Arc::new(MemoryStore::new()));
    let clock = FixedClock::at(T0);
    let catalog = StatusCatalog::new(store.clone(), clock.clone());
    assert!(!catalog.is_loaded());
    let g0 = generation(&catalog);

    assert!(
        catalog.refresh().await.unwrap(),
        "the first load is a change"
    );
    assert!(catalog.is_loaded());
    assert_eq!(store.reads(), (1, 1, 2));
    assert_eq!(generation(&catalog), g0 + 1);
    assert!(catalog.pages().live.is_empty() && catalog.announcements().is_empty());

    // Nothing new: two probes, no heads.
    assert!(!catalog.refresh().await.unwrap());
    assert_eq!(store.reads(), (1, 1, 4));

    // A page arrives: only the pages are read again.
    let m = monitor_id(1);
    put_page(
        store.as_ref(),
        1,
        T0,
        &page_spec("status", true, &["status.acme.example"], &[(m, "API")], 90),
    )
    .await;
    assert!(catalog.refresh().await.unwrap());
    assert_eq!(store.reads(), (2, 1, 6));
    assert_eq!(generation(&catalog), g0 + 2);
    let pages = catalog.pages();
    assert_eq!(pages.live.len(), 1);
    assert_eq!(pages.claims.slug_owner("status"), Some(doc_id(1)));
    assert_eq!(
        pages.claims.domain_owner("status.acme.example"),
        Some(doc_id(1))
    );

    // An edit is a new event: the event count moves.
    apply(
        store.as_ref(),
        vec![set_row(
            1,
            2,
            T0 + 1,
            page_spec("renamed", true, &[], &[(m, "API")], 90)
                .canonical_json()
                .unwrap(),
        )],
    )
    .await;
    assert!(catalog.refresh().await.unwrap());
    assert_eq!(store.reads(), (3, 1, 8));
    assert_eq!(
        catalog.pages().claims.slug_owner("renamed"),
        Some(doc_id(1))
    );
    assert_eq!(catalog.pages().claims.slug_owner("status"), None);

    // An announcement: only the announcements.
    put_announcement(store.as_ref(), 2, T0, &notice("Upgrade", Severity::Info)).await;
    assert!(catalog.refresh().await.unwrap());
    assert_eq!(store.reads(), (3, 2, 10));
    assert_eq!(catalog.announcements().len(), 1);

    // Five minutes on, everything is read again; it is the same, so no new generation.
    let before = generation(&catalog);
    clock.advance(CATALOG_RELOAD_MS - 1);
    assert!(!catalog.refresh().await.unwrap());
    assert_eq!(store.reads(), (3, 2, 12));
    clock.advance(1);
    assert!(!catalog.refresh().await.unwrap());
    assert_eq!(store.reads(), (4, 3, 14));
    assert_eq!(generation(&catalog), before);
}

/// A local write pokes the catalog: it reloads at once, not at its next tick.
#[tokio::test(start_paused = true)]
async fn a_poke_reloads_at_once() {
    let store = Counting::new(Arc::new(MemoryStore::new()));
    let catalog = Arc::new(StatusCatalog::new(store.clone(), FixedClock::at(T0)));
    let cancel = CancellationToken::new();
    let task = tokio::spawn(catalog.clone().run(Duration::from_secs(5), cancel.clone()));
    let mut changes = catalog.generation();
    tokio::time::timeout(Duration::from_secs(1), changes.changed())
        .await
        .expect("the first load at once")
        .unwrap();
    assert!(catalog.is_loaded());

    put_page(
        store.as_ref(),
        1,
        T0,
        &page_spec("status", true, &[], &[(monitor_id(1), "API")], 90),
    )
    .await;
    catalog.poke();
    tokio::time::timeout(Duration::from_secs(1), changes.changed())
        .await
        .expect("a poke reloads before the next tick")
        .unwrap();
    assert_eq!(catalog.pages().live.len(), 1);

    // A poke reloads the heads even when no count moved.
    let (pages, announcements, _) = store.reads();
    catalog.poke();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(store.reads().0, pages + 1);
    assert_eq!(store.reads().1, announcements + 1);

    // Without a poke, the next tick finds the change.
    put_announcement(store.as_ref(), 2, T0, &notice("Upgrade", Severity::Info)).await;
    tokio::time::timeout(Duration::from_secs(6), changes.changed())
        .await
        .expect("the tick")
        .unwrap();
    assert_eq!(catalog.announcements().len(), 1);
    cancel.cancel();
    task.await.unwrap();
}

/// A document that does not parse is skipped, on every node alike, and counted.
#[tokio::test]
async fn invalid_documents_are_skipped_and_counted() {
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};
    let store = Arc::new(MemoryStore::new());
    let m = monitor_id(1);
    put_page(
        store.as_ref(),
        1,
        T0,
        &page_spec("good", true, &[], &[(m, "API")], 90),
    )
    .await;
    apply(
        store.as_ref(),
        doc_rows(2, DocType::StatusPage, T0, "{\"slug\":\"bad\"}".into()),
    )
    .await;
    put_announcement(store.as_ref(), 3, T0, &notice("Fine", Severity::Info)).await;
    apply(
        store.as_ref(),
        doc_rows(4, DocType::Announcement, T0, "{}".into()),
    )
    .await;

    let recorder = DebuggingRecorder::new();
    let snapshotter = recorder.snapshotter();
    let catalog = StatusCatalog::new(store, FixedClock::at(T0));
    {
        let _local = metrics::set_default_local_recorder(&recorder);
        catalog.refresh().await.unwrap();
    }
    let pages = catalog.pages();
    assert_eq!(
        pages
            .live
            .iter()
            .map(|d| d.identity.doc_id)
            .collect::<Vec<_>>(),
        [doc_id(1)]
    );
    assert_eq!(
        pages.claims.slug_owner("bad"),
        None,
        "an invalid page claims nothing"
    );
    assert_eq!(
        catalog
            .announcements()
            .iter()
            .map(|d| d.identity.doc_id)
            .collect::<Vec<_>>(),
        [doc_id(3)]
    );
    let counted: u64 = snapshotter
        .snapshot()
        .into_vec()
        .into_iter()
        .filter(|(k, ..)| {
            k.key().name() == REPLICATED_ROWS_INVALID_TOTAL
                && k.key()
                    .labels()
                    .any(|l| l.key() == "table" && l.value() == "config_doc_events")
        })
        .map(|(.., v)| if let DebugValue::Counter(n) = v { n } else { 0 })
        .sum();
    assert_eq!(counted, 2);
}

fn snapshot_of(at_ms: i64, states: &[(MonitorId, HealthState)]) -> Arc<HealthSnapshot> {
    Arc::new(HealthSnapshot {
        at_ms,
        monitors: states
            .iter()
            .map(|(m, state)| {
                (
                    *m,
                    WatchedHealth {
                        name: "a monitor name".into(),
                        monitor_type: MonitorType::Tcp,
                        revision_id: RevisionId::from_uuid(Uuid::from_u128(500)),
                        health: MonitorHealth {
                            state: *state,
                            reason: None,
                            counted: 1,
                            failing: 0,
                            probes: Vec::new(),
                            last_run: None,
                        },
                        operational_since_ms: None,
                        down_since_ms: None,
                    },
                )
            })
            .collect(),
    })
}

/// One node's status pages: its store, projection, catalog, health and board.
struct Node {
    store: Arc<MemoryStore>,
    clock: Arc<FixedClock>,
    projection: Arc<IncidentProjection>,
    catalog: Arc<StatusCatalog>,
    health: watch::Sender<Arc<HealthSnapshot>>,
    board: Arc<StatusBoard>,
}

impl Node {
    /// `monitors` may be another node's: the same monitor rows.
    fn new(store: Arc<MemoryStore>, monitors: Arc<MonitorService>) -> Node {
        let clock = FixedClock::at(T0 + 1000);
        let projection = Arc::new(IncidentProjection::new(store.clone(), clock.clone()));
        let catalog = Arc::new(StatusCatalog::new(store.clone(), clock.clone()));
        let (health, rx) = watch::channel(Arc::new(HealthSnapshot::default()));
        let board = Arc::new(StatusBoard::new(
            catalog.clone(),
            rx,
            projection.clone(),
            monitors,
            clock.clone(),
        ));
        Node {
            store,
            clock,
            projection,
            catalog,
            health,
            board,
        }
    }

    fn alone() -> Node {
        let store = Arc::new(MemoryStore::new());
        let monitors = monitor_service(store.clone());
        Node::new(store, monitors)
    }

    /// Everything read, and one pass.
    async fn compute(&self) {
        self.catalog.refresh().await.unwrap();
        self.projection.refresh().await.unwrap();
        self.board.recompute().await;
    }

    fn state_of(&self, page: ConfigDocId) -> ComponentState {
        self.board.snapshot(page).unwrap().summary.sections[0].components[0].state
    }

    fn start(&self) -> (CancellationToken, tokio::task::JoinHandle<()>) {
        let cancel = CancellationToken::new();
        (cancel.clone(), tokio::spawn(self.board.clone().run(cancel)))
    }
}

fn monitor_service(store: Arc<MemoryStore>) -> Arc<MonitorService> {
    Arc::new(MonitorService::new(
        store.clone(),
        store,
        FixedClock::at(T0 - 30 * DAY),
        Arc::new(UuidV7Ids),
    ))
}

async fn new_monitor(monitors: &MonitorService, name: &str) -> MonitorId {
    let ctx = RequestContext {
        principal: PrincipalId::cli(),
        node_id: NodeId::from_uuid(Uuid::from_u128(9)),
        idempotency_key: None,
        method: "POST",
        route: "/api/v1/monitors",
    };
    monitors
        .create(ctx, meshuptime_storage::contract::spec(name))
        .await
        .unwrap()
        .0
        .identity
        .monitor_id
}

async fn sleep_ms(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

#[tokio::test(start_paused = true)]
async fn not_ready_until_the_first_health_snapshot_and_catalog_load() {
    let n = Node::alone();
    let m = new_monitor(&monitor_service(n.store.clone()), "api").await;
    put_page(
        n.store.as_ref(),
        1,
        T0,
        &page_spec("status", true, &[], &[(m, "API")], 90),
    )
    .await;
    let (cancel, task) = n.start();
    sleep_ms(2000).await;
    assert!(!n.board.is_ready());
    assert!(n.board.snapshot(doc_id(1)).is_none());
    n.health
        .send_replace(snapshot_of(T0, &[(m, HealthState::Operational)]));
    sleep_ms(2000).await;
    assert!(!n.board.is_ready(), "the catalog has not loaded");
    n.catalog.refresh().await.unwrap();
    sleep_ms(2000).await;
    assert!(n.board.is_ready());
    assert_eq!(n.state_of(doc_id(1)), ComponentState::Operational);
    cancel.cancel();
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn recomputes_on_health_projection_and_catalog_changes() {
    let n = Node::alone();
    let monitors = monitor_service(n.store.clone());
    let m = new_monitor(&monitors, "api").await;
    let n = Node::new(n.store.clone(), monitors);
    put_page(
        n.store.as_ref(),
        1,
        T0,
        &page_spec("status", true, &[], &[(m, "API")], 90),
    )
    .await;
    n.health
        .send_replace(snapshot_of(T0, &[(m, HealthState::Operational)]));
    n.catalog.refresh().await.unwrap();
    n.projection.refresh().await.unwrap();
    let (cancel, task) = n.start();
    sleep_ms(100).await;
    assert!(n.board.is_ready());
    assert_eq!(n.state_of(doc_id(1)), ComponentState::Operational);
    let passes = n.board.stats().passes;

    // Health.
    n.health
        .send_replace(snapshot_of(T0 + 2000, &[(m, HealthState::Down)]));
    sleep_ms(1100).await;
    assert_eq!(n.state_of(doc_id(1)), ComponentState::Outage);
    assert_eq!(n.board.stats().passes, passes + 1);

    // The projection.
    put(&n.store, vec![Rows::auto(1, m, T0).confirmed(T0 + MINUTE)]).await;
    n.projection.refresh().await.unwrap();
    sleep_ms(1100).await;
    let summary = n.board.snapshot(doc_id(1)).unwrap().summary.clone();
    assert_eq!(summary.incidents.active.len(), 1);
    assert_eq!(summary.incidents.active[0].title, "API outage");
    assert_eq!(n.board.stats().passes, passes + 2);

    // The catalog.
    put_page(
        n.store.as_ref(),
        2,
        T0,
        &page_spec("second", true, &[], &[(m, "Core")], 0),
    )
    .await;
    n.catalog.refresh().await.unwrap();
    sleep_ms(1100).await;
    assert!(n.board.snapshot(doc_id(2)).is_some());
    assert_eq!(n.board.stats().passes, passes + 3);

    // The clock, on the 15 s tick: an announcement that starts a minute from now.
    let mut soon = notice("Starting soon", Severity::Warning);
    soon.starts_at_ms = Some(n.clock.now().0 + MINUTE);
    put_announcement(n.store.as_ref(), 3, T0, &soon).await;
    n.catalog.refresh().await.unwrap();
    sleep_ms(1100).await;
    assert!(
        n.board
            .snapshot(doc_id(1))
            .unwrap()
            .summary
            .announcements
            .is_empty()
    );
    n.clock.advance(MINUTE);
    sleep_ms(15_000).await;
    let shown = &n.board.snapshot(doc_id(1)).unwrap().summary.announcements;
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].title, "Starting soon");
    cancel.cancel();
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn coalesces_to_one_pass_a_second() {
    let n = Node::alone();
    let m = monitor_id(1);
    put_page(
        n.store.as_ref(),
        1,
        T0,
        &page_spec("status", true, &[], &[(m, "API")], 90),
    )
    .await;
    n.health
        .send_replace(snapshot_of(T0, &[(m, HealthState::Operational)]));
    n.catalog.refresh().await.unwrap();
    let (cancel, task) = n.start();
    sleep_ms(3000).await;
    let before = n.board.stats().passes;
    // Ten changes in half a second: one pass at once, one a second later for the rest.
    for i in 0..10 {
        let state = if i % 2 == 0 {
            HealthState::Down
        } else {
            HealthState::Degraded
        };
        n.health.send_replace(snapshot_of(T0 + i, &[(m, state)]));
        sleep_ms(50).await;
    }
    assert_eq!(n.board.stats().passes, before + 1);
    sleep_ms(400).await;
    assert_eq!(
        n.board.stats().passes,
        before + 1,
        "not before a second has passed"
    );
    sleep_ms(200).await;
    assert_eq!(n.board.stats().passes, before + 2);
    assert_eq!(
        n.state_of(doc_id(1)),
        ComponentState::Degraded,
        "the latest health"
    );
    sleep_ms(3000).await;
    assert_eq!(n.board.stats().passes, before + 2);
    cancel.cancel();
    task.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn uptime_recomputes_only_when_inputs_or_the_minute_change() {
    let n = Node::alone();
    let m = monitor_id(1);
    put_page(
        n.store.as_ref(),
        1,
        T0,
        &page_spec("status", true, &[], &[(m, "API")], 90),
    )
    .await;
    n.health
        .send_replace(snapshot_of(T0, &[(m, HealthState::Operational)]));
    n.catalog.refresh().await.unwrap();
    n.projection.refresh().await.unwrap();
    let (cancel, task) = n.start();
    sleep_ms(1100).await;
    let start = n.board.stats();
    assert_eq!(start.uptime_passes, 1);

    let bars = |n: &Node| {
        n.board.snapshot(doc_id(1)).unwrap().summary.sections[0].components[0]
            .uptime
            .clone()
            .unwrap()
    };
    let first = bars(&n);

    // Health alone: a pass, the bars kept (the same value, not a copy).
    n.health
        .send_replace(snapshot_of(T0 + 2000, &[(m, HealthState::Down)]));
    sleep_ms(1100).await;
    let s = n.board.stats();
    assert_eq!((s.passes, s.uptime_passes), (start.passes + 1, 1));
    assert!(
        Arc::ptr_eq(&first, &bars(&n)),
        "a kept summary is shared, not cloned"
    );

    // The tick within the same minute: the bars kept.
    n.clock.advance(20_000);
    sleep_ms(15_000).await;
    let s = n.board.stats();
    assert_eq!((s.passes, s.uptime_passes), (start.passes + 2, 1));

    // The next minute: the bars again. They come out equal (the monitor has no data), so the
    // page keeps its snapshot, bars and all.
    n.clock.advance(MINUTE);
    sleep_ms(15_000).await;
    assert_eq!(n.board.stats().uptime_passes, 2);
    assert_eq!(*first, *bars(&n));
    assert!(Arc::ptr_eq(&first, &bars(&n)), "an equal summary is kept");

    // The projection, and the catalog.
    put(&n.store, vec![Rows::auto(1, m, T0).confirmed(T0 + MINUTE)]).await;
    n.projection.refresh().await.unwrap();
    sleep_ms(1100).await;
    assert_eq!(n.board.stats().uptime_passes, 3);
    put_announcement(n.store.as_ref(), 2, T0, &notice("Hello", Severity::Info)).await;
    n.catalog.refresh().await.unwrap();
    sleep_ms(1100).await;
    assert_eq!(n.board.stats().uptime_passes, 4);
    cancel.cancel();
    task.await.unwrap();
}

/// Design D13 and F13: the same rows (in any order), the same health snapshot and the same
/// clock give every node the same bytes and ETags.
#[tokio::test]
async fn two_boards_over_the_same_rows_produce_identical_bytes() {
    let a = Node::alone();
    let monitors = monitor_service(a.store.clone());
    let (m1, m2) = (
        new_monitor(&monitors, "api").await,
        new_monitor(&monitors, "web").await,
    );
    let a = Node::new(a.store.clone(), monitors.clone());
    let b = Node::new(Arc::new(MemoryStore::new()), monitors);
    let rows = || {
        vec![
            Rows::auto(1, m1, T0 - 2 * DAY)
                .confirmed(T0 - 2 * DAY + MINUTE)
                .resolved(T0 - 2 * DAY + HOUR),
            Rows::auto(2, m2, T0 - HOUR).confirmed(T0 - HOUR + MINUTE),
            Rows::manual(3, T0 - 3 * HOUR, Impact::Minor, &[m1, m2]),
            Rows::maintenance(4, T0 - DAY, &[m2], T0 + DAY, T0 + DAY + HOUR),
        ]
    };
    let pages = [
        (
            1,
            page_spec(
                "status",
                true,
                &["status.acme.example"],
                &[(m1, "API"), (m2, "Web")],
                30,
            ),
        ),
        (2, page_spec("draft", false, &[], &[(m2, "Site")], 7)),
    ];
    let notices = [
        (3, notice("Upgrade", Severity::Warning)),
        (4, notice("Welcome", Severity::Info)),
    ];
    put(&a.store, rows()).await;
    for (n, spec) in &pages {
        put_page(a.store.as_ref(), *n, T0 - DAY, spec).await;
    }
    for (n, spec) in &notices {
        put_announcement(a.store.as_ref(), *n, T0 - DAY, spec).await;
    }
    // The other node receives them in another order.
    for (n, spec) in notices.iter().rev() {
        put_announcement(b.store.as_ref(), *n, T0 - DAY, spec).await;
    }
    for (n, spec) in pages.iter().rev() {
        put_page(b.store.as_ref(), *n, T0 - DAY, spec).await;
    }
    let mut reversed = rows();
    reversed.reverse();
    for r in reversed {
        let mut writes = r.writes();
        writes.reverse();
        let (events, identities): (Vec<_>, Vec<_>) = writes
            .into_iter()
            .partition(|w| matches!(w, AlertingWrite::InsertIncidentEvent(_)));
        apply(b.store.as_ref(), identities).await;
        apply(b.store.as_ref(), events).await;
    }
    let health = snapshot_of(
        T0,
        &[(m1, HealthState::Operational), (m2, HealthState::Down)],
    );
    a.health.send_replace(health.clone());
    b.health.send_replace(health);
    a.compute().await;
    b.compute().await;
    for page in [doc_id(1), doc_id(2)] {
        let (x, y) = (
            a.board.snapshot(page).unwrap(),
            b.board.snapshot(page).unwrap(),
        );
        assert_eq!(x.json, y.json);
        assert_eq!((&x.etag, &x.status_etag), (&y.etag, &y.status_etag));
        assert_eq!(x.live, y.live);
    }
    let shown = a.board.snapshot(doc_id(1)).unwrap();
    assert_eq!(shown.summary.incidents.active.len(), 2);
    assert_eq!(shown.summary.incidents.recent.len(), 1);
    assert_eq!(shown.summary.maintenance.upcoming.len(), 1);
    assert_eq!(shown.summary.announcements.len(), 2);
    assert!(shown.summary.sections[0].components[0].uptime.is_some());
    assert!(shown.etag.starts_with("W/\""));
}

#[tokio::test]
async fn drafts_have_snapshots_but_no_public_resolution() {
    let n = Node::alone();
    let m = monitor_id(1);
    put_page(
        n.store.as_ref(),
        1,
        T0,
        &page_spec("status", true, &["status.acme.example"], &[(m, "API")], 90),
    )
    .await;
    put_page(
        n.store.as_ref(),
        2,
        T0,
        &page_spec("draft", false, &["draft.acme.example"], &[(m, "API")], 90),
    )
    .await;
    n.health.send_replace(snapshot_of(T0, &[]));
    n.compute().await;
    let draft = n.board.snapshot(doc_id(2)).expect("a draft has a snapshot");
    assert!(!draft.public);
    assert!(draft.live.summary_etag.starts_with("W/\""));
    let host = |h: &str| Hostname::parse(h).unwrap();
    assert!(n.board.published_by_slug("draft").is_none());
    assert!(
        n.board
            .published_by_domain(&host("draft.acme.example"))
            .is_none()
    );
    assert!(n.board.published_by_slug("nothing").is_none());
    let published = n.board.published_by_slug("status").unwrap();
    assert_eq!(published.page_id, doc_id(1));
    assert!(published.public);
    assert_eq!(
        n.board
            .published_by_domain(&host("status.acme.example"))
            .unwrap()
            .page_id,
        doc_id(1)
    );
}

#[tokio::test]
async fn conflict_losers_resolve_to_the_owner() {
    let n = Node::alone();
    let m = monitor_id(1);
    let c = [(m, "API")];
    // Both published on one slug: the older page owns it; the loser keeps its own domain.
    put_page(
        n.store.as_ref(),
        1,
        T0,
        &page_spec("status", true, &[], &c, 0),
    )
    .await;
    put_page(
        n.store.as_ref(),
        2,
        T0 + 1,
        &page_spec("status", true, &["two.acme.example"], &c, 0),
    )
    .await;
    // A draft owns a slug a younger published page claims too: nobody is served there.
    put_page(
        n.store.as_ref(),
        3,
        T0 - 1,
        &page_spec("shared", false, &[], &c, 0),
    )
    .await;
    put_page(
        n.store.as_ref(),
        4,
        T0 + 5,
        &page_spec("shared", true, &[], &c, 0),
    )
    .await;
    n.health.send_replace(snapshot_of(T0, &[]));
    n.compute().await;
    assert_eq!(
        n.board.published_by_slug("status").unwrap().page_id,
        doc_id(1)
    );
    assert_eq!(
        n.board
            .published_by_domain(&Hostname::parse("two.acme.example").unwrap())
            .unwrap()
            .page_id,
        doc_id(2)
    );
    assert!(n.board.published_by_slug("shared").is_none());
    assert!(
        n.board.snapshot(doc_id(2)).is_some(),
        "the loser still has a snapshot"
    );
    assert!(n.board.snapshot(doc_id(4)).is_some());
}

/// The monitor rows, counting identity reads; a hidden monitor is not found (its identity has
/// not replicated here yet).
struct CountingMonitors {
    inner: Arc<MemoryStore>,
    gets: AtomicUsize,
    hidden: std::sync::Mutex<Vec<MonitorId>>,
}

impl CountingMonitors {
    fn new(inner: Arc<MemoryStore>) -> Arc<CountingMonitors> {
        Arc::new(CountingMonitors {
            inner,
            gets: AtomicUsize::new(0),
            hidden: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn hide(&self, m: MonitorId, hidden: bool) {
        let mut h = self.hidden.lock().unwrap();
        h.retain(|x| *x != m);
        if hidden {
            h.push(m);
        }
    }
}

#[meshuptime_storage::async_trait]
impl meshuptime_storage::MonitorRepository for CountingMonitors {
    async fn create(
        &self,
        identity: &meshuptime_storage::MonitorIdentity,
        first: &meshuptime_domain::monitor::MonitorRevision,
    ) -> Result<meshuptime_storage::InsertOutcome, meshuptime_storage::StorageError> {
        self.inner.create(identity, first).await
    }
    async fn get_identity(
        &self,
        id: MonitorId,
    ) -> Result<
        Option<meshuptime_storage::Loaded<meshuptime_storage::MonitorIdentity>>,
        meshuptime_storage::StorageError,
    > {
        self.gets.fetch_add(1, Ordering::SeqCst);
        if self.hidden.lock().unwrap().contains(&id) {
            return Ok(None);
        }
        self.inner.get_identity(id).await
    }
    async fn list_identities(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<
        meshuptime_storage::KeysetPage<meshuptime_storage::MonitorIdentity, String>,
        meshuptime_storage::StorageError,
    > {
        self.inner.list_identities(after, limit).await
    }
    async fn count_monitors(&self) -> Result<u64, meshuptime_storage::StorageError> {
        self.inner.count_monitors().await
    }
}

/// F13: a monitor's creation is read once, deleted or not (its identity outlives it, so it
/// keeps its bars); an unknown one is read again only after `CREATED_RETRY_MS`, so a pass does
/// not read storage per component.
#[tokio::test]
async fn monitor_creation_is_looked_up_once_and_misses_are_kept() {
    let store = Arc::new(MemoryStore::new());
    let counting = CountingMonitors::new(store.clone());
    let monitors = Arc::new(MonitorService::new(
        counting.clone(),
        store.clone(),
        FixedClock::at(T0 - 30 * DAY),
        Arc::new(UuidV7Ids),
    ));
    let (live, gone) = (
        new_monitor(&monitors, "api").await,
        new_monitor(&monitors, "old").await,
    );
    let ctx = RequestContext {
        principal: PrincipalId::cli(),
        node_id: NodeId::from_uuid(Uuid::from_u128(9)),
        idempotency_key: None,
        method: "DELETE",
        route: "/api/v1/monitors/{id}",
    };
    monitors.delete(ctx, gone, None).await.unwrap();
    let unknown = monitor_id(0xBAD);
    let n = Node::new(store.clone(), monitors);
    put_page(
        n.store.as_ref(),
        1,
        T0,
        &page_spec(
            "status",
            true,
            &[],
            &[(live, "API"), (gone, "Old"), (unknown, "New")],
            7,
        ),
    )
    .await;
    n.health.send_replace(snapshot_of(T0, &[]));
    counting.gets.store(0, Ordering::SeqCst);
    n.compute().await;
    assert_eq!(
        counting.gets.swap(0, Ordering::SeqCst),
        3,
        "each monitor once"
    );
    let bars = |n: &Node| {
        n.board.snapshot(doc_id(1)).unwrap().summary.sections[0]
            .components
            .iter()
            .map(|c| c.uptime.as_ref().unwrap().percent.is_some())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        bars(&n),
        [true, true, false],
        "a deleted monitor keeps its bars; an unknown one has no data"
    );
    for _ in 0..5 {
        n.board.recompute().await;
    }
    assert_eq!(
        counting.gets.load(Ordering::SeqCst),
        0,
        "nothing read again"
    );
    n.clock.advance(CREATED_RETRY_MS);
    n.board.recompute().await;
    assert_eq!(
        counting.gets.swap(0, Ordering::SeqCst),
        1,
        "the unknown one is asked again; the others never"
    );
}

/// Review fix 1: a monitor deleted between two nodes' first lookups keeps the same bars on
/// both: the creation time comes from its identity, which the deletion does not remove.
#[tokio::test]
async fn a_deleted_monitors_bars_are_the_same_on_every_node() {
    let store = Arc::new(MemoryStore::new());
    let monitors = monitor_service(store.clone());
    let m = new_monitor(&monitors, "api").await;
    let a = Node::new(store.clone(), monitors.clone());
    let b = Node::new(Arc::new(MemoryStore::new()), monitors.clone());
    let spec = page_spec("status", true, &[], &[(m, "API")], 7);
    for n in [&a, &b] {
        put_page(n.store.as_ref(), 1, T0, &spec).await;
        put(
            &n.store,
            vec![
                Rows::auto(1, m, T0 - DAY)
                    .confirmed(T0 - DAY + MINUTE)
                    .resolved(T0 - DAY + HOUR),
            ],
        )
        .await;
        n.health.send_replace(snapshot_of(T0, &[]));
    }
    // A looks the monitor up before its deletion, B only after.
    a.compute().await;
    let ctx = RequestContext {
        principal: PrincipalId::cli(),
        node_id: NodeId::from_uuid(Uuid::from_u128(9)),
        idempotency_key: None,
        method: "DELETE",
        route: "/api/v1/monitors/{id}",
    };
    monitors.delete(ctx, m, None).await.unwrap();
    b.compute().await;
    let (x, y) = (
        a.board.snapshot(doc_id(1)).unwrap(),
        b.board.snapshot(doc_id(1)).unwrap(),
    );
    let uptime = y.summary.sections[0].components[0].uptime.clone().unwrap();
    assert!(
        uptime.percent.is_some(),
        "the deleted monitor keeps its bars"
    );
    assert_eq!(x.json, y.json);
    assert_eq!(x.etag, y.etag);
}

/// Review fix 2: a creation time a preview learns refreshes the bars of the next pass, as one a
/// pass learns does, rather than leaving them stale until the minute turns.
#[tokio::test]
async fn a_creation_learned_by_a_preview_refreshes_the_bars() {
    let store = Arc::new(MemoryStore::new());
    let counting = CountingMonitors::new(store.clone());
    let monitors = Arc::new(MonitorService::new(
        counting.clone(),
        store.clone(),
        FixedClock::at(T0 - 30 * DAY),
        Arc::new(UuidV7Ids),
    ));
    let m = new_monitor(&monitors, "api").await;
    counting.hide(m, true);
    let n = Node::new(store.clone(), monitors);
    let spec = page_spec("status", true, &[], &[(m, "API")], 7);
    put_page(n.store.as_ref(), 1, T0, &spec).await;
    n.health.send_replace(snapshot_of(T0, &[]));
    let percent = |n: &Node| {
        n.board.snapshot(doc_id(1)).unwrap().summary.sections[0].components[0]
            .uptime
            .as_ref()
            .unwrap()
            .percent
    };
    // T0 + 1 s: not found; asked again from T0 + 61 s.
    n.compute().await;
    assert_eq!(percent(&n), None);
    // A pass in the next minute, before the retry is due: still no data, and kept.
    n.clock.advance(59_500);
    n.board.recompute().await;
    assert_eq!(percent(&n), None);
    // The identity arrives; a preview is the first to ask for it.
    counting.hide(m, false);
    n.clock.advance(1_000);
    let preview = n.board.preview(&spec, Some(doc_id(1))).await;
    assert!(
        preview.sections[0].components[0]
            .uptime
            .as_ref()
            .unwrap()
            .percent
            .is_some()
    );
    n.board.recompute().await;
    assert!(
        percent(&n).is_some(),
        "the next pass shows what the preview learned"
    );
}

/// The monitor rows; reads of one monitor's identity stall until released.
struct GatedMonitors {
    inner: Arc<MemoryStore>,
    stalled: std::sync::Mutex<Option<MonitorId>>,
    entered: tokio::sync::Notify,
    released: watch::Sender<bool>,
}

impl GatedMonitors {
    fn new(inner: Arc<MemoryStore>) -> Arc<GatedMonitors> {
        Arc::new(GatedMonitors {
            inner,
            stalled: std::sync::Mutex::new(None),
            entered: tokio::sync::Notify::new(),
            released: watch::channel(false).0,
        })
    }

    fn stall(&self, m: MonitorId) {
        *self.stalled.lock().unwrap() = Some(m);
    }

    fn release(&self) {
        self.released.send_replace(true);
    }
}

#[meshuptime_storage::async_trait]
impl meshuptime_storage::MonitorRepository for GatedMonitors {
    async fn create(
        &self,
        identity: &meshuptime_storage::MonitorIdentity,
        first: &meshuptime_domain::monitor::MonitorRevision,
    ) -> Result<meshuptime_storage::InsertOutcome, meshuptime_storage::StorageError> {
        self.inner.create(identity, first).await
    }
    async fn get_identity(
        &self,
        id: MonitorId,
    ) -> Result<
        Option<meshuptime_storage::Loaded<meshuptime_storage::MonitorIdentity>>,
        meshuptime_storage::StorageError,
    > {
        let stalled = *self.stalled.lock().unwrap() == Some(id);
        if stalled {
            self.entered.notify_one();
            let mut released = self.released.subscribe();
            released.wait_for(|r| *r).await.unwrap();
        }
        self.inner.get_identity(id).await
    }
    async fn list_identities(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<
        meshuptime_storage::KeysetPage<meshuptime_storage::MonitorIdentity, String>,
        meshuptime_storage::StorageError,
    > {
        self.inner.list_identities(after, limit).await
    }
    async fn count_monitors(&self) -> Result<u64, meshuptime_storage::StorageError> {
        self.inner.count_monitors().await
    }
}

/// Deferred from MR A (T4 #5): a pass reads monitor identities without holding the board's
/// work lock, so a preview never waits behind a slow storage read, and the board stays ready.
#[tokio::test]
async fn a_preview_never_waits_behind_a_pass_reading_storage() {
    let store = Arc::new(MemoryStore::new());
    let gated = GatedMonitors::new(store.clone());
    let monitors = Arc::new(MonitorService::new(
        gated.clone(),
        store.clone(),
        FixedClock::at(T0 - 30 * DAY),
        Arc::new(UuidV7Ids),
    ));
    let (known, slow) = (
        new_monitor(&monitors, "api").await,
        new_monitor(&monitors, "slow").await,
    );
    let n = Node::new(store.clone(), monitors);
    let first = page_spec("status", true, &[], &[(known, "API")], 7);
    put_page(n.store.as_ref(), 1, T0, &first).await;
    n.health.send_replace(snapshot_of(T0, &[]));
    n.compute().await;
    // A page whose monitor's identity read stalls.
    put_page(
        n.store.as_ref(),
        2,
        T0,
        &page_spec("slow", true, &[], &[(slow, "Slow")], 7),
    )
    .await;
    n.catalog.refresh().await.unwrap();
    gated.stall(slow);
    let board = n.board.clone();
    let pass = tokio::spawn(async move { board.recompute().await });
    gated.entered.notified().await;
    let preview = tokio::time::timeout(
        Duration::from_secs(5),
        n.board.preview(&first, Some(doc_id(1))),
    )
    .await;
    assert!(
        preview.is_ok(),
        "the preview waited for a pass's storage read"
    );
    assert!(n.board.is_ready());
    gated.release();
    pass.await.unwrap();
    assert!(
        n.board.snapshot(doc_id(2)).is_some(),
        "the pass finished with what it read"
    );
}

/// Deferred from MR A: a pass whose summary of a page equals the last one keeps the page's
/// snapshot (its JSON bytes and ETag): a health tick that changes nothing serializes nothing.
#[tokio::test]
async fn an_unchanged_summary_keeps_its_snapshot() {
    let n = Node::alone();
    let m = monitor_id(1);
    let spec = page_spec("status", true, &[], &[(m, "API")], 7);
    put_page(n.store.as_ref(), 1, T0, &spec).await;
    n.health
        .send_replace(snapshot_of(T0, &[(m, HealthState::Operational)]));
    n.compute().await;
    let first = n.board.snapshot(doc_id(1)).unwrap();

    // The same states in a newer health snapshot: the same snapshot, everywhere it is served.
    n.health
        .send_replace(snapshot_of(T0 + 2000, &[(m, HealthState::Operational)]));
    n.board.recompute().await;
    assert_eq!(n.board.stats().passes, 2);
    let again = n.board.snapshot(doc_id(1)).unwrap();
    assert!(Arc::ptr_eq(&first, &again), "kept, not serialized again");
    assert!(Arc::ptr_eq(
        &first,
        &n.board.published_by_slug("status").unwrap()
    ));

    // A change: a new snapshot.
    n.health
        .send_replace(snapshot_of(T0 + 4000, &[(m, HealthState::Down)]));
    n.board.recompute().await;
    let changed = n.board.snapshot(doc_id(1)).unwrap();
    assert!(!Arc::ptr_eq(&first, &changed));
    assert_ne!(first.etag, changed.etag);

    // A new version with the same summary (only a domain added): a snapshot of that version,
    // with the same bytes.
    let edited = page_spec("status", true, &["status.acme.example"], &[(m, "API")], 7);
    apply(
        n.store.as_ref(),
        vec![set_row(1, 2, T0 + 5, edited.canonical_json().unwrap())],
    )
    .await;
    n.catalog.refresh().await.unwrap();
    n.board.recompute().await;
    let new_version = n.board.snapshot(doc_id(1)).unwrap();
    assert_ne!(new_version.version, changed.version);
    assert_eq!(new_version.json, changed.json);
}
