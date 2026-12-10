//! In-process harness: the production router over the in-memory store.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Request, StatusCode};
use futures::future::BoxFuture;
use http_body_util::BodyExt;
use meshuptime_api::{
    AppState, AuthHttpSettings, AuthLimiters, EventStreams, HttpSettings, ReadinessProvider,
    StreamSettings, SystemInfo, router,
};
use meshuptime_application::{
    AnnouncementService, AuditContext, AuthCore, AuthDeps, AuthService, AuthSettings,
    CandidateSource, ChannelService, Clock, EVENT_CLIENT_QUEUE, EVENT_RING_CAPACITY, EventHub,
    HealthSnapshot, IncidentProjection, IncidentService, MeshAdminService, MeshViewProvider,
    MonitorService, NewToken, NewUser, NodeService, NotificationService, Principal, RequestContext,
    SetupService, StatusBoard, StatusCatalog, StatusPageService, SystemClock, UserService,
    UuidV7Ids,
};
use meshuptime_auth::passkey::{PasskeyRp, PasskeySettings};
use meshuptime_auth::token;
use meshuptime_domain::auth::{CredentialKind, CredentialRecord, Profile, Role, Scope};
use meshuptime_domain::ids::{BootId, CredentialId, NodeId, PrincipalId, UserId};
use meshuptime_domain::mesh::{MeshView, ReadinessSnapshot, WarmupState};
use meshuptime_domain::monitor::placement::CandidateView;
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{AuthWrite, UserRepository};
use meshuptime_testkit::VirtualAuthenticator;
use secrecy::ExposeSecret;
use serde_json::Value;
use std::io::Write;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tower::ServiceExt;
use uuid::Uuid;

/// The frontend origin passkeys are bound to in tests (RP id `localhost`).
pub const ORIGIN: &str = "http://localhost";

/// The operator's bootstrap token: a user-defined secret whose credential every test app stores.
pub const TOKEN: &str = "0123456789abcdef0123456789abcdef-test-token";

/// The principal [`TOKEN`] authenticates as.
pub fn bootstrap() -> Principal {
    Principal::Bootstrap {
        credential_id: token::bootstrap_credential_id(TOKEN),
    }
}

/// The bootstrap row `id` holding the hash of `secret`, with the fixed values every node writes
/// for a file token.
pub fn bootstrap_row(id: CredentialId, secret: &str) -> CredentialRecord {
    CredentialRecord {
        credential_id: id,
        user_id: None,
        kind: CredentialKind::Bootstrap,
        name: "bootstrap".into(),
        secret_hash: token::hash(secret),
        scopes: vec![],
        created_at: TimestampMs(0),
        expires_at: None,
        revoked_at: None,
        retires: None,
        created_by_node: NodeId::from_uuid(Uuid::nil()),
        created_by: PrincipalId::bootstrap(),
    }
}

pub struct FakeMesh(pub Mutex<MeshView>);

impl MeshViewProvider for FakeMesh {
    fn mesh_view(&self) -> MeshView {
        self.0.lock().unwrap().clone()
    }
}

/// The candidates `GET /monitors/{id}/schedule` ranks; tests set what the node "sees".
#[derive(Default)]
pub struct FakeCandidates(pub Mutex<CandidateView>, pub std::sync::atomic::AtomicBool);

impl FakeCandidates {
    /// Make the next reads fail, as a candidate source does when storage is unavailable.
    pub fn fail(&self, failing: bool) {
        self.1.store(failing, Ordering::SeqCst);
    }
}

impl CandidateSource for FakeCandidates {
    fn candidates(&self) -> BoxFuture<'_, Result<CandidateView, String>> {
        let view = self.0.lock().unwrap().clone();
        let failing = self.1.load(Ordering::SeqCst);
        Box::pin(async move {
            if failing {
                Err("registrations unreadable".to_string())
            } else {
                Ok(view)
            }
        })
    }
}

pub struct Ready;

impl ReadinessProvider for Ready {
    fn readiness(&self) -> ReadinessSnapshot {
        ReadinessSnapshot {
            ready: true,
            local_read_ok: true,
            local_write_ok: true,
            schema_ok: true,
            warmup: WarmupState::NotRequired,
            shutting_down: false,
        }
    }
}

/// The system clock plus an adjustable offset, so tests can let time pass.
#[derive(Default)]
pub struct ShiftedClock(AtomicI64);

impl Clock for ShiftedClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(SystemClock.now().0 + self.0.load(Ordering::SeqCst))
    }
}

pub struct TestApp {
    pub router: Router,
    pub clock: Arc<ShiftedClock>,
    /// Everything but identity: monitors, nodes, alerting, documents. Failing it fails the
    /// handlers while callers still authenticate.
    pub store: Arc<MemoryStore>,
    /// Users, credentials and the audit log (the auth services' repositories). Kept apart so
    /// that an outage injected into `store` reaches the handler under test instead of
    /// stopping at authentication; fail this one to test the credential checks themselves.
    pub auth_store: Arc<MemoryStore>,
    pub projection: Arc<IncidentProjection>,
    /// The status board (and through it the catalog): tests drive its passes.
    pub board: Arc<StatusBoard>,
    /// The health the board reads: tests publish snapshots into it.
    pub health: watch::Sender<Arc<HealthSnapshot>>,
    pub mesh: Arc<FakeMesh>,
    pub candidates: Arc<FakeCandidates>,
    /// The node's event hub: tests publish into it.
    pub events: Arc<EventHub>,
    /// The node's event streams (closed at shutdown).
    pub streams: Arc<EventStreams>,
    /// The node's status page theme (the HTML preview's renderer).
    pub renderer: Arc<meshuptime_public_web::Renderer>,
    pub node_id: NodeId,
    pub auth: Arc<AuthService>,
    pub users: Arc<UserService>,
    pub cookie_name: &'static str,
    seq: AtomicU32,
}

#[derive(Clone, Debug)]
pub struct AppOptions {
    pub principal_limit: Option<meshuptime_auth::ratelimit::RateLimit>,
    pub cors_origins: Vec<String>,
    pub cookie_secure: bool,
    pub passkeys: bool,
    pub trusted_proxies: Vec<ipnet::IpNet>,
    /// Event stream limits and timings.
    pub streams: StreamSettings,
    /// `status_pages.public_url`'s origin.
    pub public_origin: Option<String>,
}

impl Default for AppOptions {
    fn default() -> Self {
        AppOptions {
            principal_limit: None,
            cors_origins: Vec::new(),
            cookie_secure: true,
            passkeys: true,
            trusted_proxies: Vec::new(),
            streams: StreamSettings::default(),
            public_origin: None,
        }
    }
}

/// Who a request is sent as.
#[derive(Clone, Copy, Debug)]
pub enum As<'a> {
    Anonymous,
    Bearer(&'a str),
    Session {
        cookie: &'a str,
        csrf: Option<&'a str>,
    },
}

/// A signed-in browser session: the `Cookie` header value and its CSRF token.
pub struct Session {
    pub cookie: String,
    pub csrf: String,
    pub user_id: UserId,
}

impl Session {
    pub fn as_(&self) -> As<'_> {
        As::Session {
            cookie: &self.cookie,
            csrf: Some(&self.csrf),
        }
    }
}

#[derive(Clone, Default)]
pub struct Captured(pub Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub struct Resp {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub body: Value,
    pub text: String,
}

impl Resp {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    /// Asserts an RFC 9457 problem with this status and code.
    pub fn assert_problem(&self, status: u16, code: &str) {
        assert_eq!(self.status.as_u16(), status, "{}", self.text);
        assert_eq!(
            self.header("content-type"),
            Some("application/problem+json"),
            "{}",
            self.text
        );
        assert_eq!(self.body["code"], code, "{}", self.text);
        assert_eq!(self.body["type"], format!("urn:meshuptime:problem:{code}"));
    }
}

/// A mesh this node "manages": packages and revocations always succeed.
pub struct FakeMeshAdmin;

#[meshuptime_storage::async_trait]
impl meshuptime_application::MeshAdmin for FakeMeshAdmin {
    async fn create_enrollment(
        &self,
        name: &str,
        _role: meshuptime_domain::membership::MeshRole,
        _ttl: Duration,
        _node_id: Option<NodeId>,
    ) -> Result<meshuptime_application::IssuedPackage, meshuptime_application::MeshAdminError> {
        Ok(meshuptime_application::IssuedPackage {
            package: secrecy::SecretString::from(format!("mupkg1.fake-{name}")),
            enrollment_id: Uuid::from_u128(0xE),
            expires_at: TimestampMs(1_800_000_000_000),
            endpoints: vec!["127.0.0.1:8791".into()],
        })
    }

    async fn revoke(
        &self,
        _node: NodeId,
        _reason: &str,
    ) -> Result<bool, meshuptime_application::MeshAdminError> {
        Ok(true)
    }

    async fn membership(
        &self,
    ) -> Result<meshuptime_application::MembershipView, meshuptime_application::MeshAdminError>
    {
        Ok(meshuptime_application::MembershipView::default())
    }
}

pub fn test_app() -> TestApp {
    test_app_with(AppOptions::default())
}

pub fn test_app_with(options: AppOptions) -> TestApp {
    test_app_with_telemetry(options, None)
}

/// A test app on a node that runs checks (it keeps local history in `dir`).
pub async fn test_app_running_checks(dir: &std::path::Path) -> TestApp {
    let telemetry = meshuptime_telemetry::TelemetryStore::open(&dir.join("observations.db"))
        .await
        .unwrap();
    test_app_with_telemetry(AppOptions::default(), Some(telemetry))
}

fn test_app_with_telemetry(
    options: AppOptions,
    telemetry: Option<meshuptime_telemetry::TelemetryStore>,
) -> TestApp {
    let store = Arc::new(MemoryStore::new());
    let node_id = NodeId::from_uuid(Uuid::from_u128(0xA));
    let mesh = Arc::new(FakeMesh(Mutex::new(MeshView {
        local_node: node_id,
        local_isolated: false,
        peers: vec![],
        transport: None,
    })));
    let monitors = Arc::new(MonitorService::new(
        store.clone(),
        store.clone(),
        Arc::new(SystemClock),
        Arc::new(UuidV7Ids),
    ));
    let nodes = Arc::new(NodeService::new(store.clone(), mesh.clone()));
    let passkeys = options.passkeys.then(|| {
        PasskeyRp::new(&PasskeySettings {
            rp_id: "localhost".into(),
            rp_name: "meshuptime".into(),
            origins: vec![url::Url::parse(ORIGIN).unwrap()],
            allow_subdomains: false,
        })
        .unwrap()
    });
    let clock = Arc::new(ShiftedClock::default());
    let auth_store = Arc::new(MemoryStore::new());
    let core = Arc::new(AuthCore::new(AuthDeps {
        users: auth_store.clone(),
        audit: auth_store.clone(),
        clock: clock.clone(),
        node_id,
        settings: AuthSettings::default(),
        passkeys,
    }));
    // The credential of the operator's file token, as provisioning stores it. This constructor
    // is synchronous and runs inside the tests' runtimes, and the store yields to its runtime,
    // so the write runs on a thread of its own.
    let seeded = auth_store.clone();
    std::thread::spawn(move || {
        let row = bootstrap_row(token::bootstrap_credential_id(TOKEN), TOKEN);
        futures::executor::block_on(seeded.apply(&[AuthWrite::InsertCredential(row)]))
    })
    .join()
    .unwrap()
    .unwrap();
    let auth = Arc::new(AuthService::new(core.clone()));
    let users = Arc::new(UserService::new(core.clone()));
    let setup = Arc::new(SetupService::new(core));
    let auth_http = Arc::new(AuthHttpSettings {
        cookie_secure: options.cookie_secure,
        session_ttl: Duration::from_secs(168 * 3600),
        trusted_proxies: options.trusted_proxies.clone(),
    });
    let cookie_name = auth_http.cookie_name();
    let candidates = Arc::new(FakeCandidates::default());
    let monitoring = Arc::new(
        meshuptime_application::MonitoringService::new(
            monitors.clone(),
            store.clone(),
            telemetry,
            meshuptime_application::liveness_from_mesh(mesh.clone()),
            meshuptime_application::no_maintenance(),
            Arc::new(SystemClock),
            node_id,
        )
        .with_schedule(candidates.clone(), store.clone()),
    );
    let projection = Arc::new(IncidentProjection::new(store.clone(), clock.clone()));
    let (health, health_rx) = watch::channel(Arc::new(HealthSnapshot::default()));
    let catalog = Arc::new(StatusCatalog::new(store.clone(), clock.clone()));
    let board = Arc::new(StatusBoard::new(
        catalog.clone(),
        health_rx,
        projection.clone(),
        monitors.clone(),
        clock.clone(),
    ));
    let events = Arc::new(EventHub::new(
        BootId::from_uuid(Uuid::from_u128(0xB007)),
        EVENT_RING_CAPACITY,
        EVENT_CLIENT_QUEUE,
    ));
    let streams = Arc::new(EventStreams::new(options.streams.clone()));
    let renderer = Arc::new(meshuptime_public_web::Renderer::new(None).unwrap());
    let state = AppState {
        incidents: Arc::new(IncidentService::new(
            store.clone(),
            projection.clone(),
            monitors.clone(),
            clock.clone(),
            Arc::new(UuidV7Ids),
        )),
        channels: Arc::new(ChannelService::new(
            store.clone(),
            clock.clone(),
            Arc::new(UuidV7Ids),
        )),
        notifications: Arc::new(NotificationService::new(
            store.clone(),
            clock.clone(),
            Arc::new(UuidV7Ids),
        )),
        status_pages: Arc::new(
            StatusPageService::new(
                store.clone(),
                monitors.clone(),
                board.clone(),
                clock.clone(),
                Arc::new(UuidV7Ids),
            )
            .with_public_origin(options.public_origin.clone()),
        ),
        renderer: renderer.clone(),
        announcements: Arc::new(AnnouncementService::new(
            store.clone(),
            catalog,
            clock.clone(),
            Arc::new(UuidV7Ids),
        )),
        clock: clock.clone(),
        monitors,
        monitoring,
        nodes,
        mesh: mesh.clone(),
        mesh_admin: Arc::new(MeshAdminService::new(
            Some(Arc::new(FakeMeshAdmin)),
            clock.clone(),
            AuthSettings::default().recent_auth,
        )),
        readiness: Arc::new(Ready),
        system: Arc::new(SystemInfo {
            cluster_id: None,
            app_version: "0.1.0".into(),
            git_sha: "abc1234".into(),
            schema_version: 1,
            corrosion_pin: "v1.0.0".into(),
            started_at: TimestampMs(1_700_000_000_000),
            node_name: "node-a".into(),
            region: "eu-west".into(),
            mesh_mode: "standalone".into(),
        }),
        auth: auth.clone(),
        users: users.clone(),
        setup,
        auth_http,
        limiters: Arc::new(AuthLimiters::default().with_principal_limit(options.principal_limit)),
        events: events.clone(),
        streams: streams.clone(),
        node_id,
        settings: HttpSettings {
            body_limit_bytes: 65_536,
            monitor_body_limit_bytes: 16_384,
            request_timeout: Duration::from_secs(5),
            max_concurrency: 64,
            cors_allowed_origins: options.cors_origins,
        },
        docs_enabled: false,
    };
    TestApp {
        router: router(state),
        clock,
        store,
        auth_store,
        projection,
        board,
        health,
        mesh,
        candidates,
        events,
        streams,
        renderer,
        node_id,
        auth,
        users,
        cookie_name,
        seq: AtomicU32::new(0),
    }
}

impl TestApp {
    /// What the status board computes in production: the catalog and the projection read, and
    /// one pass, with the published health (an empty snapshot at this node's time when none
    /// was published).
    pub async fn compute_status_pages(&self) {
        if self.health.borrow().at_ms == 0 {
            self.health.send_replace(Arc::new(HealthSnapshot {
                at_ms: self.clock.now().0,
                monitors: Default::default(),
            }));
        }
        self.board.catalog().refresh().await.unwrap();
        self.projection.refresh().await.unwrap();
        self.board.recompute().await;
    }

    /// The theme version the HTML preview links its assets under.
    pub fn theme_version(&self) -> String {
        self.renderer.version().to_string()
    }

    /// Lets `by` pass for the authentication services.
    pub fn advance(&self, by: Duration) {
        self.clock
            .0
            .fetch_add(by.as_millis() as i64, Ordering::SeqCst);
    }

    /// A request sent as `who`; `body` is sent as JSON.
    pub async fn call_as(
        &self,
        who: As<'_>,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Resp {
        self.send(request_as(who, method, uri, headers, body)).await
    }

    fn next_name(&self) -> String {
        format!("user{}", self.seq.fetch_add(1, Ordering::SeqCst))
    }

    /// Creates a user with `role` (as bootstrap), enrolls a passkey and returns the session.
    pub async fn session_for(&self, role: Role) -> Session {
        let (session, _) = self.session_with_authenticator(role).await;
        session
    }

    pub async fn session_with_authenticator(&self, role: Role) -> (Session, VirtualAuthenticator) {
        let created = self
            .users
            .create_user(
                &bootstrap(),
                NewUser {
                    username: self.next_name(),
                    role,
                    profile: Profile::default(),
                },
                &RequestContext {
                    principal: PrincipalId::bootstrap(),
                    node_id: self.node_id,
                    idempotency_key: None,
                    method: "POST",
                    route: "/api/v1/users",
                },
                &AuditContext::default(),
            )
            .await
            .unwrap();
        let token = created.enrollment.unwrap().token;
        let start = self
            .auth
            .start_enrollment(token.expose_secret(), Instant::now())
            .await
            .unwrap();
        let mut va = VirtualAuthenticator::new();
        let response = va.register(&start.options, ORIGIN).unwrap();
        let issued = self
            .auth
            .finish_enrollment(
                &start.ceremony_id,
                &response,
                "key",
                &AuditContext::default(),
                Instant::now(),
            )
            .await
            .unwrap();
        let session = Session {
            cookie: format!("{}={}", self.cookie_name, issued.token.expose_secret()),
            csrf: issued.csrf_token,
            user_id: created.user.id,
        };
        (session, va)
    }

    /// Another session for the user holding `va`'s passkey (a second device or browser).
    pub async fn sign_in_again(&self, va: &mut VirtualAuthenticator) -> Session {
        let start = self.auth.start_login(Instant::now()).unwrap();
        let assertion = va.authenticate(&start.options, ORIGIN).unwrap();
        let issued = self
            .auth
            .finish_login(
                &start.ceremony_id,
                &assertion,
                &AuditContext::default(),
                Instant::now(),
            )
            .await
            .unwrap();
        Session {
            cookie: format!("{}={}", self.cookie_name, issued.token.expose_secret()),
            csrf: issued.csrf_token,
            user_id: issued.principal.user().unwrap().user_id,
        }
    }

    /// A fresh user with `role` and their enrollment token (no passkey yet).
    pub async fn new_enrollment(&self, role: Role) -> (UserId, String) {
        let created = self
            .users
            .create_user(
                &bootstrap(),
                NewUser {
                    username: self.next_name(),
                    role,
                    profile: Profile::default(),
                },
                &RequestContext {
                    principal: PrincipalId::bootstrap(),
                    node_id: self.node_id,
                    idempotency_key: None,
                    method: "POST",
                    route: "/api/v1/users",
                },
                &AuditContext::default(),
            )
            .await
            .unwrap();
        let token = created
            .enrollment
            .unwrap()
            .token
            .expose_secret()
            .to_string();
        (created.user.id, token)
    }

    /// A JSON POST without credentials from `ip` (as the client address).
    pub async fn post_from(&self, ip: &str, uri: &str, body: Value) -> Resp {
        let mut req = Request::post(uri)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let addr: std::net::SocketAddr = format!("{ip}:40000").parse().unwrap();
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(addr));
        self.send(req).await
    }

    /// An empty POST without credentials from the IPv6 address `ip`.
    pub async fn post_from_v6(&self, ip: &str, uri: &str) -> Resp {
        let mut req = Request::post(uri).body(Body::empty()).unwrap();
        let addr = std::net::SocketAddr::new(ip.parse().unwrap(), 40000);
        req.extensions_mut()
            .insert(axum::extract::ConnectInfo(addr));
        self.send(req).await
    }

    /// An API token with `scopes` for a fresh user with `role`.
    pub async fn token_with(&self, role: Role, scopes: &[Scope]) -> String {
        let created = self
            .users
            .create_user(
                &bootstrap(),
                NewUser {
                    username: self.next_name(),
                    role,
                    profile: Profile::default(),
                },
                &RequestContext {
                    principal: PrincipalId::bootstrap(),
                    node_id: self.node_id,
                    idempotency_key: None,
                    method: "POST",
                    route: "/api/v1/users",
                },
                &AuditContext::default(),
            )
            .await
            .unwrap();
        let token = created.enrollment.unwrap().token;
        let start = self
            .auth
            .start_enrollment(token.expose_secret(), Instant::now())
            .await
            .unwrap();
        let mut va = VirtualAuthenticator::new();
        let response = va.register(&start.options, ORIGIN).unwrap();
        let issued = self
            .auth
            .finish_enrollment(
                &start.ceremony_id,
                &response,
                "key",
                &AuditContext::default(),
                Instant::now(),
            )
            .await
            .unwrap();
        let (_, secret) = self
            .auth
            .create_token(
                issued.principal.user().unwrap(),
                NewToken {
                    name: "test".into(),
                    scopes: scopes.to_vec(),
                    expires_in_days: None,
                },
                &AuditContext::default(),
            )
            .await
            .unwrap();
        secret.expose_secret().to_string()
    }

    /// A cluster token (no owner) with exactly `scopes`, inserted straight into the store.
    pub async fn cluster_token_with(&self, scopes: &[Scope]) -> String {
        let id = CredentialId::from_uuid(Uuid::now_v7());
        let issued = token::issue(CredentialKind::ClusterToken, id);
        let record = CredentialRecord {
            credential_id: id,
            user_id: None,
            kind: CredentialKind::ClusterToken,
            name: "cluster".into(),
            secret_hash: issued.hash,
            scopes: scopes.to_vec(),
            created_at: TimestampMs(1_700_000_000_000),
            expires_at: None,
            revoked_at: None,
            retires: None,
            created_by_node: self.node_id,
            created_by: PrincipalId::bootstrap(),
        };
        self.auth_store
            .apply(&[AuthWrite::InsertCredential(record)])
            .await
            .unwrap();
        issued.plaintext.expose_secret().to_string()
    }

    /// A generated bootstrap token (`mub_…`), inserted straight into the store: its id and
    /// plaintext.
    pub async fn generated_bootstrap(&self) -> (CredentialId, String) {
        let id = CredentialId::from_uuid(Uuid::now_v7());
        let issued = token::issue(CredentialKind::Bootstrap, id);
        let secret = issued.plaintext.expose_secret().to_string();
        self.auth_store
            .apply(&[AuthWrite::InsertCredential(bootstrap_row(id, &secret))])
            .await
            .unwrap();
        (id, secret)
    }

    /// Marks bootstrap credential `id` revoked.
    pub async fn revoke_bootstrap(&self, id: CredentialId) {
        self.auth_store
            .apply(&[AuthWrite::RevokeCredential {
                id,
                at: TimestampMs(1_700_000_000_000),
            }])
            .await
            .unwrap();
    }

    /// An authenticated request; `body` is sent as JSON.
    pub async fn call(
        &self,
        method: &str,
        uri: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Resp {
        let mut b = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {TOKEN}"));
        for (k, v) in headers {
            b = b.header(*k, HeaderValue::from_bytes(v.as_bytes()).unwrap());
        }
        let req = match body {
            Some(v) => b
                .header("content-type", "application/json")
                .body(Body::from(v.to_string())),
            None => b.body(Body::empty()),
        };
        self.send(req.unwrap()).await
    }

    /// The response as it starts: its body is not read.
    pub async fn respond(&self, req: Request<Body>) -> axum::response::Response {
        self.router.clone().oneshot(req).await.unwrap()
    }

    pub async fn send(&self, req: Request<Body>) -> Resp {
        let resp = self.respond(req).await;
        let status = resp.status();
        let headers = resp.headers().clone();
        if headers
            .get("content-type")
            .is_some_and(|ct| ct == "text/event-stream")
        {
            // An event stream does not end by itself: keep its head, drop the stream.
            return Resp {
                status,
                headers,
                body: Value::Null,
                text: String::new(),
            };
        }
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let text = String::from_utf8_lossy(&bytes).to_string();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        Resp {
            status,
            headers,
            body,
            text,
        }
    }

    pub async fn create(&self, body: Value) -> Value {
        let r = self.call("POST", "/api/v1/monitors", &[], Some(body)).await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
        r.body
    }
}

/// A request sent as `who`; `body` is sent as JSON.
pub fn request_as(
    who: As<'_>,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Request<Body> {
    let mut b = Request::builder().method(method).uri(uri);
    match who {
        As::Anonymous => {}
        As::Bearer(token) => b = b.header("authorization", format!("Bearer {token}")),
        As::Session { cookie, csrf } => {
            b = b.header("cookie", cookie);
            if let Some(csrf) = csrf {
                b = b.header("x-csrf-token", csrf);
            }
        }
    }
    for (k, v) in headers {
        b = b.header(*k, HeaderValue::from_bytes(v.as_bytes()).unwrap());
    }
    match body {
        Some(v) => b
            .header("content-type", "application/json")
            .body(Body::from(v.to_string())),
        None => b.body(Body::empty()),
    }
    .unwrap()
}

pub fn monitor(name: &str) -> Value {
    serde_json::json!({
        "name": name,
        "check": {"type": "http", "url": "https://example.com/health"},
        "interval_seconds": 60,
        "timeout_ms": 5000
    })
}

/// A status page with something of every public kind, computed by the board: what preview
/// and leak tests read.
pub struct StatusWorld {
    pub page: String,
    /// The monitors' ids, names and target: never public.
    pub monitors: Vec<String>,
    pub monitor_names: Vec<&'static str>,
    pub target: &'static str,
    /// Never public either: the probing node, its region and message, a detection reason.
    pub secret_node: NodeId,
    pub secrets: Vec<&'static str>,
    /// What an operator published, and the display names: all public.
    pub published: Vec<&'static str>,
}

/// Two monitors (one down, with a probe that names its node, region and message), a page
/// showing them under display names, with uptime; a manual incident with an update, an
/// acknowledgement and a resolution note on another; an automatic incident detected with a
/// reason, confirmed and resolved yesterday; maintenance in progress and upcoming; an
/// announcement. The board has computed it.
pub async fn status_world(app: &TestApp) -> StatusWorld {
    use meshuptime_domain::ids::{IncidentEventId, IncidentId, MonitorId, RevisionId};
    use meshuptime_domain::incident::{
        Detected, IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind, Resolution,
        ResolvedBy,
    };
    use meshuptime_domain::monitor::{
        Author, HealthState, MonitorHealth, MonitorType, ProbeAssessment, ProbeVerdict,
    };
    use meshuptime_domain::time::RevisionClock;
    use meshuptime_storage::{AlertingState, AlertingWrite};
    use serde_json::json;

    let target = "https://secret-target.internal.example/health";
    let monitor_names = vec!["secret-name-api", "secret-name-web"];
    let mut monitors = Vec::new();
    for name in &monitor_names {
        let mut body = monitor(name);
        body["check"]["url"] = json!(target);
        monitors.push(app.create(body).await["id"].as_str().unwrap().to_string());
    }
    let page = app
        .call(
            "POST",
            "/api/v1/status-pages",
            &[],
            Some(json!({
                "slug": "acme", "title": "Acme status", "description": "How Acme is doing",
                "home_url": "https://acme.example/", "public": true, "uptime_days": 7,
                "sections": [
                    {"name": "Public core", "components": [{"monitor_id": monitors[0], "name": "Public API"}]},
                    {"name": "Public edge", "components": [{"monitor_id": monitors[1], "name": "Public Web"}]}
                ]
            })),
        )
        .await;
    assert_eq!(page.status, StatusCode::CREATED, "{}", page.text);
    let page = page.body["id"].as_str().unwrap().to_string();
    let now = app.clock.now().0;
    const HOUR: i64 = 3_600_000;

    // A manual incident, updated and acknowledged; another resolved with a note.
    let opened = app
        .call(
            "POST",
            "/api/v1/incidents",
            &[],
            Some(json!({"title": "Published incident", "impact": "major",
                "monitors": [monitors[0]], "message": "Published first message"})),
        )
        .await;
    assert_eq!(opened.status, StatusCode::CREATED, "{}", opened.text);
    let incident = opened.body["id"].as_str().unwrap().to_string();
    let r = app
        .call(
            "POST",
            &format!("/api/v1/incidents/{incident}/updates"),
            &[],
            Some(json!({"progress": "identified", "message": "Published update"})),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.text);
    let r = app
        .call(
            "POST",
            &format!("/api/v1/incidents/{incident}/acknowledge"),
            &[],
            None,
        )
        .await;
    assert!(r.status.is_success(), "{}", r.text);
    let closed = app
        .call(
            "POST",
            "/api/v1/incidents",
            &[],
            Some(json!({"title": "Published old incident", "impact": "minor",
                "monitors": [monitors[1]]})),
        )
        .await;
    let closed = closed.body["id"].as_str().unwrap().to_string();
    let r = app
        .call(
            "POST",
            &format!("/api/v1/incidents/{closed}/resolve"),
            &[],
            Some(json!({"message": "Published resolution"})),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.text);

    // Maintenance in progress and upcoming.
    let at = |ms: i64| TimestampMs(ms).to_rfc3339();
    for (title, starts, ends) in [
        ("Published window now", now - HOUR, now + HOUR),
        ("Published window soon", now + 24 * HOUR, now + 25 * HOUR),
    ] {
        let r = app
            .call(
                "POST",
                "/api/v1/maintenance",
                &[],
                Some(json!({"title": title, "monitors": [monitors[1]],
                    "starts_at": at(starts), "ends_at": at(ends), "message": "Published window note"})),
            )
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    }

    // An automatic incident another node detected, confirmed and resolved yesterday.
    let secret_node = NodeId::from_uuid(Uuid::from_u128(0x5EC2E7));
    let id = IncidentId::from_uuid(Uuid::from_u128(0xA070));
    let author = Author {
        node_id: secret_node,
        principal: PrincipalId::system(),
    };
    let opened_at = now - 26 * HOUR;
    let event = |n: u128, at: i64, change: IncidentChange| IncidentEvent {
        event_id: IncidentEventId::from_uuid(Uuid::from_u128(0xA0700 + n)),
        incident_id: id,
        clock: RevisionClock(at),
        change,
        author: author.clone(),
        created_at: TimestampMs(at),
    };
    let rows = vec![
        AlertingWrite::InsertIncident(IncidentIdentity {
            incident_id: id,
            kind: IncidentKind::Auto,
            monitor_id: Some(MonitorId::from_uuid(Uuid::parse_str(&monitors[1]).unwrap())),
            opened_at: TimestampMs(opened_at),
            created_by_node: secret_node,
            created_by: PrincipalId::system(),
            created_op: None,
        }),
        AlertingWrite::InsertIncidentEvent(event(
            1,
            opened_at,
            IncidentChange::Detected(Detected {
                state: "down".into(),
                reason: "secret_detect_reason".into(),
            }),
        )),
        AlertingWrite::InsertIncidentEvent(event(2, opened_at + 60_000, IncidentChange::Confirmed)),
        AlertingWrite::InsertIncidentEvent(event(
            3,
            opened_at + HOUR,
            IncidentChange::Resolved(Resolution {
                by: ResolvedBy::Auto,
                message: None,
            }),
        )),
    ];
    for batch in meshuptime_storage::pack_alerting(rows).unwrap() {
        app.store.apply_alerting(&batch).await.unwrap();
    }

    let r = app
        .call(
            "POST",
            "/api/v1/announcements",
            &[],
            Some(
                json!({"title": "Published notice", "body": "Published notice body",
                "severity": "warning", "pages": "all", "published": true}),
            ),
        )
        .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    // Never on this page: a draft, and one for another page (whose names are its own).
    let other = app
        .call(
            "POST",
            "/api/v1/status-pages",
            &[],
            Some(
                json!({"slug": "other", "title": "Other page title", "public": true,
                "sections": [{"name": "Other section", "components":
                    [{"monitor_id": monitors[0], "name": "Other component"}]}]}),
            ),
        )
        .await;
    assert_eq!(other.status, StatusCode::CREATED, "{}", other.text);
    for notice in [
        json!({"title": "Draft notice title", "body": "Draft notice body", "severity": "critical",
            "pages": "all", "published": false}),
        json!({"title": "Other page notice", "body": "Other page notice body", "severity": "critical",
            "pages": [other.body["id"]], "published": true}),
    ] {
        let r = app
            .call("POST", "/api/v1/announcements", &[], Some(notice))
            .await;
        assert_eq!(r.status, StatusCode::CREATED, "{}", r.text);
    }

    // The health the watcher would publish: the first monitor down, seen by a secret node.
    let watched = |id: &str, name: &str, state| {
        (
            MonitorId::from_uuid(Uuid::parse_str(id).unwrap()),
            meshuptime_application::WatchedHealth {
                name: name.to_string(),
                monitor_type: MonitorType::Http,
                revision_id: RevisionId::from_uuid(Uuid::from_u128(0x5E)),
                health: MonitorHealth {
                    state,
                    reason: None,
                    counted: 1,
                    failing: 1,
                    probes: vec![ProbeAssessment {
                        node_id: secret_node,
                        region: "secret-region".into(),
                        verdict: ProbeVerdict::Down,
                        observed_at_ms: now,
                        latency_ms: Some(17),
                        message: "secret probe message".into(),
                        excluded: None,
                    }],
                    last_run: None,
                },
                operational_since_ms: None,
                down_since_ms: Some(now),
            },
        )
    };
    app.health.send_replace(Arc::new(HealthSnapshot {
        at_ms: now,
        monitors: [
            watched(&monitors[0], monitor_names[0], HealthState::Down),
            // Its window is in progress, as the watcher would see it.
            watched(&monitors[1], monitor_names[1], HealthState::Maintenance),
        ]
        .into_iter()
        .collect(),
    }));
    app.compute_status_pages().await;
    StatusWorld {
        page,
        monitors,
        monitor_names,
        target,
        secret_node,
        secrets: vec![
            "secret-target",
            "secret-region",
            "secret probe message",
            "secret_detect_reason",
            "bootstrap-admin",
            "system",
            "Draft notice",
            "Other page",
            "Other section",
            "Other component",
        ],
        published: vec![
            "Acme status",
            "How Acme is doing",
            "Public core",
            "Public edge",
            "Public API",
            "Public Web",
            "Published incident",
            "Published first message",
            "Published update",
            "Published old incident",
            "Published resolution",
            "Published window now",
            "Published window soon",
            "Published window note",
            "Published notice",
            "Published notice body",
            "Public Web outage",
        ],
    }
}
