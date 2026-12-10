#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The status page service over the in-memory store, with a fixed clock.

use meshuptime_application::{
    AppError, ChannelService, Clock, ConfigDocs, ConflictItem, HealthSnapshot, IncidentProjection,
    MonitorService, PreviewConflict, RequestContext, SortOrder, StatusBoard, StatusCatalog,
    StatusPageFilter, StatusPageService, StatusPageSort, StatusPageView, UuidV7Ids,
};
use meshuptime_domain::config_doc::{DocChange, DocType, MAX_DOC_BYTES};
use meshuptime_domain::ids::{ConfigDocId, MonitorId, PrincipalId};
use meshuptime_domain::notify::{ChannelSpec, ChannelTarget, MonitorSelector, default_events};
use meshuptime_domain::status::{
    ClaimField, Component, Conflict, MAX_STATUS_PAGES, OverallState, Section, StatusPageInput,
    StatusPageSpec, component_id,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::contract::{doc_event, doc_identity, node_id, spec};
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{
    AlertingState, AlertingWrite, InsertOutcome, KeysetPage, Loaded, MonitorIdentity,
    MonitorRepository, StorageError,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::Duration;
use tokio::sync::watch;

const T0: i64 = 1_800_000_000_000;

struct FixedClock(AtomicI64);
impl Clock for FixedClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.0.load(Ordering::SeqCst))
    }
}

struct Fixture {
    store: Arc<MemoryStore>,
    monitors: Arc<MonitorService>,
    pages: StatusPageService,
    clock: Arc<FixedClock>,
    board: Arc<StatusBoard>,
    health: watch::Sender<Arc<HealthSnapshot>>,
}

impl Fixture {
    /// The catalog reloaded and one board pass, with whatever health was published (an empty
    /// snapshot when none was).
    async fn compute(&self) {
        if self.health.borrow().at_ms == 0 {
            self.health.send_replace(Arc::new(HealthSnapshot {
                at_ms: T0,
                monitors: Default::default(),
            }));
        }
        self.board.catalog().refresh().await.unwrap();
        self.board.recompute().await;
    }

    fn advance(&self, ms: i64) {
        self.clock.0.fetch_add(ms, Ordering::SeqCst);
    }

    async fn monitor(&self, name: &str) -> MonitorId {
        self.monitors
            .create(ctx(None), spec(name))
            .await
            .unwrap()
            .0
            .identity
            .monitor_id
    }

    async fn create(&self, input: StatusPageInput) -> StatusPageView {
        self.pages.create(&ctx(None), input).await.unwrap().view
    }

    async fn list(
        &self,
        filter: &StatusPageFilter,
        sort: StatusPageSort,
        order: Option<SortOrder>,
    ) -> Vec<String> {
        let (views, _) = self
            .pages
            .list(filter, sort, order, None, 200)
            .await
            .unwrap();
        views.iter().map(|v| v.spec.slug.to_string()).collect()
    }
}

/// The board of a node with this store, monitors and clock, and the sender of its health.
fn board(
    store: Arc<MemoryStore>,
    monitors: Arc<MonitorService>,
    clock: Arc<FixedClock>,
) -> (Arc<StatusBoard>, watch::Sender<Arc<HealthSnapshot>>) {
    let (health, rx) = watch::channel(Arc::new(HealthSnapshot::default()));
    let board = Arc::new(StatusBoard::new(
        Arc::new(StatusCatalog::new(store.clone(), clock.clone())),
        rx,
        Arc::new(IncidentProjection::new(store, clock.clone())),
        monitors,
        clock,
    ));
    (board, health)
}

/// A node: its own alerting store and clock; `monitors` may be shared between nodes.
fn node(store: Arc<MemoryStore>, monitors: Arc<MonitorService>) -> Fixture {
    let clock = Arc::new(FixedClock(AtomicI64::new(T0)));
    let (board, health) = board(store.clone(), monitors.clone(), clock.clone());
    Fixture {
        pages: StatusPageService::new(
            store.clone(),
            monitors.clone(),
            board.clone(),
            clock.clone(),
            Arc::new(UuidV7Ids),
        ),
        store,
        monitors,
        clock,
        board,
        health,
    }
}

fn monitor_service(store: Arc<MemoryStore>) -> Arc<MonitorService> {
    Arc::new(MonitorService::new(
        store.clone(),
        store,
        Arc::new(FixedClock(AtomicI64::new(T0))),
        Arc::new(UuidV7Ids),
    ))
}

fn fixture() -> Fixture {
    let store = Arc::new(MemoryStore::new());
    node(store.clone(), monitor_service(store))
}

fn ctx(key: Option<&str>) -> RequestContext {
    RequestContext {
        principal: PrincipalId::new("bootstrap-admin").unwrap(),
        node_id: node_id(900),
        idempotency_key: key.map(str::to_string),
        method: "POST",
        route: "/api/v1/status-pages",
    }
}

fn page(slug: &str, monitors: &[MonitorId]) -> StatusPageInput {
    StatusPageInput {
        slug: slug.into(),
        title: format!("{slug} title"),
        description: String::new(),
        home_url: None,
        public: true,
        uptime_days: 90,
        domains: vec![],
        sections: vec![Section {
            name: "Services".into(),
            components: monitors
                .iter()
                .enumerate()
                .map(|(i, m)| Component {
                    monitor_id: *m,
                    name: format!("Component {i}"),
                })
                .collect(),
        }],
    }
}

fn clash(path: &str, value: &str) -> ConflictItem {
    ConflictItem {
        path: path.into(),
        value: value.into(),
    }
}

fn with_domains(mut input: StatusPageInput, domains: &[&str]) -> StatusPageInput {
    input.domains = domains.iter().map(ToString::to_string).collect();
    input
}

fn paths(e: &AppError) -> Vec<String> {
    match e {
        AppError::Validation(v) => v.0.iter().map(|v| v.path.clone()).collect(),
        other => panic!("not a validation error: {other:?}"),
    }
}

/// Copies every page document and event of `from` into `to`: what replication does after a
/// partition heals.
async fn heal(from: &MemoryStore, to: &MemoryStore) {
    let docs: Vec<_> = from
        .config_docs(DocType::StatusPage)
        .await
        .unwrap()
        .into_iter()
        .map(Result::unwrap)
        .collect();
    let ids: Vec<ConfigDocId> = docs.iter().map(|d| d.doc_id).collect();
    let events = from.config_doc_events(&ids).await.unwrap();
    let mut writes: Vec<AlertingWrite> = docs.into_iter().map(AlertingWrite::InsertDoc).collect();
    writes.extend(
        events
            .into_iter()
            .map(|e| AlertingWrite::InsertDocEvent(e.unwrap())),
    );
    for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
        to.apply_alerting(&batch).await.unwrap();
    }
}

#[tokio::test]
async fn create_get_replace_delete_with_etags() {
    let f = fixture();
    let (m1, m2) = (f.monitor("api").await, f.monitor("web").await);
    let mut input = with_domains(page("status", &[m1, m2]), &["Status.Acme.Example."]);
    input.description = "All systems".into();
    let created = f.pages.create(&ctx(None), input).await.unwrap();
    assert!(created.created);
    let v = created.view;
    assert_eq!(v.spec.slug.as_str(), "status");
    assert_eq!(v.spec.domains[0].as_str(), "status.acme.example");
    assert_eq!(
        (v.created_at, v.updated_at),
        (TimestampMs(T0), TimestampMs(T0))
    );
    assert!(v.conflicts.is_empty() && v.problems.is_empty());
    assert_eq!(v.size.bytes, v.spec.canonical_json().unwrap().len());
    assert_eq!(v.size.max_bytes, MAX_DOC_BYTES);
    assert_eq!(v.urls.path, "/status");
    assert_eq!(v.urls.domains, ["https://status.acme.example/"]);
    let components = &v.sections[0].components;
    assert_eq!(components[0].id, component_id(v.id, m1));
    assert_eq!(components[0].monitor_id, m1);
    assert_eq!(components[0].name, "Component 0");
    assert_eq!(components[0].monitor_name.as_deref(), Some("api"));
    assert!(!components[0].monitor_missing);
    assert_eq!(components[1].monitor_name.as_deref(), Some("web"));
    assert_eq!(f.pages.get(v.id).await.unwrap(), v);

    // A replace with the current etag moves it; created_at stays.
    f.advance(1_000);
    let replaced = f
        .pages
        .replace(&ctx(None), v.id, page("status", &[m2]), Some(v.etag))
        .await
        .unwrap();
    assert_ne!(replaced.etag, v.etag);
    assert_eq!(replaced.created_at, TimestampMs(T0));
    assert_eq!(replaced.updated_at, TimestampMs(T0 + 1_000));
    assert_eq!(replaced.sections[0].components.len(), 1);
    assert_eq!(f.pages.get(v.id).await.unwrap(), replaced);

    // The old etag is stale for replace and delete alike; no If-Match always goes through.
    let stale = f
        .pages
        .replace(&ctx(None), v.id, page("status", &[m1]), Some(v.etag))
        .await;
    assert!(
        matches!(stale, Err(AppError::EtagMismatch { .. })),
        "{stale:?}"
    );
    let stale = f.pages.delete(&ctx(None), v.id, Some(v.etag)).await;
    assert!(
        matches!(stale, Err(AppError::EtagMismatch { .. })),
        "{stale:?}"
    );
    let unconditional = f
        .pages
        .replace(&ctx(None), v.id, page("status", &[m1, m2]), None)
        .await
        .unwrap();
    f.pages
        .delete(&ctx(None), v.id, Some(unconditional.etag))
        .await
        .unwrap();

    // Deleted for good.
    assert!(matches!(f.pages.get(v.id).await, Err(AppError::NotFound)));
    assert!(matches!(
        f.pages
            .replace(&ctx(None), v.id, page("status", &[m1]), None)
            .await,
        Err(AppError::NotFound)
    ));
    assert!(matches!(
        f.pages.delete(&ctx(None), v.id, None).await,
        Err(AppError::NotFound)
    ));
    assert!(
        f.list(&StatusPageFilter::default(), StatusPageSort::Slug, None)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn keyed_create_replays_and_refuses_another_body() {
    let f = fixture();
    let m = f.monitor("api").await;
    let first = f
        .pages
        .create(&ctx(Some("k1")), page("status", &[m]))
        .await
        .unwrap();
    assert!(first.created);
    // The same key and body: the page it created, even though its slug is now taken (by
    // itself).
    let replay = f
        .pages
        .create(&ctx(Some("k1")), page("status", &[m]))
        .await
        .unwrap();
    assert!(!replay.created);
    assert_eq!(replay.view, first.view);
    // A replay after an edit answers the page as it is now.
    let edited = f
        .pages
        .replace(&ctx(None), first.view.id, page("status-2", &[m]), None)
        .await
        .unwrap();
    let replay = f
        .pages
        .create(&ctx(Some("k1")), page("status", &[m]))
        .await
        .unwrap();
    assert!(!replay.created);
    assert_eq!(replay.view, edited);
    // Even once another page holds the slug the replayed body names: a replay is detected
    // before any check.
    f.create(page("status", &[m])).await;
    let replay = f
        .pages
        .create(&ctx(Some("k1")), page("status", &[m]))
        .await
        .unwrap();
    assert!(!replay.created);
    assert_eq!(replay.view.id, first.view.id);
    // The same key with another body.
    let reused = f.pages.create(&ctx(Some("k1")), page("other", &[m])).await;
    assert!(
        matches!(reused, Err(AppError::IdempotencyKeyReused)),
        "{reused:?}"
    );

    // A retry on another node before the first write replicated writes the same rows.
    let other_store = Arc::new(MemoryStore::new());
    let other = node(other_store, f.monitors.clone());
    let there = other
        .pages
        .create(&ctx(Some("k1")), page("status", &[m]))
        .await
        .unwrap();
    assert!(there.created);
    assert_eq!(
        (there.view.id, there.view.etag),
        (first.view.id, first.view.etag)
    );
}

#[tokio::test]
async fn slug_and_domain_taken_are_conflicts() {
    let f = fixture();
    let m = f.monitor("api").await;
    // A draft holds its claims.
    let mut draft = with_domains(page("status", &[m]), &["a.example"]);
    draft.public = false;
    let a = f.create(draft).await;

    let taken = f.pages.create(&ctx(None), page("status", &[m])).await;
    match taken {
        Err(AppError::ConflictDetail {
            code,
            detail,
            conflicts,
        }) => {
            assert_eq!(code, "slug-taken");
            assert!(detail.contains("\"status\""), "{detail}");
            assert_eq!(conflicts, [clash("slug", "status")]);
        }
        other => panic!("{other:?}"),
    }
    let taken = f
        .pages
        .create(
            &ctx(None),
            with_domains(page("other", &[m]), &["b.example", "A.Example."]),
        )
        .await;
    match taken {
        Err(AppError::ConflictDetail {
            code,
            detail,
            conflicts,
        }) => {
            assert_eq!(code, "domain-taken");
            assert!(detail.contains("a.example"), "{detail}");
            assert_eq!(conflicts, [clash("domains.1", "a.example")]);
        }
        other => panic!("{other:?}"),
    }
    // Every clash is listed, the slug first; the code and detail are the first's.
    let taken = f
        .pages
        .create(
            &ctx(None),
            with_domains(page("status", &[m]), &["b.example", "a.example"]),
        )
        .await;
    match taken {
        Err(AppError::ConflictDetail {
            code,
            detail,
            conflicts,
        }) => {
            assert_eq!(code, "slug-taken");
            assert!(detail.contains("\"status\""), "{detail}");
            assert_eq!(
                conflicts,
                [clash("slug", "status"), clash("domains.1", "a.example")]
            );
        }
        other => panic!("{other:?}"),
    }

    // A page keeps its own claims when it is edited, and cannot take another's.
    let b = f
        .create(with_domains(page("other", &[m]), &["b.example"]))
        .await;
    f.pages
        .replace(
            &ctx(None),
            b.id,
            with_domains(page("other", &[m]), &["b.example"]),
            None,
        )
        .await
        .unwrap();
    let steal = f
        .pages
        .replace(&ctx(None), b.id, page("status", &[m]), None)
        .await;
    assert!(
        matches!(
            steal,
            Err(AppError::ConflictDetail {
                code: "slug-taken",
                ..
            })
        ),
        "{steal:?}"
    );
    // Deleting the holder releases its claims at once.
    f.pages.delete(&ctx(None), a.id, None).await.unwrap();
    f.pages
        .replace(
            &ctx(None),
            b.id,
            with_domains(page("status", &[m]), &["a.example"]),
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn an_owner_keeps_its_claims_after_a_partition() {
    let monitor_store = Arc::new(MemoryStore::new());
    let monitors = monitor_service(monitor_store);
    let x = node(Arc::new(MemoryStore::new()), monitors.clone());
    let y = node(Arc::new(MemoryStore::new()), monitors);
    let m = x.monitor("api").await;
    // Each side of a partition accepts the same slug; y's page is created later.
    let owner = x.create(page("status", &[m])).await;
    y.advance(5);
    let loser = y.create(page("status", &[m])).await;
    heal(&y.store, &x.store).await;
    heal(&x.store, &y.store).await;

    for side in [&x, &y] {
        let o = side.pages.get(owner.id).await.unwrap();
        assert!(o.conflicts.is_empty(), "{:?}", o.conflicts);
        let l = side.pages.get(loser.id).await.unwrap();
        assert_eq!(
            l.conflicts,
            vec![Conflict {
                field: ClaimField::Slug,
                value: "status".into(),
                owner: owner.id,
            }]
        );
    }
    // The owner can still edit its page; the loser cannot keep the slug, but can move.
    x.pages
        .replace(&ctx(None), owner.id, page("status", &[m]), None)
        .await
        .unwrap();
    let kept = x
        .pages
        .replace(&ctx(None), loser.id, page("status", &[m]), None)
        .await;
    assert!(
        matches!(
            kept,
            Err(AppError::ConflictDetail {
                code: "slug-taken",
                ..
            })
        ),
        "{kept:?}"
    );
    let moved = x
        .pages
        .replace(&ctx(None), loser.id, page("status-b", &[m]), None)
        .await
        .unwrap();
    assert!(moved.conflicts.is_empty());
}

#[tokio::test]
async fn unknown_monitors_are_refused_with_paths() {
    let f = fixture();
    let known = f.monitor("api").await;
    let gone = f.monitor("old").await;
    f.monitors.delete(ctx(None), gone, None).await.unwrap();
    let unknown = MonitorId::from_uuid(uuid::Uuid::now_v7());
    let mut input = page("status", &[known, unknown]);
    input.sections.push(Section {
        name: "More".into(),
        components: vec![Component {
            monitor_id: gone,
            name: "Old".into(),
        }],
    });
    let e = f.pages.create(&ctx(None), input.clone()).await.unwrap_err();
    assert_eq!(
        paths(&e),
        [
            "sections.0.components.1.monitor_id",
            "sections.1.components.0.monitor_id"
        ]
    );
    let AppError::Validation(v) = &e else {
        unreachable!()
    };
    assert!(v.0.iter().all(|v| v.message == "unknown monitor"));
    // With other violations: every one at once.
    input.title = String::new();
    input.slug = "api".into();
    let e = f.pages.create(&ctx(None), input).await.unwrap_err();
    assert_eq!(
        paths(&e),
        [
            "slug",
            "title",
            "sections.0.components.1.monitor_id",
            "sections.1.components.0.monitor_id"
        ]
    );
    // A replace is checked the same way.
    let ok = f.create(page("status", &[known])).await;
    let e = f
        .pages
        .replace(&ctx(None), ok.id, page("status", &[unknown]), None)
        .await
        .unwrap_err();
    assert_eq!(paths(&e), ["sections.0.components.0.monitor_id"]);
}

#[tokio::test]
async fn a_deleted_monitor_is_a_problem_not_an_error() {
    let f = fixture();
    let (m1, m2) = (f.monitor("api").await, f.monitor("web").await);
    let v = f.create(page("status", &[m1, m2])).await;
    f.monitors.delete(ctx(None), m2, None).await.unwrap();
    let v = f.pages.get(v.id).await.unwrap();
    assert_eq!(v.problems.len(), 1);
    assert_eq!(v.problems[0].code.as_str(), "monitor-missing");
    assert_eq!(v.problems[0].path, "sections.0.components.1.monitor_id");
    assert!(!v.problems[0].message.is_empty());
    let c = &v.sections[0].components;
    assert!(!c[0].monitor_missing);
    assert!(c[1].monitor_missing);
    assert_eq!(c[1].monitor_name, None);
    assert_eq!(
        c[1].id,
        component_id(v.id, m2),
        "the component keeps its id"
    );
    // Still listed, and found by the problems filter.
    let problems = StatusPageFilter {
        problems: Some(true),
        ..StatusPageFilter::default()
    };
    assert_eq!(
        f.list(&problems, StatusPageSort::Slug, None).await,
        ["status"]
    );
    assert_eq!(f.pages.summary().await.unwrap().with_problems, 1);
}

#[tokio::test]
async fn list_filters_sorts_and_pages_by_keyset() {
    let f = fixture();
    let m = f.monitor("api").await;
    let other = f.monitor("web").await;
    let mk = |slug: &str, title: &str, public: bool| {
        let mut p = page(slug, &[m]);
        p.title = title.into();
        p.public = public;
        p
    };
    for (slug, title, public) in [
        ("alpha", "Zeta", true),
        ("bravo", "alpha", false),
        ("charlie", "Bravo", true),
        ("delta", "ALPHA two", true),
    ] {
        f.create(mk(slug, title, public)).await;
        f.advance(10);
    }
    let mut echo = mk("echo", "echo", true);
    echo.sections[0].components.push(Component {
        monitor_id: other,
        name: "Web".into(),
    });
    f.create(echo).await;
    let all = StatusPageFilter::default();
    let slugs = |v: &[&str]| v.iter().map(ToString::to_string).collect::<Vec<_>>();

    assert_eq!(
        f.list(&all, StatusPageSort::Slug, None).await,
        slugs(&["alpha", "bravo", "charlie", "delta", "echo"])
    );
    assert_eq!(
        f.list(&all, StatusPageSort::Slug, Some(SortOrder::Desc))
            .await,
        slugs(&["echo", "delta", "charlie", "bravo", "alpha"])
    );
    // Titles sort case-insensitively.
    assert_eq!(
        f.list(&all, StatusPageSort::Title, None).await,
        slugs(&["bravo", "delta", "charlie", "echo", "alpha"])
    );
    // Updated defaults to newest first.
    assert_eq!(
        f.list(&all, StatusPageSort::Updated, None).await,
        slugs(&["echo", "delta", "charlie", "bravo", "alpha"])
    );
    assert_eq!(
        f.list(&all, StatusPageSort::Updated, Some(SortOrder::Asc))
            .await,
        slugs(&["alpha", "bravo", "charlie", "delta", "echo"])
    );

    // Filters.
    let filter = |public, conflicted, problems, q: Option<&str>| StatusPageFilter {
        public,
        conflicted,
        problems,
        q: q.map(str::to_string),
        overall: None,
    };
    assert_eq!(
        f.list(
            &filter(Some(false), None, None, None),
            StatusPageSort::Slug,
            None
        )
        .await,
        slugs(&["bravo"])
    );
    assert_eq!(
        f.list(
            &filter(Some(true), None, None, None),
            StatusPageSort::Slug,
            None
        )
        .await,
        slugs(&["alpha", "charlie", "delta", "echo"])
    );
    // `q` is a case-insensitive substring of the slug or the title.
    assert_eq!(
        f.list(
            &filter(None, None, None, Some("ALP")),
            StatusPageSort::Slug,
            None
        )
        .await,
        slugs(&["alpha", "bravo", "delta"])
    );
    f.monitors.delete(ctx(None), other, None).await.unwrap();
    assert_eq!(
        f.list(
            &filter(None, None, Some(true), None),
            StatusPageSort::Slug,
            None
        )
        .await,
        slugs(&["echo"])
    );
    assert_eq!(
        f.list(
            &filter(None, None, Some(false), None),
            StatusPageSort::Slug,
            None
        )
        .await,
        slugs(&["alpha", "bravo", "charlie", "delta"])
    );
    // A conflict: a page another node created later with the slug `alpha`.
    let y = node(Arc::new(MemoryStore::new()), f.monitors.clone());
    y.advance(1_000);
    let loser = y.create(mk("alpha", "Late alpha", true)).await;
    heal(&y.store, &f.store).await;
    assert_eq!(
        f.list(
            &filter(None, Some(true), None, None),
            StatusPageSort::Title,
            None
        )
        .await,
        slugs(&["alpha"])
    );
    let (conflicted, _) = f
        .pages
        .list(
            &filter(None, Some(true), None, None),
            StatusPageSort::Slug,
            None,
            None,
            10,
        )
        .await
        .unwrap();
    assert_eq!(conflicted[0].id, loser.id);
    assert_eq!(
        f.list(
            &filter(None, Some(false), None, None),
            StatusPageSort::Slug,
            None
        )
        .await
        .len(),
        5
    );

    // Pages by keyset: a page added between two reads is found where its key puts it.
    let (first, next) = f
        .pages
        .list(&all, StatusPageSort::Slug, None, None, 3)
        .await
        .unwrap();
    let first: Vec<_> = first.iter().map(|v| v.spec.slug.to_string()).collect();
    assert_eq!(first, slugs(&["alpha", "alpha", "bravo"]));
    f.create(mk("bz", "bz", true)).await;
    let (second, next) = f
        .pages
        .list(&all, StatusPageSort::Slug, None, next, 3)
        .await
        .unwrap();
    let second: Vec<_> = second.iter().map(|v| v.spec.slug.to_string()).collect();
    assert_eq!(second, slugs(&["bz", "charlie", "delta"]));
    let (third, next) = f
        .pages
        .list(&all, StatusPageSort::Slug, None, next, 3)
        .await
        .unwrap();
    assert_eq!(third.len(), 1);
    assert_eq!(next, None);
    // Every sort pages to the end without repeats.
    for sort in [
        StatusPageSort::Slug,
        StatusPageSort::Title,
        StatusPageSort::Updated,
    ] {
        for order in [SortOrder::Asc, SortOrder::Desc] {
            let mut seen = Vec::new();
            let mut cursor = None;
            loop {
                let (page, next) = f
                    .pages
                    .list(&all, sort, Some(order), cursor, 2)
                    .await
                    .unwrap();
                seen.extend(page.into_iter().map(|v| v.id));
                match next {
                    Some(n) => cursor = Some(n),
                    None => break,
                }
            }
            let (whole, _) = f
                .pages
                .list(&all, sort, Some(order), None, 200)
                .await
                .unwrap();
            assert_eq!(
                seen,
                whole.iter().map(|v| v.id).collect::<Vec<_>>(),
                "{sort:?} {order:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_cursor_from_another_sort_is_refused() {
    let f = fixture();
    let m = f.monitor("api").await;
    for slug in ["aa", "bb", "cc"] {
        f.create(page(slug, &[m])).await;
    }
    let all = StatusPageFilter::default();
    let (_, next) = f
        .pages
        .list(&all, StatusPageSort::Slug, None, None, 1)
        .await
        .unwrap();
    let cursor = next.unwrap();
    for (sort, order) in [
        (StatusPageSort::Title, None),
        (StatusPageSort::Updated, None),
        (StatusPageSort::Slug, Some(SortOrder::Desc)),
    ] {
        let refused = f
            .pages
            .list(&all, sort, order, Some(cursor.clone()), 1)
            .await;
        match refused {
            Err(AppError::InvalidRequest(m)) => assert_eq!(
                m,
                "the cursor belongs to another sort or order; restart the listing"
            ),
            other => panic!("{sort:?} {order:?}: {other:?}"),
        }
    }
    // Its own sort and order (the default spelled out) accept it.
    f.pages
        .list(
            &all,
            StatusPageSort::Slug,
            Some(SortOrder::Asc),
            Some(cursor),
            1,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn summary_counts() {
    let f = fixture();
    let (m1, m2) = (f.monitor("api").await, f.monitor("web").await);
    let empty = f.pages.summary().await.unwrap();
    assert_eq!(
        (
            empty.total,
            empty.published,
            empty.drafts,
            empty.conflicted,
            empty.with_problems
        ),
        (0, 0, 0, 0, 0)
    );
    assert_eq!(empty.max, MAX_STATUS_PAGES);
    f.create(page("one", &[m1])).await;
    let mut draft = page("two", &[m2]);
    draft.public = false;
    f.create(draft).await;
    f.create(page("three", &[m1, m2])).await;
    f.monitors.delete(ctx(None), m2, None).await.unwrap();
    let y = node(Arc::new(MemoryStore::new()), f.monitors.clone());
    y.advance(1_000);
    y.create(page("one", &[m1])).await;
    heal(&y.store, &f.store).await;
    let s = f.pages.summary().await.unwrap();
    assert_eq!(
        (
            s.total,
            s.published,
            s.drafts,
            s.conflicted,
            s.with_problems,
            s.max
        ),
        (4, 3, 1, 1, 2, MAX_STATUS_PAGES)
    );
}

#[tokio::test]
async fn the_page_cap_is_enforced() {
    let f = fixture();
    let m = f.monitor("api").await;
    // 199 pages written straight to the store, and one keyed create: 200 live.
    let mut writes = Vec::new();
    for n in 1..MAX_STATUS_PAGES as u128 {
        let spec = page(&format!("p{n}"), &[m]).into_spec().unwrap();
        writes.push(AlertingWrite::InsertDoc(doc_identity(
            n,
            DocType::StatusPage,
        )));
        writes.push(AlertingWrite::InsertDocEvent(doc_event(
            10_000 + n,
            n,
            100,
            DocChange::Set(spec.canonical_json().unwrap()),
        )));
    }
    for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
        f.store.apply_alerting(&batch).await.unwrap();
    }
    let keyed = f
        .pages
        .create(&ctx(Some("last")), page("last", &[m]))
        .await
        .unwrap();
    assert_eq!(f.pages.summary().await.unwrap().total, MAX_STATUS_PAGES);

    let refused = f.pages.create(&ctx(None), page("one-more", &[m])).await;
    assert!(
        matches!(
            refused,
            Err(AppError::LimitReached {
                limit: MAX_STATUS_PAGES,
                ..
            })
        ),
        "{refused:?}"
    );
    // A preview is not a write: the cap does not apply (F11).
    let preview = f
        .pages
        .preview_draft(page("one-more", &[m]), None)
        .await
        .unwrap();
    assert_eq!(preview.summary.page.slug, "one-more");
    // A keyed replay is not a new page, and edits are not creations.
    let replay = f
        .pages
        .create(&ctx(Some("last")), page("last", &[m]))
        .await
        .unwrap();
    assert!(!replay.created);
    f.pages
        .replace(&ctx(None), keyed.view.id, page("last", &[m]), None)
        .await
        .unwrap();
    // Two sides of a partition can take the install past the cap: pages stay editable.
    let mut writes = Vec::new();
    for n in [500u128, 501] {
        let spec = page(&format!("p{n}"), &[m]).into_spec().unwrap();
        writes.push(AlertingWrite::InsertDoc(doc_identity(
            n,
            DocType::StatusPage,
        )));
        writes.push(AlertingWrite::InsertDocEvent(doc_event(
            10_000 + n,
            n,
            100,
            DocChange::Set(spec.canonical_json().unwrap()),
        )));
    }
    for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
        f.store.apply_alerting(&batch).await.unwrap();
    }
    assert_eq!(f.pages.summary().await.unwrap().total, MAX_STATUS_PAGES + 2);
    f.pages
        .replace(&ctx(None), keyed.view.id, page("last-2", &[m]), None)
        .await
        .unwrap();
    assert!(matches!(
        f.pages.create(&ctx(None), page("one-more", &[m])).await,
        Err(AppError::LimitReached { .. })
    ));
    // Deleting below the cap makes room.
    for id in [
        keyed.view.id,
        doc_identity(500, DocType::StatusPage).doc_id,
        doc_identity(501, DocType::StatusPage).doc_id,
    ] {
        f.pages.delete(&ctx(None), id, None).await.unwrap();
    }
    f.create(page("one-more", &[m])).await;
}

#[tokio::test]
async fn a_document_of_another_type_is_not_found() {
    let f = fixture();
    let m = f.monitor("api").await;
    let channels = ChannelService::new(f.store.clone(), f.clock.clone(), Arc::new(UuidV7Ids));
    let channel = channels
        .create(
            &ctx(None),
            ChannelSpec {
                name: "ops".into(),
                enabled: true,
                target: ChannelTarget::Webhook {
                    url: "https://example.com/hook".into(),
                    secret_ref: None,
                },
                monitors: MonitorSelector::All,
                events: default_events(),
            },
        )
        .await
        .unwrap()
        .view;
    let id = channel.id;
    assert!(matches!(f.pages.get(id).await, Err(AppError::NotFound)));
    for etag in [None, Some(channel.etag)] {
        let put = f
            .pages
            .replace(&ctx(None), id, page("status", &[m]), etag)
            .await;
        assert!(matches!(put, Err(AppError::NotFound)), "{put:?}");
        let del = f.pages.delete(&ctx(None), id, etag).await;
        assert!(matches!(del, Err(AppError::NotFound)), "{del:?}");
    }
    assert!(
        f.list(&StatusPageFilter::default(), StatusPageSort::Slug, None)
            .await
            .is_empty()
    );
    // The channel is untouched.
    let after = channels.get(id).await.unwrap();
    assert_eq!(after.etag, channel.etag);
    assert_eq!(after.spec, channel.spec);
    // The generic core reads every document through its own type.
    let docs: ConfigDocs<StatusPageSpec> =
        ConfigDocs::new(f.store.clone(), f.clock.clone(), Arc::new(UuidV7Ids));
    assert!(matches!(docs.events(id).await, Err(AppError::NotFound)));
    assert!(matches!(docs.get(id).await, Err(AppError::NotFound)));
    let page = f.create(page("status", &[m])).await;
    let events = docs.events(page.id).await.unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_id, page.etag);
}

/// A monitor repository that counts its reads.
struct CountingMonitors {
    inner: Arc<MemoryStore>,
    gets: AtomicUsize,
    lists: AtomicUsize,
    batches: AtomicUsize,
    ids: AtomicUsize,
}

#[meshuptime_storage::async_trait]
impl MonitorRepository for CountingMonitors {
    async fn create(
        &self,
        identity: &MonitorIdentity,
        first: &meshuptime_domain::monitor::MonitorRevision,
    ) -> Result<InsertOutcome, StorageError> {
        self.inner.create(identity, first).await
    }
    async fn get_identity(
        &self,
        id: MonitorId,
    ) -> Result<Option<Loaded<MonitorIdentity>>, StorageError> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.inner.get_identity(id).await
    }
    async fn list_identities(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<MonitorIdentity, String>, StorageError> {
        self.lists.fetch_add(1, Ordering::SeqCst);
        self.inner.list_identities(after, limit).await
    }
    async fn count_monitors(&self) -> Result<u64, StorageError> {
        self.inner.count_monitors().await
    }
    async fn identities_for(
        &self,
        ids: &[MonitorId],
    ) -> Result<Vec<Loaded<MonitorIdentity>>, StorageError> {
        self.batches.fetch_add(1, Ordering::SeqCst);
        self.ids.fetch_add(ids.len(), Ordering::SeqCst);
        self.inner.identities_for(ids).await
    }
}

#[tokio::test]
async fn monitors_are_read_in_bulk_once_per_request() {
    let store = Arc::new(MemoryStore::new());
    let counting = Arc::new(CountingMonitors {
        inner: store.clone(),
        gets: AtomicUsize::new(0),
        lists: AtomicUsize::new(0),
        batches: AtomicUsize::new(0),
        ids: AtomicUsize::new(0),
    });
    let monitors = Arc::new(MonitorService::new(
        counting.clone(),
        store.clone(),
        Arc::new(FixedClock(AtomicI64::new(T0))),
        Arc::new(UuidV7Ids),
    ));
    let f = node(store, monitors);
    let mut ids = Vec::new();
    for n in 0..30 {
        ids.push(f.monitor(&format!("m{n}")).await);
    }
    for (n, chunk) in ids.chunks(10).enumerate() {
        f.create(page(&format!("page-{n}"), chunk)).await;
    }
    let reads = |c: &CountingMonitors| {
        (
            c.gets.swap(0, Ordering::SeqCst),
            c.lists.swap(0, Ordering::SeqCst),
            c.batches.swap(0, Ordering::SeqCst),
            c.ids.swap(0, Ordering::SeqCst),
        )
    };
    reads(&counting);
    f.pages
        .list(
            &StatusPageFilter::default(),
            StatusPageSort::Slug,
            None,
            None,
            50,
        )
        .await
        .unwrap();
    assert_eq!(
        reads(&counting),
        (0, 0, 1, 30),
        "only the referenced identities, in a single batch"
    );
    f.pages.summary().await.unwrap();
    assert_eq!(reads(&counting), (0, 0, 1, 30));
    f.create(page("page-x", &ids[..2])).await;
    assert_eq!(
        reads(&counting),
        (0, 0, 1, 2),
        "a write skips unrelated monitors"
    );
}

#[tokio::test]
async fn an_unknown_monitor_joins_the_first_422_on_replace() {
    let f = fixture();
    let m = f.monitor("api").await;
    let made = f.create(page("status", &[m])).await;
    let ghost = MonitorId::from_uuid(uuid::Uuid::from_u128(999));
    let unknown = "sections.0.components.0.monitor_id";
    let first = |r: Result<StatusPageView, AppError>| paths(&r.unwrap_err());

    // The target is not looked at before the request's own violations: not a 404 for a page
    // that is gone, not a 412 for a stale etag, and no second 422 after either.
    for (id, if_match) in [
        (made.id, None),
        (made.id, Some(made.etag)),
        (ConfigDocId::from_uuid(uuid::Uuid::from_u128(5)), None),
        (
            made.id,
            Some(meshuptime_domain::ids::ConfigDocEventId::from_uuid(
                uuid::Uuid::from_u128(6),
            )),
        ),
    ] {
        let r = f
            .pages
            .replace(&ctx(None), id, page("status", &[ghost]), if_match)
            .await;
        assert_eq!(first(r), [unknown]);
    }
    // With the spec's own violations in the same answer.
    let mut bad = page("status", &[ghost]);
    bad.slug = "Not A Slug".into();
    let r = f.pages.replace(&ctx(None), made.id, bad, None).await;
    assert_eq!(first(r), ["slug", unknown]);
    // Nothing was written.
    assert_eq!(f.pages.get(made.id).await.unwrap(), made);
    // A valid body still meets the target's 404 and 412.
    let r = f
        .pages
        .replace(
            &ctx(None),
            ConfigDocId::from_uuid(uuid::Uuid::from_u128(5)),
            page("status", &[m]),
            None,
        )
        .await;
    assert!(matches!(r, Err(AppError::NotFound)));
}

/// `n` live pages written straight into the store.
async fn fill_pages(store: &MemoryStore, n: usize) {
    let m = MonitorId::from_uuid(uuid::Uuid::from_u128(1));
    let mut writes = Vec::new();
    for i in 0..n {
        let json = page(&format!("fill{i}"), &[m])
            .into_spec()
            .unwrap()
            .canonical_json()
            .unwrap();
        let doc = 10_000 + i as u128;
        writes.push(AlertingWrite::InsertDoc(doc_identity(
            doc,
            DocType::StatusPage,
        )));
        writes.push(AlertingWrite::InsertDocEvent(doc_event(
            20_000 + doc,
            doc,
            5,
            DocChange::Set(json),
        )));
    }
    for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
        store.apply_alerting(&batch).await.unwrap();
    }
}

fn twin(f: &Fixture) -> StatusPageService {
    StatusPageService::new(
        f.store.clone(),
        f.monitors.clone(),
        f.board.clone(),
        f.clock.clone(),
        Arc::new(UuidV7Ids),
    )
}

/// Review #1 (and #5): concurrent creates on one node are checked one at a time, even from two
/// services built over one store.
#[tokio::test]
async fn concurrent_creates_have_one_winner() {
    let f = fixture();
    let m = f.monitor("api").await;
    let other = twin(&f);
    let c = ctx(None);
    let (a, b) = tokio::join!(
        f.pages.create(&c, page("dup", &[m])),
        other.create(&c, page("dup", &[m])),
    );
    let outcomes = [a.is_ok(), b.is_ok()];
    assert_eq!(outcomes.iter().filter(|o| **o).count(), 1, "{outcomes:?}");
    let loser = a.err().or(b.err()).unwrap();
    assert!(
        matches!(
            loser,
            AppError::ConflictDetail {
                code: "slug-taken",
                ..
            }
        ),
        "{loser:?}"
    );
    assert_eq!(f.pages.summary().await.unwrap().total, 1);

    // Two creates with different slugs at cap - 1: one page fits.
    let f = fixture();
    let m = f.monitor("api").await;
    fill_pages(&f.store, MAX_STATUS_PAGES - 1).await;
    let other = twin(&f);
    let c = ctx(None);
    let (a, b) = tokio::join!(
        f.pages.create(&c, page("one", &[m])),
        other.create(&c, page("two", &[m])),
    );
    let outcomes = [a.is_ok(), b.is_ok()];
    assert_eq!(outcomes.iter().filter(|o| **o).count(), 1, "{outcomes:?}");
    let loser = a.err().or(b.err()).unwrap();
    assert!(matches!(loser, AppError::LimitReached { .. }), "{loser:?}");
    assert_eq!(f.pages.summary().await.unwrap().total, MAX_STATUS_PAGES);
}

/// F11: a preview validates the page and its monitors like a write (422), reports what would
/// clash instead of refusing it, ignores the cap and writes nothing; `id` names the page being
/// edited, which keeps its component ids and does not clash with itself.
#[tokio::test]
async fn previews_validate_like_writes_and_report_clashes_without_writing() {
    let f = fixture();
    let m = f.monitor("api").await;
    let held = f
        .create(with_domains(page("status", &[m]), &["status.acme.example"]))
        .await;
    let counts = || async {
        f.store
            .config_doc_counts(DocType::StatusPage)
            .await
            .unwrap()
    };
    let before = counts().await;

    let p = f
        .pages
        .preview_draft(page("fresh", &[m]), None)
        .await
        .unwrap();
    assert_eq!(p.summary.page.slug, "fresh");
    assert!(p.conflicts.is_empty() && p.problems.is_empty());
    let spec = page("fresh", &[m]).into_spec().unwrap();
    assert_eq!(p.size.bytes, spec.canonical_json().unwrap().len());
    assert_eq!(p.size.max_bytes, MAX_DOC_BYTES);
    let nil = ConfigDocId::from_uuid(uuid::Uuid::nil());
    assert_eq!(p.summary.sections[0].components[0].id, component_id(nil, m));

    // What a write would refuse with 409 is reported.
    let p = f
        .pages
        .preview_draft(
            with_domains(
                page("status", &[m]),
                &["status.acme.example", "new.acme.example"],
            ),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        p.conflicts,
        [
            PreviewConflict {
                path: "slug".into(),
                conflict: Conflict {
                    field: ClaimField::Slug,
                    value: "status".into(),
                    owner: held.id,
                },
            },
            PreviewConflict {
                path: "domains.0".into(),
                conflict: Conflict {
                    field: ClaimField::Domain,
                    value: "status.acme.example".into(),
                    owner: held.id,
                },
            },
        ]
    );
    // The page itself, being edited: no clash with itself, and its own component ids.
    let p = f
        .pages
        .preview_draft(
            with_domains(page("status", &[m]), &["status.acme.example"]),
            Some(held.id),
        )
        .await
        .unwrap();
    assert!(p.conflicts.is_empty(), "{:?}", p.conflicts);
    assert_eq!(
        p.summary.sections[0].components[0].id,
        component_id(held.id, m)
    );

    // 422 like a write: the spec's violations, and unknown monitors.
    let mut bad = page("bad", &[m, MonitorId::from_uuid(uuid::Uuid::from_u128(77))]);
    bad.title = String::new();
    let e = f.pages.preview_draft(bad, None).await.unwrap_err();
    assert_eq!(paths(&e), ["title", "sections.0.components.1.monitor_id"]);
    let e = f
        .pages
        .preview_draft(
            page("ok", &[MonitorId::from_uuid(uuid::Uuid::from_u128(77))]),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(paths(&e), ["sections.0.components.0.monitor_id"]);
    // An unknown page to edit.
    assert!(matches!(
        f.pages
            .preview_draft(
                page("ok", &[m]),
                Some(ConfigDocId::from_uuid(uuid::Uuid::from_u128(5)))
            )
            .await,
        Err(AppError::NotFound)
    ));
    assert_eq!(counts().await, before, "nothing written");
}

/// F29: a saved page's preview is the board's snapshot of it; it is computed only when there is
/// none for the page's current version.
#[tokio::test]
async fn a_saved_pages_preview_is_its_snapshot() {
    let f = fixture();
    let m = f.monitor("api").await;
    let mut draft = page("status", &[m]);
    draft.public = false;
    let v = f.create(draft).await;
    // Not computed yet: computed on demand.
    let early = f.pages.preview(v.id).await.unwrap();
    assert_eq!(early.page.slug, "status");
    f.compute().await;
    let snap = f.board.snapshot(v.id).unwrap();
    assert!(Arc::ptr_eq(
        &f.pages.preview(v.id).await.unwrap(),
        &snap.summary
    ));
    // An edit the board has not computed yet: the preview shows the edit.
    let mut edited = page("status", &[m]);
    edited.title = "Edited".into();
    edited.public = false;
    f.pages
        .replace(&ctx(None), v.id, edited, None)
        .await
        .unwrap();
    assert_eq!(f.pages.preview(v.id).await.unwrap().page.title, "Edited");
    f.compute().await;
    let snap = f.board.snapshot(v.id).unwrap();
    assert!(Arc::ptr_eq(
        &f.pages.preview(v.id).await.unwrap(),
        &snap.summary
    ));
    // Unknown, deleted, and another type's documents: 404.
    f.pages.delete(&ctx(None), v.id, None).await.unwrap();
    assert!(matches!(
        f.pages.preview(v.id).await,
        Err(AppError::NotFound)
    ));
}

/// The live block, the `overall` filter (F24) and the counts by overall state all come from the
/// board's snapshots; a page without one has no live block and no overall state.
#[tokio::test]
async fn live_states_filter_and_count_by_overall() {
    use meshuptime_domain::monitor::{HealthState, MonitorHealth, MonitorType};
    let f = fixture();
    let (down, up) = (f.monitor("api").await, f.monitor("web").await);
    let a = f.create(page("broken", &[down])).await;
    let b = f.create(page("fine", &[up])).await;
    let c = f.create(page("nothing", &[up, down])).await;
    assert!(
        f.pages.get(a.id).await.unwrap().live.is_none(),
        "not computed yet"
    );
    let watched = |state| meshuptime_application::WatchedHealth {
        name: "x".into(),
        monitor_type: MonitorType::Tcp,
        revision_id: meshuptime_domain::ids::RevisionId::from_uuid(uuid::Uuid::from_u128(1)),
        health: MonitorHealth {
            state,
            reason: None,
            counted: 1,
            failing: 0,
            probes: Vec::new(),
            last_run: None,
        },
        operational_since_ms: None,
        down_since_ms: None,
    };
    f.health.send_replace(Arc::new(HealthSnapshot {
        at_ms: T0,
        monitors: [
            (down, watched(HealthState::Down)),
            (up, watched(HealthState::Operational)),
        ]
        .into_iter()
        .collect(),
    }));
    f.compute().await;
    let live = f.pages.get(a.id).await.unwrap().live.unwrap();
    assert_eq!(live.overall, OverallState::MajorOutage);
    assert_eq!(live.components.outage, 1);
    assert_eq!(live.summary_etag, f.board.snapshot(a.id).unwrap().etag);
    let overall = |o| StatusPageFilter {
        overall: Some(o),
        ..Default::default()
    };
    assert_eq!(
        f.list(
            &overall(OverallState::MajorOutage),
            StatusPageSort::Slug,
            None
        )
        .await,
        ["broken"]
    );
    assert_eq!(
        f.list(
            &overall(OverallState::PartialOutage),
            StatusPageSort::Slug,
            None
        )
        .await,
        ["nothing"]
    );
    // A page created since the last pass has no state yet: no overall matches it.
    let d = f.create(page("late", &[up])).await;
    assert!(
        f.list(&overall(OverallState::Unknown), StatusPageSort::Slug, None)
            .await
            .is_empty()
    );
    let counts = f.pages.summary().await.unwrap().by_overall;
    assert_eq!(
        (
            counts.operational,
            counts.partial_outage,
            counts.major_outage,
            counts.degraded,
            counts.maintenance,
            counts.unknown
        ),
        (1, 1, 1, 0, 0, 0),
        "the late page is not counted"
    );
    let listed: Vec<_> = f
        .pages
        .list(
            &StatusPageFilter::default(),
            StatusPageSort::Slug,
            None,
            None,
            50,
        )
        .await
        .unwrap()
        .0
        .into_iter()
        .map(|v| (v.spec.slug.to_string(), v.live.map(|l| l.overall)))
        .collect();
    assert_eq!(
        listed,
        [
            ("broken".to_string(), Some(OverallState::MajorOutage)),
            ("fine".to_string(), Some(OverallState::Operational)),
            ("late".to_string(), None),
            ("nothing".to_string(), Some(OverallState::PartialOutage)),
        ]
    );
    let _ = (b, c, d);
}

/// Writes poke the catalog: a running catalog takes a new page at once, not at its next tick.
#[tokio::test(start_paused = true)]
async fn writes_reach_the_catalog_at_once() {
    let f = fixture();
    let m = f.monitor("api").await;
    let catalog = f.board.catalog().clone();
    let cancel = tokio_util::sync::CancellationToken::new();
    let task = tokio::spawn(catalog.clone().run(Duration::from_secs(5), cancel.clone()));
    let mut changes = catalog.generation();
    tokio::time::timeout(Duration::from_secs(1), changes.changed())
        .await
        .unwrap()
        .unwrap();
    let v = f.create(page("status", &[m])).await;
    tokio::time::timeout(Duration::from_secs(1), changes.changed())
        .await
        .expect("the create poked the catalog")
        .unwrap();
    assert!(catalog.pages().get(v.id).is_some());
    f.pages.delete(&ctx(None), v.id, None).await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), changes.changed())
        .await
        .expect("the delete poked the catalog")
        .unwrap();
    assert!(catalog.pages().live.is_empty());
    cancel.cancel();
    task.await.unwrap();
}

/// Review fix 3: `live` describes the version the response shows, never an earlier one; until
/// the board computes the new version it is `None`, and the page has no overall state.
#[tokio::test]
async fn live_describes_only_the_current_version() {
    let f = fixture();
    let m = f.monitor("api").await;
    let v = f.create(page("status", &[m])).await;
    f.compute().await;
    let before = f.pages.get(v.id).await.unwrap().live.unwrap();
    let mut edited = page("status", &[m]);
    edited.title = "Edited".into();
    let after = f
        .pages
        .replace(&ctx(None), v.id, edited, None)
        .await
        .unwrap();
    assert_eq!(
        after.live, None,
        "the PUT answer does not describe the previous version"
    );
    assert_eq!(f.pages.get(v.id).await.unwrap().live, None);
    let listed = f
        .pages
        .list(
            &StatusPageFilter::default(),
            StatusPageSort::Slug,
            None,
            None,
            50,
        )
        .await
        .unwrap()
        .0;
    assert_eq!(listed[0].live, None);
    let overall = StatusPageFilter {
        overall: Some(before.overall),
        ..Default::default()
    };
    assert!(
        f.list(&overall, StatusPageSort::Slug, None)
            .await
            .is_empty()
    );
    assert_eq!(f.pages.summary().await.unwrap().by_overall.unknown, 0);
    f.compute().await;
    let now = f.pages.get(v.id).await.unwrap().live.unwrap();
    assert_ne!(
        now.status_etag, before.status_etag,
        "the title is in the summary"
    );
    assert_eq!(now.summary_etag, f.board.snapshot(v.id).unwrap().etag);
}
