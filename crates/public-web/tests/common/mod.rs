//! A node's status pages over the memory store: rows written as replication would bring them,
//! the board computed on demand, and the public router over it.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use http_body_util::BodyExt;
use meshuptime_application::{
    Clock, HealthSnapshot, IncidentProjection, MonitorService, ReadinessProvider, StatusBoard,
    StatusCatalog, StatusPageService, UuidV7Ids, WatchedHealth,
};
use meshuptime_domain::config_doc::{ConfigDocEvent, ConfigDocIdentity, DocChange, DocType};
use meshuptime_domain::ids::{
    ConfigDocEventId, ConfigDocId, MonitorId, NodeId, PrincipalId, RevisionId,
};
use meshuptime_domain::mesh::{ReadinessSnapshot, WarmupState};
use meshuptime_domain::monitor::{Author, HealthState, MonitorHealth, MonitorType};
use meshuptime_domain::status::{Component, Section, StatusPageInput, StatusPageSpec};
use meshuptime_domain::time::{RevisionClock, TimestampMs};
use meshuptime_public_web::{PublicSettings, PublicWeb, Renderer};
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{AlertingState, AlertingWrite};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use tokio::sync::watch;
use tower::ServiceExt;
use uuid::Uuid;

pub const T0: i64 = 1_800_000_000_000;
/// The node, the author and the acknowledger in incident rows: never public.
pub const SECRET_NODE: u128 = 0x005E_C2E7_0001;
pub const SECRET_AUTHOR: u128 = 0x005E_C2E7_0002;
pub const SECRET_ACKNOWLEDGER: u128 = 0x005E_C2E7_0003;

pub struct FixedClock(pub AtomicI64);

impl Clock for FixedClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.0.load(Ordering::SeqCst))
    }
}

/// Readiness the tests set.
pub struct Readiness(pub AtomicBool);

impl ReadinessProvider for Readiness {
    fn readiness(&self) -> ReadinessSnapshot {
        let ready = self.0.load(Ordering::SeqCst);
        ReadinessSnapshot {
            ready,
            local_read_ok: ready,
            local_write_ok: ready,
            schema_ok: true,
            warmup: WarmupState::NotRequired,
            shutting_down: false,
        }
    }
}

pub fn doc_id(n: u128) -> ConfigDocId {
    ConfigDocId::from_uuid(Uuid::from_u128(0xD0C0_0000 + n))
}

pub fn monitor_id(n: u128) -> MonitorId {
    MonitorId::from_uuid(Uuid::from_u128(n))
}

/// A page with one section of `components`.
pub fn spec(
    slug: &str,
    public: bool,
    domains: &[&str],
    components: &[(MonitorId, &str)],
) -> StatusPageSpec {
    StatusPageInput {
        slug: slug.into(),
        title: format!("{slug} title"),
        description: String::new(),
        home_url: None,
        public,
        uptime_days: 7,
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

pub struct World {
    pub store: Arc<MemoryStore>,
    pub clock: Arc<FixedClock>,
    pub projection: Arc<IncidentProjection>,
    pub catalog: Arc<StatusCatalog>,
    pub health: watch::Sender<Arc<HealthSnapshot>>,
    pub board: Arc<StatusBoard>,
    pub pages: StatusPageService,
    pub renderer: Arc<Renderer>,
    pub readiness: Arc<Readiness>,
}

impl World {
    pub fn new() -> World {
        let store = Arc::new(MemoryStore::new());
        let clock = Arc::new(FixedClock(AtomicI64::new(T0)));
        let monitors = Arc::new(MonitorService::new(
            store.clone(),
            store.clone(),
            clock.clone(),
            Arc::new(UuidV7Ids),
        ));
        let projection = Arc::new(IncidentProjection::new(store.clone(), clock.clone()));
        let catalog = Arc::new(StatusCatalog::new(store.clone(), clock.clone()));
        let (health, rx) = watch::channel(Arc::new(HealthSnapshot::default()));
        let board = Arc::new(StatusBoard::new(
            catalog,
            rx,
            projection.clone(),
            monitors.clone(),
            clock.clone(),
        ));
        let pages = StatusPageService::new(
            store.clone(),
            monitors,
            board.clone(),
            clock.clone(),
            Arc::new(UuidV7Ids),
        );
        World {
            catalog: board.catalog().clone(),
            store,
            clock,
            projection,
            health,
            board,
            pages,
            renderer: Arc::new(Renderer::new(None).unwrap()),
            readiness: Arc::new(Readiness(AtomicBool::new(true))),
        }
    }

    async fn apply(&self, writes: Vec<AlertingWrite>) {
        for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
            self.store.apply_alerting(&batch).await.unwrap();
        }
    }

    /// Page `n`, created at `T0 + n` (an earlier page owns a contested slug or domain).
    pub async fn page(&self, n: u128, spec: &StatusPageSpec) {
        let at = T0 + i64::try_from(n).unwrap();
        self.apply(vec![
            AlertingWrite::InsertDoc(ConfigDocIdentity {
                doc_id: doc_id(n),
                doc_type: DocType::StatusPage,
                created_at: TimestampMs(at),
                created_by_node: NodeId::from_uuid(Uuid::from_u128(9)),
                created_by: PrincipalId::cli(),
                created_op: None,
            }),
            self.set(n, 1, spec),
        ])
        .await;
    }

    fn set(&self, n: u128, seq: u128, spec: &StatusPageSpec) -> AlertingWrite {
        let at = T0 + i64::try_from(n * 1000 + seq).unwrap();
        AlertingWrite::InsertDocEvent(ConfigDocEvent {
            event_id: ConfigDocEventId::from_uuid(Uuid::from_u128(((0xD0C0_0000 + n) << 16) | seq)),
            doc_id: doc_id(n),
            clock: RevisionClock(at),
            change: DocChange::Set(spec.canonical_json().unwrap()),
            author: Author {
                node_id: NodeId::from_uuid(Uuid::from_u128(9)),
                principal: PrincipalId::cli(),
            },
            created_at: TimestampMs(at),
        })
    }

    /// A new version of page `n`.
    pub async fn edit(&self, n: u128, seq: u128, spec: &StatusPageSpec) {
        self.apply(vec![self.set(n, seq, spec)]).await;
    }

    /// Deletes page `n` (its `seq`th event).
    pub async fn delete(&self, n: u128, seq: u128) {
        let at = T0 + i64::try_from(n * 1000 + seq).unwrap();
        self.apply(vec![AlertingWrite::InsertDocEvent(ConfigDocEvent {
            event_id: ConfigDocEventId::from_uuid(Uuid::from_u128(((0xD0C0_0000 + n) << 16) | seq)),
            doc_id: doc_id(n),
            clock: RevisionClock(at),
            change: DocChange::Deleted,
            author: Author {
                node_id: NodeId::from_uuid(Uuid::from_u128(9)),
                principal: PrincipalId::cli(),
            },
            created_at: TimestampMs(at),
        })])
        .await;
    }

    /// Incidents on `m` whose rows carry what must never be public: an automatic one detected
    /// with a probe reason by a named node (confirmed, so the page shows it), and a manual one
    /// opened, updated and acknowledged by named users.
    pub async fn incidents_with_secrets(&self, m: MonitorId) {
        use meshuptime_domain::ids::{IncidentEventId, IncidentId, UserId};
        use meshuptime_domain::incident::{
            Detected, Impact, IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind,
            Opened, Progress, Update,
        };
        let event = |incident: IncidentId, n: u128, at: i64, change, author: &Author| {
            AlertingWrite::InsertIncidentEvent(IncidentEvent {
                event_id: IncidentEventId::from_uuid(Uuid::from_u128(0xE7E0_0000 + n)),
                incident_id: incident,
                clock: RevisionClock(at),
                change,
                author: author.clone(),
                created_at: TimestampMs(at),
            })
        };
        let node = Author {
            node_id: NodeId::from_uuid(Uuid::from_u128(SECRET_NODE)),
            principal: PrincipalId::system(),
        };
        let user = |n: u128| Author {
            node_id: NodeId::from_uuid(Uuid::from_u128(SECRET_NODE)),
            principal: PrincipalId::for_user(UserId::from_uuid(Uuid::from_u128(n))),
        };
        let auto = IncidentId::from_uuid(Uuid::from_u128(0xA070));
        let manual = IncidentId::from_uuid(Uuid::from_u128(0x3A40));
        let opened = T0 - 3_600_000;
        self.apply(vec![
            AlertingWrite::InsertIncident(IncidentIdentity {
                incident_id: auto,
                kind: IncidentKind::Auto,
                monitor_id: Some(m),
                opened_at: TimestampMs(opened),
                created_by_node: node.node_id,
                created_by: PrincipalId::system(),
                created_op: None,
            }),
            event(
                auto,
                1,
                opened,
                IncidentChange::Detected(Detected {
                    state: "down".into(),
                    reason: "secret_probe_reason".into(),
                }),
                &node,
            ),
            event(auto, 2, opened + 60_000, IncidentChange::Confirmed, &node),
            event(
                auto,
                3,
                opened + 120_000,
                IncidentChange::Acknowledged,
                &user(SECRET_ACKNOWLEDGER),
            ),
            AlertingWrite::InsertIncident(IncidentIdentity {
                incident_id: manual,
                kind: IncidentKind::Manual,
                monitor_id: None,
                opened_at: TimestampMs(opened),
                created_by_node: node.node_id,
                created_by: user(SECRET_AUTHOR).principal,
                created_op: None,
            }),
            event(
                manual,
                4,
                opened,
                IncidentChange::Opened(Opened {
                    title: "Published incident title".into(),
                    impact: Impact::Minor,
                    monitors: vec![m],
                    message: Some("Published first message".into()),
                }),
                &user(SECRET_AUTHOR),
            ),
            event(
                manual,
                5,
                opened + 60_000,
                IncidentChange::Update(Update {
                    status: Progress::Identified,
                    message: "Published update message: we confirmed the reason".into(),
                    impact: None,
                    monitors: None,
                }),
                &user(SECRET_AUTHOR),
            ),
            event(
                manual,
                6,
                opened + 120_000,
                IncidentChange::Acknowledged,
                &user(SECRET_ACKNOWLEDGER),
            ),
        ])
        .await;
    }

    /// Each monitor's health now.
    pub fn health(&self, states: &[(MonitorId, HealthState)]) {
        let at = (self.health.borrow().at_ms + 1).max(self.clock.now().0);
        self.health.send_replace(Arc::new(HealthSnapshot {
            at_ms: at,
            monitors: states
                .iter()
                .map(|(m, state)| {
                    (
                        *m,
                        WatchedHealth {
                            name: "secret monitor name".into(),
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
        }));
    }

    /// What a pass would compute now.
    pub async fn compute(&self) {
        if self.health.borrow().at_ms == 0 {
            self.health(&[]);
        }
        self.catalog.refresh().await.unwrap();
        self.projection.refresh().await.unwrap();
        self.board.recompute().await;
    }

    pub fn router(&self, settings: PublicSettings) -> Router {
        PublicWeb::router(
            settings,
            self.board.clone(),
            self.renderer.clone(),
            self.readiness.clone(),
        )
    }
}

#[derive(Debug)]
pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

impl Resp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// Every header but `date` and `x-request-id`, in order, with the status and the body.
    pub fn comparable(&self) -> (StatusCode, Vec<(String, String)>, Vec<u8>) {
        let mut headers: Vec<(String, String)> = self
            .headers
            .iter()
            .filter(|(n, _)| *n != "date" && *n != "x-request-id")
            .map(|(n, v)| (n.to_string(), v.to_str().unwrap().to_string()))
            .collect();
        headers.sort();
        (self.status, headers, self.body.clone())
    }
}

/// A request to `router`: `host` as `Host` (none when `None`), from `peer`.
pub struct Call<'a> {
    pub method: Method,
    pub host: Option<&'a str>,
    pub path: &'a str,
    pub headers: Vec<(&'a str, &'a str)>,
    pub peer: SocketAddr,
}

impl<'a> Call<'a> {
    pub fn get(host: &'a str, path: &'a str) -> Call<'a> {
        Call {
            method: Method::GET,
            host: Some(host),
            path,
            headers: Vec::new(),
            peer: "203.0.113.9:40000".parse().unwrap(),
        }
    }

    pub fn method(mut self, method: Method) -> Self {
        self.method = method;
        self
    }

    pub fn header(mut self, name: &'a str, value: &'a str) -> Self {
        self.headers.push((name, value));
        self
    }

    pub fn from(mut self, peer: &str) -> Self {
        self.peer = peer.parse().unwrap();
        self
    }

    pub fn no_host(mut self) -> Self {
        self.host = None;
        self
    }

    pub async fn send(self, router: &Router) -> Resp {
        let mut b = Request::builder().method(self.method).uri(self.path);
        if let Some(host) = self.host {
            b = b.header("host", host);
        }
        for (n, v) in &self.headers {
            b = b.header(*n, *v);
        }
        let mut req = b.body(Body::empty()).unwrap();
        req.extensions_mut().insert(ConnectInfo(self.peer));
        let resp = router.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let headers = resp.headers().clone();
        let body = resp
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        Resp {
            status,
            headers,
            body,
        }
    }
}

pub async fn get(router: &Router, host: &str, path: &str) -> Resp {
    Call::get(host, path).send(router).await
}

pub const DEFAULT_HOST: &str = "status.example.com";

pub fn settings(hosts: &[&str], default_page: Option<&str>) -> PublicSettings {
    PublicSettings {
        hosts: hosts.iter().map(ToString::to_string).collect(),
        default_page: default_page.map(str::to_string),
        ..PublicSettings::default()
    }
}

/// A published page `acme` (with a domain), a draft, a slug and a domain whose owner is a draft
/// and whose published claimant lost, and another published page.
pub async fn world() -> World {
    let w = World::new();
    let m = monitor_id(1);
    w.page(
        1,
        &spec("acme", true, &["status.acme.example"], &[(m, "API")]),
    )
    .await;
    w.page(2, &spec("draft", false, &["draft.example"], &[(m, "API")]))
        .await;
    // The draft owns `contested` and `contested.example` (it is older); the published page
    // that also claims them loses both.
    w.page(
        3,
        &spec("contested", false, &["contested.example"], &[(m, "API")]),
    )
    .await;
    w.page(
        4,
        &spec("contested", true, &["contested.example"], &[(m, "API")]),
    )
    .await;
    w.page(5, &spec("other", true, &[], &[(m, "Other API")]))
        .await;
    // A published page, with a domain, deleted.
    w.page(6, &spec("gone", true, &["gone.example"], &[(m, "API")]))
        .await;
    w.delete(6, 2).await;
    w.incidents_with_secrets(m).await;
    w.health(&[(m, meshuptime_domain::monitor::HealthState::Operational)]);
    w.compute().await;
    w
}
