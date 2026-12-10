#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The announcement service over the in-memory store, with a settable clock.

use meshuptime_application::{
    AnnouncementFilter, AnnouncementOrder, AnnouncementPosition, AnnouncementProblemCode,
    AnnouncementService, AnnouncementView, AppError, Clock, ConfigDocs, HealthSnapshot,
    IncidentProjection, MonitorService, RequestContext, StatusBoard, StatusCatalog,
    StatusPageService, UuidV7Ids, keyed_config_doc_id,
};
use meshuptime_domain::config_doc::{DocChange, DocType};
use meshuptime_domain::ids::{ConfigDocEventId, ConfigDocId, MonitorId, PrincipalId};
use meshuptime_domain::monitor::SpecViolations;
use meshuptime_domain::notify::{ChannelSpec, ChannelTarget, MonitorSelector, default_events};
use meshuptime_domain::status::{
    AnnouncementSpec, AnnouncementState, Component, MAX_ANNOUNCEMENTS, PageSelector, Section,
    Severity, StatusPageInput,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::contract::{doc_event, doc_id, doc_identity, node_id, spec};
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{AlertingState, AlertingWrite};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

const T0: i64 = 1_800_000_000_000;
const DAY: i64 = 24 * 60 * 60 * 1000;

struct SetClock(AtomicI64);
impl Clock for SetClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.0.load(Ordering::SeqCst))
    }
}

struct Fixture {
    store: Arc<MemoryStore>,
    monitors: Arc<MonitorService>,
    pages: StatusPageService,
    announcements: AnnouncementService,
    clock: Arc<SetClock>,
}

impl Fixture {
    fn advance(&self, ms: i64) {
        self.clock.0.fetch_add(ms, Ordering::SeqCst);
    }

    fn now(&self) -> i64 {
        self.clock.0.load(Ordering::SeqCst)
    }

    /// A live status page, shown under `slug`.
    async fn page(&self, slug: &str) -> ConfigDocId {
        let m = self
            .monitors
            .create(ctx(None), spec(&format!("monitor of {slug}")))
            .await
            .unwrap()
            .0
            .identity
            .monitor_id;
        let input = StatusPageInput {
            slug: slug.into(),
            title: format!("{slug} title"),
            description: String::new(),
            home_url: None,
            public: true,
            uptime_days: 90,
            domains: vec![],
            sections: vec![Section {
                name: "Services".into(),
                components: vec![Component {
                    monitor_id: m,
                    name: "API".into(),
                }],
            }],
        };
        self.pages.create(&ctx(None), input).await.unwrap().view.id
    }

    async fn create(&self, s: AnnouncementSpec) -> AnnouncementView {
        self.announcements
            .create(&ctx(None), s, true)
            .await
            .unwrap()
            .view
    }

    async fn ids(&self, filter: &AnnouncementFilter, order: AnnouncementOrder) -> Vec<ConfigDocId> {
        let (views, next) = self
            .announcements
            .list(filter, order, None, 500, true)
            .await
            .unwrap();
        assert!(next.is_none());
        views.iter().map(|v| v.id).collect()
    }
}

fn fixture() -> Fixture {
    node(Arc::new(MemoryStore::new()))
}

fn node(store: Arc<MemoryStore>) -> Fixture {
    let clock = Arc::new(SetClock(AtomicI64::new(T0)));
    let monitors = Arc::new(MonitorService::new(
        store.clone(),
        store.clone(),
        clock.clone(),
        Arc::new(UuidV7Ids),
    ));
    let (_, health) = tokio::sync::watch::channel(Arc::new(HealthSnapshot::default()));
    let board = Arc::new(StatusBoard::new(
        catalog(store.clone(), clock.clone()),
        health,
        Arc::new(IncidentProjection::new(store.clone(), clock.clone())),
        monitors.clone(),
        clock.clone(),
    ));
    Fixture {
        pages: StatusPageService::new(
            store.clone(),
            monitors.clone(),
            board,
            clock.clone(),
            Arc::new(UuidV7Ids),
        ),
        announcements: AnnouncementService::new(
            store.clone(),
            catalog(store.clone(), clock.clone()),
            clock.clone(),
            Arc::new(UuidV7Ids),
        ),
        store,
        monitors,
        clock,
    }
}

fn catalog(
    store: Arc<dyn meshuptime_storage::AlertingState>,
    clock: Arc<dyn Clock>,
) -> Arc<StatusCatalog> {
    Arc::new(StatusCatalog::new(store, clock))
}

fn ctx(key: Option<&str>) -> RequestContext {
    RequestContext {
        principal: PrincipalId::new("bootstrap-admin").unwrap(),
        node_id: node_id(900),
        idempotency_key: key.map(str::to_string),
        method: "POST",
        route: "/api/v1/announcements",
    }
}

fn announcement(title: &str) -> AnnouncementSpec {
    AnnouncementSpec {
        title: title.into(),
        body: format!("{title}: details"),
        severity: Severity::Info,
        pages: PageSelector::All,
        published: true,
        starts_at_ms: None,
        ends_at_ms: None,
        notify: false,
    }
}

fn on(mut s: AnnouncementSpec, pages: &[ConfigDocId]) -> AnnouncementSpec {
    s.pages = PageSelector::Only(pages.to_vec());
    s
}

fn window(mut s: AnnouncementSpec, starts: Option<i64>, ends: Option<i64>) -> AnnouncementSpec {
    s.starts_at_ms = starts;
    s.ends_at_ms = ends;
    s
}

fn draft(mut s: AnnouncementSpec) -> AnnouncementSpec {
    s.published = false;
    s
}

fn violations(e: &AppError) -> Vec<(String, String)> {
    match e {
        AppError::Validation(SpecViolations(v)) => v
            .iter()
            .map(|v| (v.path.clone(), v.message.clone()))
            .collect(),
        other => panic!("not a validation error: {other:?}"),
    }
}

fn paths(e: &AppError) -> Vec<String> {
    violations(e).into_iter().map(|(p, _)| p).collect()
}

fn not_live(e: &AppError) -> bool {
    matches!(
        e,
        AppError::Conflict {
            code: "announcement-not-live"
        }
    )
}

#[tokio::test]
async fn crud_expire_and_etags() {
    let f = fixture();
    let created = f
        .announcements
        .create(&ctx(None), announcement("Upgrade"), true)
        .await
        .unwrap();
    assert!(created.created);
    let v = created.view;
    assert_eq!(v.spec, announcement("Upgrade"));
    assert_eq!(v.state, AnnouncementState::Active);
    assert_eq!(
        (v.created_at, v.updated_at),
        (TimestampMs(T0), TimestampMs(T0))
    );
    assert!(v.problems.is_empty());
    assert_eq!(v.page_labels, Some(vec![]), "`all` names no page");
    assert_eq!(f.announcements.get(v.id, true).await.unwrap(), v);

    // A replace with the current etag moves it; created_at stays.
    f.advance(1_000);
    let mut next = announcement("Upgrade, rescheduled");
    next.severity = Severity::Warning;
    let replaced = f
        .announcements
        .replace(&ctx(None), v.id, next.clone(), Some(v.etag), true)
        .await
        .unwrap();
    assert_ne!(replaced.etag, v.etag);
    assert_eq!(replaced.spec, next);
    assert_eq!(replaced.created_at, TimestampMs(T0));
    assert_eq!(replaced.updated_at, TimestampMs(T0 + 1_000));
    assert_eq!(f.announcements.get(v.id, true).await.unwrap(), replaced);

    // The old etag is stale for replace, expire and delete alike.
    let stale = f
        .announcements
        .replace(&ctx(None), v.id, next.clone(), Some(v.etag), true)
        .await;
    assert!(matches!(stale, Err(AppError::EtagMismatch { .. })));
    let stale = f
        .announcements
        .expire(&ctx(None), v.id, Some(v.etag), true)
        .await;
    assert!(matches!(stale, Err(AppError::EtagMismatch { .. })));
    let stale = f.announcements.delete(&ctx(None), v.id, Some(v.etag)).await;
    assert!(matches!(stale, Err(AppError::EtagMismatch { .. })));

    // Expiring sets the end to the server's now.
    f.advance(1_000);
    let expired = f
        .announcements
        .expire(&ctx(None), v.id, Some(replaced.etag), true)
        .await
        .unwrap();
    assert_eq!(expired.state, AnnouncementState::Expired);
    assert_eq!(expired.spec.ends_at_ms, Some(T0 + 2_000));
    assert_eq!(expired.spec.starts_at_ms, None);
    assert_eq!(expired.updated_at, TimestampMs(T0 + 2_000));
    assert_ne!(expired.etag, replaced.etag);
    assert_eq!(f.announcements.get(v.id, true).await.unwrap(), expired);

    f.announcements
        .delete(&ctx(None), v.id, Some(expired.etag))
        .await
        .unwrap();
    for result in [
        f.announcements.get(v.id, true).await.map(|_| ()),
        f.announcements
            .replace(&ctx(None), v.id, next.clone(), None, true)
            .await
            .map(|_| ()),
        f.announcements.delete(&ctx(None), v.id, None).await,
        f.announcements
            .expire(&ctx(None), v.id, None, true)
            .await
            .map(|_| ()),
    ] {
        assert!(matches!(result, Err(AppError::NotFound)), "{result:?}");
    }

    // A keyed create replays, and a reused key with another body is refused.
    let first = f
        .announcements
        .create(&ctx(Some("k1")), announcement("Keyed"), true)
        .await
        .unwrap();
    assert!(first.created);
    let replay = f
        .announcements
        .create(&ctx(Some("k1")), announcement("Keyed"), true)
        .await
        .unwrap();
    assert!(!replay.created);
    assert_eq!(replay.view, first.view);
    let reused = f
        .announcements
        .create(&ctx(Some("k1")), announcement("Another"), true)
        .await;
    assert!(matches!(reused, Err(AppError::IdempotencyKeyReused)));
}

#[tokio::test]
async fn expire_refuses_drafts_and_expired() {
    let f = fixture();
    let now = f.now();
    let draft = f.create(draft(announcement("Draft"))).await;
    let expired = f
        .create(window(announcement("Over"), Some(now - DAY), Some(now - 1)))
        .await;
    assert_eq!(expired.state, AnnouncementState::Expired);
    for v in [&draft, &expired] {
        let r = f.announcements.expire(&ctx(None), v.id, None, true).await;
        assert!(not_live(r.as_ref().unwrap_err()), "{r:?}");
        // Nothing was written.
        assert_eq!(f.announcements.get(v.id, true).await.unwrap(), *v);
    }
    // An expiry right at its end is expired, too.
    let edge = f
        .create(window(announcement("Edge"), Some(now - DAY), Some(now)))
        .await;
    let r = f
        .announcements
        .expire(&ctx(None), edge.id, None, true)
        .await;
    assert!(not_live(r.as_ref().unwrap_err()));
    assert!(matches!(
        f.announcements
            .expire(
                &ctx(None),
                ConfigDocId::from_uuid(uuid::Uuid::nil()),
                None,
                true
            )
            .await,
        Err(AppError::NotFound)
    ));

    // A scheduled announcement expires: its start is cleared, so the window stays valid.
    let scheduled = f
        .create(window(
            announcement("Soon"),
            Some(now + DAY),
            Some(now + 2 * DAY),
        ))
        .await;
    assert_eq!(scheduled.state, AnnouncementState::Scheduled);
    let e = f
        .announcements
        .expire(&ctx(None), scheduled.id, None, true)
        .await
        .unwrap();
    assert_eq!(e.state, AnnouncementState::Expired);
    assert_eq!((e.spec.starts_at_ms, e.spec.ends_at_ms), (None, Some(now)));

    // An active one keeps a start that leaves a valid window...
    let active = f
        .create(window(announcement("Now"), Some(now - 1), Some(now + DAY)))
        .await;
    let e = f
        .announcements
        .expire(&ctx(None), active.id, None, true)
        .await
        .unwrap();
    assert_eq!(
        (e.spec.starts_at_ms, e.spec.ends_at_ms),
        (Some(now - 1), Some(now))
    );
    // ...and drops one that would not (F21): a start at this very moment, or more than
    // 366 days ago.
    let at_now = f
        .create(window(announcement("This ms"), Some(now), None))
        .await;
    let e = f
        .announcements
        .expire(&ctx(None), at_now.id, None, true)
        .await
        .unwrap();
    assert_eq!((e.spec.starts_at_ms, e.spec.ends_at_ms), (None, Some(now)));
    let old = f
        .create(window(announcement("Old"), Some(now - 400 * DAY), None))
        .await;
    assert_eq!(old.state, AnnouncementState::Active);
    let e = f
        .announcements
        .expire(&ctx(None), old.id, None, true)
        .await
        .unwrap();
    assert_eq!((e.spec.starts_at_ms, e.spec.ends_at_ms), (None, Some(now)));
    let just_inside = f
        .create(window(announcement("366"), Some(now - 366 * DAY), None))
        .await;
    let e = f
        .announcements
        .expire(&ctx(None), just_inside.id, None, true)
        .await
        .unwrap();
    assert_eq!(e.spec.starts_at_ms, Some(now - 366 * DAY));

    // It changes only the window: a page deleted since does not stop it (F21).
    let page = f.page("status").await;
    let on_page = f.create(on(announcement("Paged"), &[page])).await;
    f.pages.delete(&ctx(None), page, None).await.unwrap();
    let e = f
        .announcements
        .expire(&ctx(None), on_page.id, None, true)
        .await
        .unwrap();
    assert_eq!(e.state, AnnouncementState::Expired);
    assert_eq!(e.problems.len(), 1);
}

#[tokio::test]
async fn unknown_pages_are_refused_and_deleted_pages_become_problems() {
    let f = fixture();
    let (p1, p2) = (f.page("one").await, f.page("two").await);
    let ghost = doc_id(77);

    let e = f
        .announcements
        .create(&ctx(None), on(announcement("A"), &[p1, ghost, p2]), true)
        .await
        .unwrap_err();
    assert_eq!(
        violations(&e),
        [("pages.1".to_string(), "unknown status page".to_string())]
    );
    // Together with the spec's own violations, in one answer.
    let mut bad = on(announcement("A"), &[ghost]);
    bad.title = String::new();
    let e = f
        .announcements
        .create(&ctx(None), bad, true)
        .await
        .unwrap_err();
    assert_eq!(paths(&e), ["title", "pages.0"]);
    // Another type's id is no page.
    let channel = doc_id(88);
    f.store
        .apply_alerting(&[
            AlertingWrite::InsertDoc(doc_identity(88, DocType::Channel)),
            AlertingWrite::InsertDocEvent(doc_event(1_000, 88, 5, DocChange::Set(channel_json()))),
        ])
        .await
        .unwrap();
    let e = f
        .announcements
        .create(&ctx(None), on(announcement("A"), &[channel]), true)
        .await
        .unwrap_err();
    assert_eq!(paths(&e), ["pages.0"]);

    let v = f.create(on(announcement("Both"), &[p1, p2])).await;
    assert!(v.problems.is_empty());
    let labels = v.page_labels.clone().unwrap();
    assert_eq!(
        labels
            .iter()
            .map(|l| (l.id, l.slug.as_str(), l.title.as_str()))
            .collect::<Vec<_>>(),
        [(p1, "one", "one title"), (p2, "two", "two title")]
    );

    // A replace names an unknown page the same way, before the target is looked at (a
    // missing target or a stale etag does not hide it).
    let e = f
        .announcements
        .replace(
            &ctx(None),
            v.id,
            on(announcement("B"), &[ghost]),
            Some(v.etag),
            true,
        )
        .await
        .unwrap_err();
    assert_eq!(paths(&e), ["pages.0"]);
    let e = f
        .announcements
        .replace(
            &ctx(None),
            doc_id(78),
            on(announcement("B"), &[ghost]),
            None,
            true,
        )
        .await
        .unwrap_err();
    assert_eq!(paths(&e), ["pages.0"]);
    let e = f
        .announcements
        .replace(
            &ctx(None),
            v.id,
            on(announcement("B"), &[ghost]),
            Some(ConfigDocEventId::from_uuid(uuid::Uuid::from_u128(5))),
            true,
        )
        .await
        .unwrap_err();
    assert_eq!(paths(&e), ["pages.0"]);

    // A page deleted since: a problem at its position, no label.
    f.pages.delete(&ctx(None), p1, None).await.unwrap();
    let after = f.announcements.get(v.id, true).await.unwrap();
    assert_eq!(after.problems.len(), 1);
    assert_eq!(after.problems[0].code, AnnouncementProblemCode::PageMissing);
    assert_eq!(after.problems[0].path, "pages.0");
    assert_eq!(
        after
            .page_labels
            .unwrap()
            .iter()
            .map(|l| l.id)
            .collect::<Vec<_>>(),
        [p2]
    );
    // Still readable and editable (a replace that keeps the dead page is refused).
    let e = f
        .announcements
        .replace(
            &ctx(None),
            v.id,
            on(announcement("Both"), &[p1, p2]),
            None,
            true,
        )
        .await
        .unwrap_err();
    assert_eq!(paths(&e), ["pages.0"]);
    f.announcements
        .replace(
            &ctx(None),
            v.id,
            on(announcement("Both"), &[p2]),
            None,
            true,
        )
        .await
        .unwrap();

    // A keyed replay is not a new write: it does not look at pages again.
    let first = f
        .announcements
        .create(&ctx(Some("k")), on(announcement("Keyed"), &[p2]), true)
        .await
        .unwrap();
    f.pages.delete(&ctx(None), p2, None).await.unwrap();
    let replay = f
        .announcements
        .create(&ctx(Some("k")), on(announcement("Keyed"), &[p2]), true)
        .await
        .unwrap();
    assert!(!replay.created);
    assert_eq!(replay.view.id, first.view.id);
    assert_eq!(replay.view.problems.len(), 1);
}

fn channel_json() -> String {
    ChannelSpec {
        name: "ops".into(),
        enabled: true,
        target: ChannelTarget::Webhook {
            url: "https://example.com/hook".into(),
            secret_ref: None,
        },
        monitors: MonitorSelector::All,
        events: default_events(),
    }
    .canonical_json()
    .unwrap()
}

#[tokio::test]
async fn list_filters_by_state_and_page_and_orders_by_creation() {
    let f = fixture();
    let now = f.now();
    let p1 = f.page("one").await;
    let p2 = f.page("two").await;
    let mut made = Vec::new();
    for (title, s) in [
        ("draft all", draft(announcement("d"))),
        (
            "scheduled p1",
            on(window(announcement("s"), Some(now + DAY), None), &[p1]),
        ),
        ("active p1 p2", on(announcement("a"), &[p1, p2])),
        (
            "expired all",
            window(announcement("e"), None, Some(now + 10)),
        ),
        ("active p2", on(announcement("b"), &[p2])),
    ] {
        let mut s = s;
        s.title = title.into();
        made.push(f.create(s).await);
        f.advance(1);
    }
    f.advance(100); // "expired all" has ended
    let id = |i: usize| made[i].id;
    let all = AnnouncementFilter::default();
    assert_eq!(
        f.ids(&all, AnnouncementOrder::Oldest).await,
        [id(0), id(1), id(2), id(3), id(4)]
    );
    assert_eq!(
        f.ids(&all, AnnouncementOrder::Newest).await,
        [id(4), id(3), id(2), id(1), id(0)]
    );
    let states = |s: &[AnnouncementState]| AnnouncementFilter {
        states: s.to_vec(),
        page: None,
    };
    use AnnouncementState::*;
    assert_eq!(
        f.ids(&states(&[Active]), AnnouncementOrder::Oldest).await,
        [id(2), id(4)]
    );
    assert_eq!(
        f.ids(&states(&[Draft, Expired]), AnnouncementOrder::Oldest)
            .await,
        [id(0), id(3)]
    );
    assert_eq!(
        f.ids(&states(&[Scheduled]), AnnouncementOrder::Newest)
            .await,
        [id(1)]
    );
    // The state is computed at read time: advancing the clock moves the scheduled one on.
    f.advance(2 * DAY);
    assert_eq!(
        f.ids(&states(&[Active]), AnnouncementOrder::Oldest).await,
        [id(1), id(2), id(4)]
    );
    // `page`: shown there, by `all` or by listing.
    let page = |p| AnnouncementFilter {
        states: vec![],
        page: Some(p),
    };
    assert_eq!(
        f.ids(&page(p1), AnnouncementOrder::Oldest).await,
        [id(0), id(1), id(2), id(3)]
    );
    assert_eq!(
        f.ids(&page(p2), AnnouncementOrder::Oldest).await,
        [id(0), id(2), id(3), id(4)]
    );
    assert_eq!(
        f.ids(
            &AnnouncementFilter {
                states: vec![Active],
                page: Some(p1)
            },
            AnnouncementOrder::Oldest
        )
        .await,
        [id(1), id(2)]
    );
    // An item says which state it is in, and carries its page labels.
    let (views, _) = f
        .announcements
        .list(&all, AnnouncementOrder::Oldest, None, 10, true)
        .await
        .unwrap();
    assert_eq!(views[2].page_labels.as_ref().unwrap().len(), 2);
    assert_eq!(views[0].page_labels, Some(vec![]));
    assert_eq!(views[3].state, Expired);

    // Keyset pages over (created_at, id), the same time breaking ties by id.
    let tie_a = f.create(announcement("tie a")).await;
    let tie_b = f.create(announcement("tie b")).await;
    assert_eq!(tie_a.created_at, tie_b.created_at);
    for order in [AnnouncementOrder::Newest, AnnouncementOrder::Oldest] {
        let full = f.ids(&all, order).await;
        let mut seen = Vec::new();
        let mut after: Option<AnnouncementPosition> = None;
        loop {
            let (views, next) = f
                .announcements
                .list(&all, order, after.clone(), 2, true)
                .await
                .unwrap();
            assert!(views.len() <= 2);
            seen.extend(views.iter().map(|v| v.id));
            match next {
                Some(n) => {
                    assert_eq!(n.order, order);
                    after = Some(n);
                }
                None => break,
            }
        }
        assert_eq!(seen, full, "{order:?}");
    }
    let newest = f.ids(&all, AnnouncementOrder::Newest).await;
    let mut ties = [tie_a.id, tie_b.id];
    ties.sort();
    assert_eq!(newest[..2], [ties[1], ties[0]]);

    // A position of the other order is refused.
    let (_, next) = f
        .announcements
        .list(&all, AnnouncementOrder::Newest, None, 2, true)
        .await
        .unwrap();
    let e = f
        .announcements
        .list(&all, AnnouncementOrder::Oldest, next, 2, true)
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::InvalidRequest(_)), "{e:?}");
}

#[tokio::test]
async fn summary_counts_by_state() {
    let f = fixture();
    let now = f.now();
    let p = f.page("one").await;
    let q = f.page("two").await;
    let zero = f.announcements.summary(None).await.unwrap();
    assert_eq!(
        (
            zero.total,
            zero.draft,
            zero.scheduled,
            zero.active,
            zero.expired
        ),
        (0, 0, 0, 0, 0)
    );
    assert_eq!(zero.max, MAX_ANNOUNCEMENTS);
    f.create(draft(announcement("d1"))).await;
    f.create(draft(on(announcement("d2"), &[p]))).await;
    f.create(window(announcement("s"), Some(now + 5), None))
        .await;
    f.create(announcement("a1")).await;
    f.create(on(announcement("a2"), &[p])).await;
    f.create(on(announcement("a3"), &[p])).await;
    f.create(on(announcement("q only"), &[q])).await;
    f.create(window(announcement("e"), None, Some(now - 1)))
        .await;
    let s = f.announcements.summary(None).await.unwrap();
    assert_eq!(
        (s.total, s.draft, s.scheduled, s.active, s.expired),
        (8, 2, 1, 4, 1)
    );
    // For one page: those it shows, `all` included.
    let s = f.announcements.summary(Some(p)).await.unwrap();
    assert_eq!(
        (s.total, s.draft, s.scheduled, s.active, s.expired),
        (7, 2, 1, 3, 1)
    );
    let other = f.announcements.summary(Some(doc_id(5))).await.unwrap();
    assert_eq!(
        (
            other.total,
            other.draft,
            other.scheduled,
            other.active,
            other.expired
        ),
        (4, 1, 1, 1, 1)
    );
    // The summary counts what the list returns.
    for st in AnnouncementState::ALL {
        let listed = f
            .ids(
                &AnnouncementFilter {
                    states: vec![st],
                    page: None,
                },
                AnnouncementOrder::Newest,
            )
            .await
            .len();
        let counted = match st {
            AnnouncementState::Draft => 2,
            AnnouncementState::Scheduled => 1,
            AnnouncementState::Active => 4,
            AnnouncementState::Expired => 1,
        };
        assert_eq!(listed, counted, "{st:?}");
    }
}

/// `n` live announcements written straight into the store.
async fn fill(store: &MemoryStore, n: u128) {
    let json = announcement("filler").canonical_json().unwrap();
    let mut writes = Vec::new();
    for i in 0..n {
        let doc = 10_000 + i;
        writes.push(AlertingWrite::InsertDoc(doc_identity(
            doc,
            DocType::Announcement,
        )));
        writes.push(AlertingWrite::InsertDocEvent(doc_event(
            20_000 + i,
            doc,
            5,
            DocChange::Set(json.clone()),
        )));
    }
    for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
        store.apply_alerting(&batch).await.unwrap();
    }
}

#[tokio::test]
async fn the_announcement_cap_is_enforced() {
    let f = fixture();
    let keyed = f
        .announcements
        .create(&ctx(Some("early")), announcement("keyed"), true)
        .await
        .unwrap();
    fill(&f.store, (MAX_ANNOUNCEMENTS - 2) as u128).await;
    // 499 live: one more fits.
    let last = f.create(announcement("last")).await;
    let s = f.announcements.summary(None).await.unwrap();
    assert_eq!(s.total, MAX_ANNOUNCEMENTS);
    let e = f
        .announcements
        .create(&ctx(None), announcement("one too many"), true)
        .await
        .unwrap_err();
    assert!(
        matches!(
            e,
            AppError::LimitReached {
                limit: MAX_ANNOUNCEMENTS,
                ..
            }
        ),
        "{e:?}"
    );
    // The cap is for creating (F3): a replay, a replace, an expire and a delete all go on.
    let replay = f
        .announcements
        .create(&ctx(Some("early")), announcement("keyed"), true)
        .await
        .unwrap();
    assert!(!replay.created);
    assert_eq!(replay.view.id, keyed.view.id);
    f.announcements
        .replace(&ctx(None), last.id, announcement("edited"), None, true)
        .await
        .unwrap();
    f.announcements
        .expire(&ctx(None), last.id, None, true)
        .await
        .unwrap();
    // Above the cap (what a partition's healing can leave): still editable, not creatable.
    fill_more(&f.store, 3).await;
    assert!(f.announcements.summary(None).await.unwrap().total > MAX_ANNOUNCEMENTS);
    f.announcements
        .replace(
            &ctx(None),
            last.id,
            announcement("edited again"),
            None,
            true,
        )
        .await
        .unwrap();
    // A delete makes room only once the count is under the cap again.
    let limit = |e: &AppError| {
        matches!(
            e,
            AppError::LimitReached {
                what: "announcements",
                limit: MAX_ANNOUNCEMENTS
            }
        )
    };
    f.announcements
        .delete(&ctx(None), last.id, None)
        .await
        .unwrap();
    let e = f
        .announcements
        .create(&ctx(None), announcement("x"), true)
        .await
        .unwrap_err();
    assert!(limit(&e), "{e:?}");
    // 502 live: two more deletes leave 500, still full; the third leaves room for one.
    for doc in [50_000, 50_001] {
        f.announcements
            .delete(&ctx(None), doc_id(doc), None)
            .await
            .unwrap();
    }
    let e = f
        .announcements
        .create(&ctx(None), announcement("x"), true)
        .await
        .unwrap_err();
    assert!(limit(&e), "{e:?}");
    f.announcements
        .delete(&ctx(None), doc_id(50_002), None)
        .await
        .unwrap();
    f.announcements
        .create(&ctx(None), announcement("fits again"), true)
        .await
        .unwrap();
    let e = f
        .announcements
        .create(&ctx(None), announcement("full again"), true)
        .await
        .unwrap_err();
    assert!(limit(&e), "{e:?}");
}

async fn fill_more(store: &MemoryStore, n: u128) {
    let json = announcement("healed").canonical_json().unwrap();
    let mut writes = Vec::new();
    for i in 0..n {
        let doc = 50_000 + i;
        writes.push(AlertingWrite::InsertDoc(doc_identity(
            doc,
            DocType::Announcement,
        )));
        writes.push(AlertingWrite::InsertDocEvent(doc_event(
            60_000 + i,
            doc,
            5,
            DocChange::Set(json.clone()),
        )));
    }
    for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
        store.apply_alerting(&batch).await.unwrap();
    }
}

#[tokio::test]
async fn page_labels_need_status_pages_read() {
    let f = fixture();
    let p = f.page("one").await;
    let v = f.create(on(announcement("A"), &[p])).await;
    assert_eq!(v.page_labels.as_ref().unwrap().len(), 1);
    // Without the right to read pages the labels are absent everywhere a view is returned.
    let hidden = f.announcements.get(v.id, false).await.unwrap();
    assert_eq!(hidden.page_labels, None);
    assert_eq!(hidden.spec.pages, PageSelector::Only(vec![p]));
    let (listed, _) = f
        .announcements
        .list(
            &AnnouncementFilter::default(),
            AnnouncementOrder::Newest,
            None,
            10,
            false,
        )
        .await
        .unwrap();
    assert_eq!(listed[0].page_labels, None);
    let all = f
        .announcements
        .create(&ctx(None), announcement("B"), false)
        .await
        .unwrap();
    assert_eq!(all.view.page_labels, None, "`all` too: null, not empty");
    let replaced = f
        .announcements
        .replace(&ctx(None), v.id, on(announcement("A2"), &[p]), None, false)
        .await
        .unwrap();
    assert_eq!(replaced.page_labels, None);
    let expired = f
        .announcements
        .expire(&ctx(None), v.id, None, false)
        .await
        .unwrap();
    assert_eq!(expired.page_labels, None);
    // The problems name a position, not a page: they stay.
    f.pages.delete(&ctx(None), p, None).await.unwrap();
    let after = f.announcements.get(v.id, false).await.unwrap();
    assert_eq!(after.problems.len(), 1);
    assert_eq!(after.page_labels, None);
}

#[tokio::test]
async fn a_document_of_another_type_is_not_found() {
    let f = fixture();
    let p = f.page("one").await;
    let page_before = f.pages.get(p).await.unwrap();
    f.store
        .apply_alerting(&[
            AlertingWrite::InsertDoc(doc_identity(88, DocType::Channel)),
            AlertingWrite::InsertDocEvent(doc_event(1_000, 88, 5, DocChange::Set(channel_json()))),
        ])
        .await
        .unwrap();
    let channel = doc_id(88);
    let store = f.store.clone();
    let events_of = |id| {
        let store = store.clone();
        async move {
            store
                .config_doc_events(&[id])
                .await
                .unwrap()
                .into_iter()
                .map(|e| e.unwrap().event_id)
                .collect::<Vec<_>>()
        }
    };
    let (page_events, channel_events) = (events_of(p).await, events_of(channel).await);
    for id in [p, channel] {
        let etag = if id == p {
            Some(page_before.etag)
        } else {
            None
        };
        for result in [
            f.announcements.get(id, true).await.map(|_| ()),
            f.announcements
                .replace(&ctx(None), id, announcement("hijack"), etag, true)
                .await
                .map(|_| ()),
            f.announcements
                .replace(&ctx(None), id, announcement("hijack"), None, true)
                .await
                .map(|_| ()),
            f.announcements
                .expire(&ctx(None), id, etag, true)
                .await
                .map(|_| ()),
            f.announcements.delete(&ctx(None), id, etag).await,
            f.announcements.delete(&ctx(None), id, None).await,
        ] {
            assert!(matches!(result, Err(AppError::NotFound)), "{result:?}");
        }
    }
    // Neither document was touched.
    assert_eq!(events_of(p).await, page_events);
    assert_eq!(events_of(channel).await, channel_events);
    assert_eq!(f.pages.get(p).await.unwrap(), page_before);
    // The generic core agrees: an announcement's reads see no page or channel.
    let docs =
        ConfigDocs::<AnnouncementSpec>::new(f.store.clone(), f.clock.clone(), Arc::new(UuidV7Ids));
    assert!(matches!(docs.get(p).await, Err(AppError::NotFound)));
    assert!(matches!(
        docs.events(channel).await,
        Err(AppError::NotFound)
    ));
    assert!(docs.live().await.unwrap().is_empty());
    // And lists and summaries never count them.
    assert_eq!(f.announcements.summary(None).await.unwrap().total, 0);
    assert!(
        f.ids(&AnnouncementFilter::default(), AnnouncementOrder::Newest)
            .await
            .is_empty()
    );
}

/// A keyed create whose derived id already belongs to a document of another type must not
/// append to it (the route in the key's material makes this unreachable through the API; the
/// core does not rely on that).
#[tokio::test]
async fn a_keyed_create_refuses_an_id_another_type_holds() {
    let f = fixture();
    let key = ctx(Some("shared-key"));
    let id = keyed_config_doc_id(&key).unwrap();

    // A status page lives at the id an announcement's keyed create derives.
    let page_spec = StatusPageInput {
        slug: "held".into(),
        title: "held".into(),
        description: String::new(),
        home_url: None,
        public: true,
        uptime_days: 90,
        domains: vec![],
        sections: vec![Section {
            name: "S".into(),
            components: vec![Component {
                monitor_id: MonitorId::from_uuid(uuid::Uuid::from_u128(1)),
                name: "c".into(),
            }],
        }],
    }
    .into_spec()
    .unwrap();
    let mut identity = doc_identity(1, DocType::StatusPage);
    identity.doc_id = id;
    let mut event = doc_event(1, 1, 5, DocChange::Set(page_spec.canonical_json().unwrap()));
    event.doc_id = id;
    f.store
        .apply_alerting(&[
            AlertingWrite::InsertDoc(identity),
            AlertingWrite::InsertDocEvent(event),
        ])
        .await
        .unwrap();
    let before = f.store.config_doc_events(&[id]).await.unwrap().len();
    let e = f
        .announcements
        .create(&key, announcement("collide"), true)
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::IdempotencyKeyReused), "{e:?}");
    assert_eq!(
        f.store.config_doc_events(&[id]).await.unwrap().len(),
        before
    );
    assert_eq!(f.announcements.summary(None).await.unwrap().total, 0);

    // And the other way round: an announcement lives where a page's keyed create derives.
    let key2 = ctx(Some("another-key"));
    let id2 = keyed_config_doc_id(&key2).unwrap();
    let mut identity = doc_identity(2, DocType::Announcement);
    identity.doc_id = id2;
    let mut event = doc_event(
        2,
        2,
        5,
        DocChange::Set(announcement("held").canonical_json().unwrap()),
    );
    event.doc_id = id2;
    f.store
        .apply_alerting(&[
            AlertingWrite::InsertDoc(identity),
            AlertingWrite::InsertDocEvent(event),
        ])
        .await
        .unwrap();
    let m = f
        .monitors
        .create(ctx(None), spec("m"))
        .await
        .unwrap()
        .0
        .identity
        .monitor_id;
    let input = StatusPageInput {
        slug: "collide".into(),
        title: "collide".into(),
        description: String::new(),
        home_url: None,
        public: true,
        uptime_days: 90,
        domains: vec![],
        sections: vec![Section {
            name: "S".into(),
            components: vec![Component {
                monitor_id: m,
                name: "c".into(),
            }],
        }],
    };
    let before = f.store.config_doc_events(&[id2]).await.unwrap().len();
    let e = f.pages.create(&key2, input).await.unwrap_err();
    assert!(matches!(e, AppError::IdempotencyKeyReused), "{e:?}");
    assert_eq!(
        f.store.config_doc_events(&[id2]).await.unwrap().len(),
        before
    );
    // Only the page that was there.
    assert_eq!(f.pages.summary().await.unwrap().total, 1);
}

/// Two services (as two constructions in one process) over one store share their write lock
/// (review #5): two concurrent creates at cap - 1 leave exactly one winner.
#[tokio::test]
async fn concurrent_creates_at_cap_minus_one_have_one_winner() {
    let f = fixture();
    fill(&f.store, (MAX_ANNOUNCEMENTS - 1) as u128).await;
    let twin = AnnouncementService::new(
        f.store.clone(),
        catalog(f.store.clone(), f.clock.clone()),
        f.clock.clone(),
        Arc::new(UuidV7Ids),
    );
    let c = ctx(None);
    let (a, b) = tokio::join!(
        f.announcements.create(&c, announcement("a"), true),
        twin.create(&c, announcement("b"), true),
    );
    let wins = [a.is_ok(), b.is_ok()];
    assert_eq!(wins.iter().filter(|w| **w).count(), 1, "{wins:?}");
    let loser = a.err().or(b.err()).unwrap();
    assert!(matches!(loser, AppError::LimitReached { .. }), "{loser:?}");
    assert_eq!(
        f.announcements.summary(None).await.unwrap().total,
        MAX_ANNOUNCEMENTS
    );
    // A node of its own (another store) has a lock of its own.
    let other = node(Arc::new(MemoryStore::new()));
    assert!(
        other
            .announcements
            .create(&ctx(None), announcement("c"), true)
            .await
            .is_ok()
    );
}

/// A memory store that, while armed, lets a second writer edit the announcement between
/// `expire`'s read and its write (its second head read of an attempt), and can fail reads of
/// status pages.
struct RacingStore {
    inner: Arc<MemoryStore>,
    racer: AnnouncementService,
    target: ConfigDocId,
    /// What the racer writes, one per attempt, while any remain.
    edits: std::sync::Mutex<Vec<AnnouncementSpec>>,
    heads: std::sync::atomic::AtomicUsize,
    page_reads_fail: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl AlertingState for RacingStore {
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
        d: &[ConfigDocId],
    ) -> Result<
        Vec<meshuptime_storage::Loaded<meshuptime_domain::config_doc::ConfigDocEvent>>,
        meshuptime_storage::StorageError,
    > {
        self.inner.config_doc_events(d).await
    }
    async fn config_doc_heads(
        &self,
        t: DocType,
    ) -> Result<
        Vec<meshuptime_storage::Loaded<meshuptime_storage::DocHead>>,
        meshuptime_storage::StorageError,
    > {
        if t == DocType::StatusPage && self.page_reads_fail.load(Ordering::SeqCst) {
            return Err(meshuptime_storage::StorageError::Unavailable(
                "pages are down".into(),
            ));
        }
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
        if t == DocType::Announcement && id == self.target {
            let n = self.heads.fetch_add(1, Ordering::SeqCst) + 1;
            // The second read of an attempt is the write's own.
            let edit = n
                .is_multiple_of(2)
                .then(|| self.edits.lock().unwrap().pop())
                .flatten();
            if let Some(spec) = edit {
                self.racer
                    .replace(&ctx(None), self.target, spec, None, false)
                    .await
                    .unwrap();
            }
        }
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

struct Racing {
    store: Arc<RacingStore>,
    service: AnnouncementService,
}

/// One live announcement over a racing store, and the service that expires it.
async fn racing(edits: Vec<AnnouncementSpec>) -> (Racing, AnnouncementView) {
    let clock = Arc::new(SetClock(AtomicI64::new(T0)));
    let inner = Arc::new(MemoryStore::new());
    let racer = AnnouncementService::new(
        inner.clone(),
        catalog(inner.clone(), clock.clone()),
        clock.clone(),
        Arc::new(UuidV7Ids),
    );
    let made = racer
        .create(&ctx(None), announcement("target"), false)
        .await
        .unwrap()
        .view;
    let store = Arc::new(RacingStore {
        inner,
        racer,
        target: made.id,
        edits: std::sync::Mutex::new(edits),
        heads: std::sync::atomic::AtomicUsize::new(0),
        page_reads_fail: std::sync::atomic::AtomicBool::new(false),
    });
    let service = AnnouncementService::new(
        store.clone(),
        catalog(store.clone(), clock.clone()),
        clock.clone(),
        Arc::new(UuidV7Ids),
    );
    (Racing { store, service }, made)
}

#[tokio::test]
async fn expire_without_if_match_survives_a_racing_write() {
    // Another writer edits the announcement between the read and the write, up to three
    // times: without `If-Match` the expiry reads again and goes through.
    let edits: Vec<_> = (0..3)
        .map(|n| announcement(&format!("raced {n}")))
        .collect();
    let (r, made) = racing(edits).await;
    let e = r
        .service
        .expire(&ctx(None), made.id, None, false)
        .await
        .unwrap();
    assert_eq!(e.state, AnnouncementState::Expired);
    assert_eq!(
        e.spec.title, "raced 0",
        "the last edit won the read, then was ended"
    );
    assert_eq!(r.store.edits.lock().unwrap().len(), 0);

    // A fourth consecutive race gives up as busy, not as a 412: no `If-Match` was sent.
    let edits: Vec<_> = (0..4)
        .map(|n| announcement(&format!("raced {n}")))
        .collect();
    let (r, made) = racing(edits).await;
    let e = r
        .service
        .expire(&ctx(None), made.id, None, false)
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::Busy), "{e:?}");

    // With `If-Match`, a race is the client's 412, at once.
    let (r, made) = racing(vec![announcement("raced")]).await;
    let e = r
        .service
        .expire(&ctx(None), made.id, Some(made.etag), false)
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::EtagMismatch { .. }), "{e:?}");
    assert_eq!(r.store.edits.lock().unwrap().len(), 0, "no retry was made");

    // The state is checked again on each read: a writer that ended it first wins.
    let ended = window(announcement("ended"), None, Some(T0));
    let (r, made) = racing(vec![ended]).await;
    let e = r
        .service
        .expire(&ctx(None), made.id, None, false)
        .await
        .unwrap_err();
    assert!(not_live(&e), "{e:?}");
}

#[tokio::test]
async fn expire_reads_pages_before_it_writes() {
    let (r, made) = racing(vec![]).await;
    r.store.page_reads_fail.store(true, Ordering::SeqCst);
    let e = r
        .service
        .expire(&ctx(None), made.id, None, true)
        .await
        .unwrap_err();
    assert!(matches!(e, AppError::StorageUnavailable), "{e:?}");
    // Nothing was written: a completed expiry is never reported as a failure.
    r.store.page_reads_fail.store(false, Ordering::SeqCst);
    let after = r.service.get(made.id, true).await.unwrap();
    assert_eq!(after.state, AnnouncementState::Active);
    assert_eq!(after.etag, made.etag);
}

#[tokio::test]
async fn an_announcement_at_the_budget_edge_can_be_expired_and_one_past_it_is_refused() {
    let f = fixture();
    let make = |n: usize| {
        let mut s = announcement("t");
        s.title = "t".into();
        s.body = format!("{}{}", "é".repeat(n / 2), "a".repeat(n % 2));
        s
    };
    // The largest body that is valid with no end set.
    let largest = (1..=2 * meshuptime_domain::status::MAX_ANNOUNCEMENT_BODY_CHARS)
        .rev()
        .find(|&n| make(n).validate().is_ok() && make(n).body.chars().count() <= 2000)
        .unwrap();
    let edge = f.create(make(largest)).await;
    f.advance(1_000);
    let ended = f
        .announcements
        .expire(&ctx(None), edge.id, None, true)
        .await
        .unwrap();
    assert_eq!(ended.state, AnnouncementState::Expired);
    assert!(ended.spec.canonical_json().unwrap().len() <= 4096);
    // One byte more would only fit without an end: refused at create.
    let e = f
        .announcements
        .create(&ctx(None), make(largest + 1), true)
        .await
        .unwrap_err();
    assert_eq!(paths(&e), ["announcement"]);
}

/// `notified_at` is the clock of the publication (the first `set` published with `notify`
/// after an unpublished one), derived from the events: edits, a late `notify` and expiry do
/// not move it, and every read (get, list, the write's own answer) agrees.
#[tokio::test]
async fn notified_at_is_the_publication() {
    let f = fixture();
    let mut notifying = announcement("Upgrade");
    notifying.notify = true;

    // A draft with notify on has not notified.
    let a = f.create(draft(notifying.clone())).await;
    assert_eq!(a.notified_at, None);
    // Published: the write's answer carries the publication's time.
    f.advance(1_000);
    let published_at = TimestampMs(f.now());
    let v = f
        .announcements
        .replace(&ctx(None), a.id, notifying.clone(), None, true)
        .await
        .unwrap();
    assert_eq!(v.notified_at, Some(published_at));
    // An edit, then an expiry, keep it.
    f.advance(1_000);
    let mut edited = notifying.clone();
    edited.body = "A typo fixed.".into();
    let v = f
        .announcements
        .replace(&ctx(None), a.id, edited, None, true)
        .await
        .unwrap();
    assert_eq!(v.notified_at, Some(published_at));
    f.advance(1_000);
    let v = f
        .announcements
        .expire(&ctx(None), a.id, None, true)
        .await
        .unwrap();
    assert_eq!(v.notified_at, Some(published_at));
    assert_eq!(
        f.announcements.get(a.id, true).await.unwrap().notified_at,
        Some(published_at)
    );

    // Published without notify: never notified, even once notify is turned on.
    let quiet = f.create(announcement("Quiet")).await;
    assert_eq!(quiet.notified_at, None);
    f.advance(1_000);
    let v = f
        .announcements
        .replace(&ctx(None), quiet.id, notifying.clone(), None, true)
        .await
        .unwrap();
    assert_eq!(v.notified_at, None);

    // Created published with notify: its creation.
    f.advance(1_000);
    let created_at = TimestampMs(f.now());
    let direct = f.create(notifying.clone()).await;
    assert_eq!(direct.notified_at, Some(created_at));
    // A keyed replay answers the same.
    let keyed = f
        .announcements
        .create(&ctx(Some("k-1")), notifying.clone(), true)
        .await
        .unwrap();
    let replay = f
        .announcements
        .create(&ctx(Some("k-1")), notifying.clone(), true)
        .await
        .unwrap();
    assert!(!replay.created);
    assert_eq!(replay.view.notified_at, keyed.view.notified_at);
    assert!(keyed.view.notified_at.is_some());

    // The list agrees with every get.
    let (views, _) = f
        .announcements
        .list(
            &AnnouncementFilter::default(),
            AnnouncementOrder::Oldest,
            None,
            50,
            true,
        )
        .await
        .unwrap();
    assert_eq!(views.len(), 4);
    for v in &views {
        let one = f.announcements.get(v.id, true).await.unwrap();
        assert_eq!(v.notified_at, one.notified_at, "{}", v.spec.title);
    }
    assert_eq!(views[0].notified_at, Some(published_at));
    assert_eq!(views[1].notified_at, None);

    // Derived from the replicated events, not from this node: another node's publication
    // (written straight into the store) is found too, at its own clock.
    let other = doc_id(77);
    let at = f.now() - 30_000;
    let mut writes = vec![AlertingWrite::InsertDoc(doc_identity(
        77,
        DocType::Announcement,
    ))];
    writes.push(AlertingWrite::InsertDocEvent(doc_event(
        771,
        77,
        at,
        DocChange::Set(draft(notifying.clone()).canonical_json().unwrap()),
    )));
    writes.push(AlertingWrite::InsertDocEvent(doc_event(
        772,
        77,
        at + 5,
        DocChange::Set(notifying.canonical_json().unwrap()),
    )));
    for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
        f.store.apply_alerting(&batch).await.unwrap();
    }
    assert_eq!(
        f.announcements.get(other, true).await.unwrap().notified_at,
        Some(TimestampMs(at + 5))
    );
}

/// A store that counts reads of document events, for the list's cost.
struct CountingEvents {
    inner: Arc<MemoryStore>,
    reads: std::sync::atomic::AtomicUsize,
}

/// The list reads every listed announcement's events in one batched read per page (F32).
#[tokio::test]
async fn the_list_reads_the_events_of_a_page_at_once() {
    let store = Arc::new(MemoryStore::new());
    let f = node(store.clone());
    for i in 0..5 {
        f.create(announcement(&format!("a{i}"))).await;
    }
    let counting = Arc::new(CountingEvents {
        inner: store,
        reads: std::sync::atomic::AtomicUsize::new(0),
    });
    let service = AnnouncementService::new(
        counting.clone(),
        catalog(counting.clone(), f.clock.clone()),
        f.clock.clone(),
        Arc::new(UuidV7Ids),
    );
    let (views, next) = service
        .list(
            &AnnouncementFilter::default(),
            AnnouncementOrder::Newest,
            None,
            3,
            true,
        )
        .await
        .unwrap();
    assert_eq!(views.len(), 3);
    assert!(next.is_some());
    assert_eq!(counting.reads.load(Ordering::SeqCst), 1);
}

#[async_trait::async_trait]
impl AlertingState for CountingEvents {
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
        d: &[ConfigDocId],
    ) -> Result<
        Vec<meshuptime_storage::Loaded<meshuptime_domain::config_doc::ConfigDocEvent>>,
        meshuptime_storage::StorageError,
    > {
        self.reads.fetch_add(1, Ordering::SeqCst);
        self.inner.config_doc_events(d).await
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

/// Writes poke the catalog the service was given: a running catalog takes each change at
/// once, not at its next tick.
#[tokio::test(start_paused = true)]
async fn writes_reach_the_catalog_at_once() {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(SetClock(AtomicI64::new(T0)));
    let catalog = catalog(store.clone(), clock.clone());
    let service = AnnouncementService::new(store, catalog.clone(), clock, Arc::new(UuidV7Ids));
    let cancel = tokio_util::sync::CancellationToken::new();
    let task = tokio::spawn(catalog.clone().run(Duration::from_secs(5), cancel.clone()));
    let mut changes = catalog.generation();
    let next = async |changes: &mut tokio::sync::watch::Receiver<u64>, what: &str| {
        tokio::time::timeout(Duration::from_secs(1), changes.changed())
            .await
            .unwrap_or_else(|_| panic!("{what} did not reach the catalog at once"))
            .unwrap();
    };
    next(&mut changes, "the first load").await;
    let made = service
        .create(&ctx(None), announcement("hello"), false)
        .await
        .unwrap()
        .view;
    next(&mut changes, "a create").await;
    assert_eq!(catalog.announcements().len(), 1);
    service
        .replace(&ctx(None), made.id, announcement("edited"), None, false)
        .await
        .unwrap();
    next(&mut changes, "a replace").await;
    assert_eq!(catalog.announcements()[0].spec.title, "edited");
    service
        .expire(&ctx(None), made.id, None, false)
        .await
        .unwrap();
    next(&mut changes, "an expiry").await;
    service.delete(&ctx(None), made.id, None).await.unwrap();
    next(&mut changes, "a delete").await;
    assert!(catalog.announcements().is_empty());
    cancel.cancel();
    task.await.unwrap();
}
