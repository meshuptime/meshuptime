//! `meshuptime serve`: build every component from the configuration and run it.
//!
//! Startup (ADR-0014): the status page theme (on every node: the admin API's HTML preview uses
//! it; a theme that does not load stops startup) → identity → secrets → Corrosion client and
//! store → services → mesh runtime → compaction → incidents and notifications → the event hub
//! and its sources → the status catalog and board → listeners (the public status page listener
//! only with `status_pages.enabled`) → bootstrap provisioner. On shutdown (design D25):
//! incidents and notifications stop (ADR-0019), then readiness off and the `stopping`
//! heartbeat (mesh shutdown) while the API still answers (the public `/_readyz` turns 503),
//! then open event streams end with `event: end` (ADR-0020), then both listeners drain their
//! in-flight requests together within `http.shutdown_grace_ms`, then stop the background tasks
//! (the event sources, the catalog and the board among them).

use crate::alerting::{Alerting, AlertingDeps, Delivery, Notifiers};
use crate::bootstrap::{
    ProvisionerDeps, founder_status, log_generated, record_settled, spawn_provisioner,
};
use anyhow::{Context, Result};
use axum::serve::ListenerExt;
use corrosion_client::{ClientConfig, CorrosionClient, RetryPolicy};
use meshuptime_api::{
    AppState, AuthHttpSettings, AuthLimiters, EventStreams, HttpSettings, ReadinessProvider,
    StreamSettings, SystemInfo, metrics_router, router,
};
use meshuptime_application::{
    AuthCompactor, AuthCore, AuthDeps, AuthService, AuthSettings, CATALOG_POLL, Clock,
    EVENT_CLIENT_QUEUE, EVENT_RING_CAPACITY, EventHub, MESH_POLL, MeshAdminService, MonitorService,
    NodeService, SetupService, StatusBoard, StatusCatalog, SystemClock, UserService, UuidV7Ids,
    health_source, incident_source, mesh_source, spawn_auth_compaction, spawn_compaction,
};
use meshuptime_auth::passkey::{PasskeyRp, PasskeySettings};
use meshuptime_auth::ratelimit::RateLimit;
use meshuptime_config::{Config, MeshMode, StatusPagesConfig, StreamsConfig, read_secret_file};
use meshuptime_domain::ids::{ActorId, NodeId};
use meshuptime_domain::mesh::ReadinessSnapshot;
use meshuptime_domain::monitor::{CompactionPolicy, MonitorType};
use meshuptime_domain::node::{NodeRegistration, NodeRole};
use meshuptime_mesh::{
    MeshDeps, MeshHandle, MeshRuntime, MeshSettings, ProbeIntervals, load_or_create_identity,
};
use meshuptime_observability::{Metrics, record_build_info, spawn_process_metrics};
use meshuptime_orchestrator::state::MeshPaths;
use meshuptime_public_web::{PublicSettings, PublicWeb, RENDER_CACHE_BYTES, Renderer};
use meshuptime_storage_corrosion::CorrosionStore;
use meshuptime_storage_corrosion::schema::SCHEMA_VERSION;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// The Corrosion release this build is tested against.
pub const CORROSION_PIN: &str = "v1.0.0";
const COMPACTION_EVERY: Duration = Duration::from_secs(3600);
const PROCESS_METRICS_EVERY: Duration = Duration::from_secs(15);
const CORROSION_TOKEN_MIN_BYTES: usize = 16;

/// Source revision embedded by the image build; shared by the offline smoke check and the API.
pub fn git_sha() -> &'static str {
    option_env!("MESHUPTIME_GIT_SHA").unwrap_or("unknown")
}

/// `/readyz` answers from the mesh runtime's readiness.
struct MeshReadiness(MeshHandle);

impl ReadinessProvider for MeshReadiness {
    fn readiness(&self) -> ReadinessSnapshot {
        self.0.readiness()
    }
}

/// A started server.
pub struct Running {
    pub api_addr: SocketAddr,
    pub metrics_addr: Option<SocketAddr>,
    /// The public status page listener, when `status_pages.enabled`.
    pub public_addr: Option<SocketAddr>,
    pub mesh: MeshHandle,
    /// Managed mode: the mesh controller and its listeners.
    pub managed: Option<crate::orchestration::Managed>,
    done: JoinHandle<Result<()>>,
}

impl Running {
    /// Wait until the graceful shutdown triggered by the `shutdown` token has completed.
    pub async fn wait(self) -> Result<()> {
        self.done.await.context("the server task panicked")?
    }
}

pub(crate) fn client_config(config: &Config) -> Result<ClientConfig> {
    let mut c = ClientConfig::new(config.corrosion.api_url.clone());
    c.bearer_token = config
        .corrosion
        .bearer_token_file
        .as_deref()
        .map(|path| read_secret_file(path, CORROSION_TOKEN_MIN_BYTES))
        .transpose()
        .context("reading the Corrosion token")?;
    c.endpoint_name.clone_from(&config.corrosion.endpoint_name);
    c.connect_timeout = Duration::from_millis(config.corrosion.connect_timeout_ms);
    c.query_timeout = Duration::from_millis(config.corrosion.query_timeout_ms);
    c.write_timeout = Duration::from_millis(config.corrosion.write_timeout_ms);
    c.retry = RetryPolicy {
        max_attempts: config.corrosion.max_attempts,
        ..RetryPolicy::default()
    };
    Ok(c)
}

/// The public listener's settings from `[status_pages]`.
fn public_settings(c: &StatusPagesConfig) -> PublicSettings {
    PublicSettings {
        hosts: c.hosts.clone(),
        default_page: c.default_page().map(str::to_string),
        public_origin: c.public_origin(),
        live: meshuptime_public_web::LiveSettings {
            enabled: c.live.enabled,
            max_streams: c.live.max_streams as usize,
            per_address: c.live.per_address as usize,
            lifetime: Duration::from_secs(c.live.lifetime_secs.into()),
            keepalive: Duration::from_secs(c.live.keepalive_secs.into()),
        },
        trusted_proxies: c.trusted_proxies.clone(),
        max_concurrency: c.max_concurrency as usize,
        request_timeout: Duration::from_millis(c.request_timeout_ms),
        max_age_secs: c.max_age_secs,
        feed_max_age_secs: c.feed_max_age_secs,
        domain_check: RateLimit {
            per_minute: c.domain_check.per_minute,
            burst: c.domain_check.burst,
        },
        stale_while_revalidate_secs: c.stale_while_revalidate_secs,
        stale_if_error_secs: c.stale_if_error_secs,
        rate_limit: RateLimit {
            per_minute: c.rate_limit.per_minute,
            burst: c.rate_limit.burst,
        },
        render_cache_bytes: RENDER_CACHE_BYTES,
    }
}

fn stream_settings(streams: &StreamsConfig) -> StreamSettings {
    let secs = |s: u32| Duration::from_secs(u64::from(s));
    StreamSettings {
        max_streams: streams.max_streams as usize,
        per_principal: streams.per_principal() as usize,
        lifetime: secs(streams.lifetime_secs),
        keepalive: secs(streams.keepalive_secs),
        recheck: secs(streams.recheck_secs),
    }
}

/// On Linux, the kernel drops an API connection whose peer has left data unacknowledged, or
/// has not read what was sent to it (a zero window), for 60 s (`TCP_USER_TIMEOUT`, Linux 5.11
/// or later for the zero window). Without it a client that stops reading an event stream keeps
/// the stream's slot until its connection dies: the stream is no longer polled once the
/// socket's buffers are full, so neither its lifetime nor its re-check ends it. Elsewhere the
/// operating system's own timeouts apply.
fn drop_stalled(tcp: &mut TcpStream) {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        const STALLED: Duration = Duration::from_secs(60);
        if let Err(error) = socket2::SockRef::from(&*tcp).set_tcp_user_timeout(Some(STALLED)) {
            tracing::debug!(%error, "could not set TCP_USER_TIMEOUT on an API connection");
        }
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let _ = tcp;
}

/// How often expired credentials, erased users' events and old audit entries are removed.
const AUTH_COMPACTION_EVERY: Duration = Duration::from_secs(3600);

fn hours(h: u32) -> Duration {
    Duration::from_secs(u64::from(h) * 3600)
}

fn auth_settings(config: &Config) -> AuthSettings {
    AuthSettings {
        session_ttl: hours(config.auth.session.ttl_hours),
        enrollment_ttl: hours(config.auth.enrollment_ttl_hours),
        audit_retention: hours(config.auth.audit_retention_days * 24),
        recent_auth: Duration::from_secs(u64::from(config.auth.session.recent_auth_minutes) * 60),
    }
}

/// User administration for the `meshuptime users` CLI: the node's identity (created if absent)
/// and a `UserService` over the local Corrosion agent. The CLI acts as principal `cli`.
pub fn user_admin(config: &Config) -> Result<(UserService, NodeId)> {
    let (_, users, node_id) = auth_admin(config)?;
    Ok((users, node_id))
}

/// Both auth services for the `meshuptime users` and `tokens` CLIs, over the local Corrosion
/// agent; the CLI acts as principal `cli`.
pub fn auth_admin(config: &Config) -> Result<(AuthService, UserService, NodeId)> {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let identity = load_or_create_identity(&config.node.data_dir, config.node.id, clock.as_ref())
        .context("loading the node identity")?;
    // On an orchestrated node the agent is the managed one, not the configured address.
    let mut config = config.clone();
    crate::orchestration::point_at_managed_agent(&mut config);
    let client =
        CorrosionClient::new(client_config(&config)?).context("building the Corrosion client")?;
    let store = Arc::new(CorrosionStore::new(client));
    let core = Arc::new(AuthCore::new(AuthDeps {
        users: store.clone(),
        audit: store,
        clock,
        node_id: identity.node_id,
        settings: auth_settings(&config),
        passkeys: None,
    }));
    Ok((
        AuthService::new(core.clone()),
        UserService::new(core),
        identity.node_id,
    ))
}

/// Build everything, bind the listeners and start serving. Returns once listening.
pub async fn start(
    mut config: Config,
    metrics: Option<Metrics>,
    shutdown: CancellationToken,
) -> Result<Running> {
    // The theme first: a bad override stops startup before anything else starts (design D16).
    let renderer = Arc::new(
        Renderer::new(config.status_pages.theme_dir()).context("loading the status page theme")?,
    );
    tracing::info!(version = renderer.version(), "status page theme loaded");
    // Managed mode: this process runs the node's Corrosion agent, so the application talks to
    // that agent, with the token the controller created.
    let orchestration_stop = CancellationToken::new();
    let mut controller_task = None;
    let managed = if crate::orchestration::managed(&config) {
        let (managed, task) =
            crate::orchestration::start_managed(&config, orchestration_stop.clone()).await?;
        controller_task = Some(task);
        // A full member's application uses its own agent; API and worker members keep the
        // Corrosion API they are configured with (a full member's).
        if crate::orchestration::runs_agent(&config) {
            config.corrosion.api_url =
                url::Url::parse(&format!("http://{}", managed.controller.api_addr()))?;
            config.corrosion.bearer_token_file = Some(
                meshuptime_orchestrator::corrosion::CorrosionFiles::new(&config.node.data_dir)
                    .api_token(),
            );
        }
        Some(managed)
    } else {
        None
    };
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let started_at = clock.now();
    let identity = load_or_create_identity(&config.node.data_dir, config.node.id, clock.as_ref())
        .context("loading the node identity")?;
    // The operator's bootstrap token file is read and checked here: a missing, short or
    // token-prefixed file stops startup. The file does not authenticate by itself: only a
    // stored, replicated bootstrap credential does (under the id derived from the secret), so
    // revoking that credential ends the token on every node. The provisioner stores it, and
    // says whether the stored credential is enabled or revoked.
    let bootstrap_file = config
        .auth
        .bootstrap_token_file
        .as_deref()
        .map(crate::bootstrap::read_file_secret)
        .transpose()
        .context("reading the bootstrap admin token")?;
    let passkeys = match &config.auth.passkeys {
        Some(p) => Some(
            PasskeyRp::new(&PasskeySettings {
                rp_id: p.rp_id.clone(),
                rp_name: p.rp_name.clone(),
                origins: p.origins.clone(),
                allow_subdomains: p.allow_subdomains,
            })
            .context("auth.passkeys")?,
        ),
        None => {
            tracing::info!(
                "auth.passkeys is not configured: passkey sign-in is disabled on this node"
            );
            None
        }
    };
    // Notification secrets are read once, here: a missing or empty file stops startup.
    let delivery = if config.notifications.enabled {
        let notifiers = Notifiers::load(&config.notifications, &config.monitoring)?;
        tracing::info!(
            refs = ?notifiers.refs,
            email = notifiers.email,
            "notifications are enabled: this node delivers webhooks and the channels its secrets and SMTP settings cover"
        );
        Some(Delivery {
            notifiers,
            cooldown_secs: config.notifications.cooldown_secs,
        })
    } else {
        tracing::info!("notifications.enabled is off: this node delivers no notifications");
        None
    };
    let client =
        CorrosionClient::new(client_config(&config)?).context("building the Corrosion client")?;
    let store = Arc::new(CorrosionStore::new(client));

    let roles = config.node.roles.clone();
    let registration = NodeRegistration {
        node_id: identity.node_id,
        name: config.node.name.clone(),
        region: config.node.region.clone(),
        deployment_id: config.node.deployment_id.clone(),
        app_version: env!("CARGO_PKG_VERSION").to_string(),
        schema_version: SCHEMA_VERSION,
        corrosion_actor_id: None,
        // The check types this node runs: all of them when its monitoring engine runs, none
        // otherwise (other nodes then never assign it a monitor).
        capabilities: if config.monitoring.enabled && roles.contains(&NodeRole::Worker) {
            MonitorType::ALL.to_vec()
        } else {
            Vec::new()
        },
        roles,
        capacity: config.node.capacity,
        labels: config.node.labels.clone(),
        geo: config.node.geo,
        registered_at: identity.created_at,
        updated_at: started_at,
    };
    let my_registration = registration.clone();
    let admitted_replica = if let Some(m) = &managed {
        let enrolled = m.controller.state();
        enrolled.read().await.role == meshuptime_orchestrator::MemberRole::Full
            && !meshuptime_orchestrator::state::MeshPaths::new(&config.node.data_dir)
                .founder_marker()
                .exists()
    } else {
        false
    };
    let settings = MeshSettings {
        identity: identity.clone(),
        data_dir: config.node.data_dir.clone(),
        registration,
        mesh_mode: config.mesh.mode == MeshMode::Mesh,
        heartbeat_interval: Duration::from_millis(config.mesh.heartbeat_interval_ms),
        suspect_after: config.mesh.suspect_after,
        down_after: config.mesh.down_after,
        registration_refresh_every: config.mesh.registration_refresh_every,
        warmup_timeout: Duration::from_millis(config.mesh.warmup_timeout_ms),
        require_verified_warmup: config
            .mesh
            .require_verified_warmup
            .unwrap_or(admitted_replica),
        probes: ProbeIntervals::default(),
    };
    // Background tasks stop at the end of the shutdown sequence.
    let tasks = CancellationToken::new();
    let deps = MeshDeps {
        nodes: store.clone(),
        health: store.clone(),
        monitors: store.clone(),
        revisions: store.clone(),
        clock: clock.clone(),
    };
    let mesh = MeshRuntime::start(deps, settings, tasks.child_token());
    let monitors = Arc::new(MonitorService::new(
        store.clone(),
        store.clone(),
        clock.clone(),
        Arc::new(UuidV7Ids),
    ));
    let nodes = Arc::new(NodeService::new(store.clone(), Arc::new(mesh.clone())));
    let auth_core = Arc::new(AuthCore::new(AuthDeps {
        users: store.clone(),
        audit: store.clone(),
        clock: clock.clone(),
        node_id: identity.node_id,
        settings: auth_settings(&config),
        passkeys,
    }));
    spawn_auth_compaction(
        Arc::new(AuthCompactor::new(auth_core.clone())),
        AUTH_COMPACTION_EVERY,
        tasks.child_token(),
    );
    spawn_compaction(
        monitors.clone(),
        CompactionPolicy::default(),
        COMPACTION_EVERY,
        tasks.child_token(),
    );
    record_build_info(env!("CARGO_PKG_VERSION"), git_sha(), SCHEMA_VERSION);
    if let Some(m) = &metrics {
        spawn_process_metrics(m.clone(), PROCESS_METRICS_EVERY, tasks.child_token());
    }

    // What the engine and the schedule endpoint read: monitors, and who may run checks.
    let sources = Arc::new(crate::monitoring::NodeSources {
        monitors: monitors.clone(),
        nodes: store.clone(),
        mesh: Arc::new(mesh.clone()),
        me: my_registration,
        heartbeat_interval: Duration::from_millis(config.mesh.heartbeat_interval_ms),
        started: std::time::Instant::now(),
    });
    // Health, history and heartbeats; local history comes with the monitoring engine.
    // The monitoring engine runs on workers (ADR-0018); its local history backs the API.
    let engine = if config.monitoring.enabled && config.node.roles.contains(&NodeRole::Worker) {
        let m = &config.monitoring;
        const DAY_MS: i64 = 24 * 3_600_000;
        let engine_cfg = meshuptime_engine::runner::EngineConfig {
            node_id: identity.node_id,
            region: config.node.region.clone(),
            max_concurrent_checks: m.max_concurrent_checks,
            per_target_concurrency: m.per_target_concurrency,
            allow_targets: m.allow_targets.clone(),
            nameservers: m.nameservers.clone(),
            retention: meshuptime_telemetry::Retention {
                raw_ms: i64::from(m.retention_days) * DAY_MS,
                rollups_ms: i64::from(m.rollup_retention_days) * DAY_MS,
            },
            assignment_interval: Duration::from_millis(m.assignment_interval_ms),
            telemetry_path: config.node.data_dir.join("telemetry/observations.db"),
        };
        let now: meshuptime_engine::scheduler::Clock = {
            let clock = clock.clone();
            Arc::new(move || clock.now().0)
        };
        let engine = meshuptime_engine::runner::Engine::start(
            engine_cfg,
            sources.clone(),
            store.clone(),
            now,
            tasks.child_token(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("starting the monitoring engine: {e}"))?;
        Some(engine)
    } else {
        tracing::info!(
            "the monitoring engine does not run on this node (monitoring.enabled or the worker role)"
        );
        None
    };
    // One incident projection for the node: health reads its maintenance windows, the API's
    // incident service observes its own writes into it, and the reconciler and the outbox act
    // on it.
    let projection = Arc::new(meshuptime_application::IncidentProjection::new(
        store.clone(),
        clock.clone(),
    ));
    let maintenance: meshuptime_application::MaintenanceSource = {
        let projection = projection.clone();
        Arc::new(move |now_ms| projection.maintenance_covering(now_ms))
    };
    let monitoring = Arc::new(
        meshuptime_application::MonitoringService::new(
            monitors.clone(),
            store.clone(),
            engine.as_ref().map(|e| e.telemetry.clone()),
            meshuptime_application::liveness_from_mesh(Arc::new(mesh.clone())),
            maintenance,
            clock.clone(),
            identity.node_id,
        )
        .with_schedule(sources, store.clone()),
    );
    // Incidents on every node (any role); notifications where enabled (ADR-0019).
    let catalog = Arc::new(StatusCatalog::new(store.clone(), clock.clone()));
    let alerting = Alerting::start(
        AlertingDeps {
            catalog: catalog.clone(),
            store: store.clone(),
            nodes: store.clone(),
            mesh: Arc::new(mesh.clone()),
            monitoring: monitoring.clone(),
            projection: projection.clone(),
            clock: clock.clone(),
            me: identity.node_id,
        },
        &config.incidents,
        delivery,
        tasks.child_token(),
    );
    // Live events (ADR-0020): one hub per node, fed by the health watcher, the incident
    // projection (from the end of its first full load, so a start does not announce every
    // incident) and this node's mesh view. The sources stop with the background tasks.
    let events = Arc::new(EventHub::new(
        mesh.boot_id(),
        EVENT_RING_CAPACITY,
        EVENT_CLIENT_QUEUE,
    ));
    tokio::spawn(health_source(
        alerting.health(),
        events.clone(),
        tasks.child_token(),
    ));
    tokio::spawn(incident_source(
        projection.clone(),
        events.clone(),
        tasks.child_token(),
    ));
    tokio::spawn(mesh_source(
        Arc::new(mesh.clone()),
        MESH_POLL,
        events.clone(),
        tasks.child_token(),
    ));
    // Status pages (design D13, D24): every node keeps the catalog and the board, whatever its
    // roles, because the admin API's live states and previews need them. Both stop with the
    // background tasks.
    let board = Arc::new(StatusBoard::new(
        catalog.clone(),
        alerting.health(),
        projection.clone(),
        monitors.clone(),
        clock.clone(),
    ));
    tokio::spawn(catalog.clone().run(CATALOG_POLL, tasks.child_token()));
    tokio::spawn(board.status_page_source(events.clone(), tasks.child_token()));
    tokio::spawn(board.clone().run(tasks.child_token()));
    let streams = Arc::new(EventStreams::new(stream_settings(&config.streams)));
    let state = AppState {
        incidents: Arc::new(meshuptime_application::IncidentService::new(
            store.clone(),
            projection,
            monitors.clone(),
            clock.clone(),
            Arc::new(UuidV7Ids),
        )),
        channels: Arc::new(meshuptime_application::ChannelService::new(
            store.clone(),
            clock.clone(),
            Arc::new(UuidV7Ids),
        )),
        notifications: Arc::new(meshuptime_application::NotificationService::new(
            store.clone(),
            clock.clone(),
            Arc::new(UuidV7Ids),
        )),
        status_pages: Arc::new(
            meshuptime_application::StatusPageService::new(
                store.clone(),
                monitors.clone(),
                board.clone(),
                clock.clone(),
                Arc::new(UuidV7Ids),
            )
            .with_public_origin(config.status_pages.public_origin()),
        ),
        renderer: renderer.clone(),
        announcements: Arc::new(meshuptime_application::AnnouncementService::new(
            store.clone(),
            catalog,
            clock.clone(),
            Arc::new(UuidV7Ids),
        )),
        clock: clock.clone(),
        monitors,
        monitoring,
        nodes,
        mesh: Arc::new(mesh.clone()),
        mesh_admin: Arc::new(MeshAdminService::new(
            managed.as_ref().map(|m| {
                Arc::new(crate::orchestration::ControllerMeshAdmin::new(
                    m.controller.clone(),
                )) as Arc<dyn meshuptime_application::MeshAdmin>
            }),
            clock.clone(),
            auth_settings(&config).recent_auth,
        )),
        readiness: Arc::new(MeshReadiness(mesh.clone())),
        system: Arc::new(SystemInfo {
            cluster_id: match &managed {
                Some(m) => Some(m.controller.state().read().await.cluster_id),
                None => None,
            },
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            git_sha: git_sha().to_string(),
            schema_version: SCHEMA_VERSION,
            corrosion_pin: CORROSION_PIN.to_string(),
            started_at,
            node_name: config.node.name.clone(),
            region: config.node.region.clone(),
            mesh_mode: match config.mesh.mode {
                MeshMode::Standalone => "standalone",
                MeshMode::Mesh => "mesh",
            }
            .to_string(),
        }),
        auth: Arc::new(AuthService::new(auth_core.clone())),
        users: Arc::new(UserService::new(auth_core.clone())),
        setup: Arc::new(SetupService::new(auth_core.clone())),
        auth_http: Arc::new(AuthHttpSettings {
            cookie_secure: config.auth.session.cookie_secure,
            session_ttl: hours(config.auth.session.ttl_hours),
            trusted_proxies: config.http.trusted_proxies.clone(),
        }),
        limiters: Arc::new(
            AuthLimiters::default().with_principal_limit(config.http.principal_rate_limit.map(
                |l| meshuptime_auth::ratelimit::RateLimit {
                    per_minute: l.per_minute,
                    burst: l.burst,
                },
            )),
        ),
        events,
        streams: streams.clone(),
        node_id: identity.node_id,
        settings: HttpSettings {
            body_limit_bytes: config.http.body_limit_bytes,
            monitor_body_limit_bytes: config.http.monitor_body_limit_bytes,
            request_timeout: Duration::from_millis(config.http.request_timeout_ms),
            max_concurrency: config.http.max_concurrency,
            cors_allowed_origins: config
                .http
                .cors
                .allowed_origins
                .iter()
                .map(|o| o.origin().ascii_serialization())
                .collect(),
        },
        docs_enabled: config.api.docs_enabled,
    };

    let api_listener = TcpListener::bind(config.http.listen)
        .await
        .with_context(|| format!("binding the API listener on {}", config.http.listen))?;
    let api_addr = api_listener.local_addr()?;
    let api_listener = api_listener.tap_io(drop_stalled);
    // The public status page listener (design D14, D24): only where enabled, so an upgrade
    // opens no new port.
    let public_listener = if config.status_pages.enabled {
        let listen = config.status_pages.listen;
        let listener = TcpListener::bind(listen)
            .await
            .with_context(|| format!("binding the public status page listener on {listen}"))?;
        Some(listener)
    } else {
        tracing::info!("status_pages.enabled is off: this node serves no public status pages");
        None
    };
    let public_addr = public_listener
        .as_ref()
        .map(TcpListener::local_addr)
        .transpose()?;
    let mut metrics_addr = None;
    match (config.metrics.listen, metrics) {
        (Some(listen), Some(m)) => {
            let listener = TcpListener::bind(listen)
                .await
                .with_context(|| format!("binding the metrics listener on {listen}"))?;
            metrics_addr = Some(listener.local_addr()?);
            let stop = tasks.clone();
            tokio::spawn(async move {
                let served = axum::serve(listener, metrics_router(m))
                    .with_graceful_shutdown(async move { stop.cancelled().await })
                    .await;
                if let Err(e) = served {
                    tracing::error!(error = %e, "metrics listener failed");
                }
            });
        }
        (Some(_), None) => tracing::warn!("metrics listener configured but no recorder installed"),
        (None, _) => {}
    }

    let drain = CancellationToken::new();
    let stop_accepting = drain.clone();
    // Handlers see the TCP peer address (for per-IP limits and trusted-proxy resolution).
    let api = axum::serve(
        api_listener,
        router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move { stop_accepting.cancelled().await });
    let api_task = tokio::spawn(async move { api.await });
    // Drained with the API: it stops accepting when `drain` fires.
    let public_task = public_listener.map(|listener| {
        let router = PublicWeb::router_with_shutdown(
            public_settings(&config.status_pages),
            board,
            renderer,
            Arc::new(MeshReadiness(mesh.clone())),
            drain.clone(),
        );
        let stop = drain.clone();
        let public = axum::serve(
            listener.tap_io(drop_stalled),
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move { stop.cancelled().await });
        tokio::spawn(async move { public.await })
    });
    tracing::info!(api = %api_addr, public = ?public_addr, metrics = ?metrics_addr, node_id = %identity.node_id, "meshuptime serving");

    // The bootstrap credential: the file's row on every node (after the sync, except on a
    // founder that has not settled), or a token the founder generates, once warm-up has ended,
    // until it has settled once. It starts only now that the listeners are bound, so a start
    // that fails never generates or settles; serving does not wait for it.
    let mesh_paths = MeshPaths::new(&config.node.data_dir);
    let actor_path = mesh_paths.bootstrap_actor();
    let previous = std::fs::read_to_string(&actor_path)
        .ok()
        .and_then(|s| ActorId::parse(s.trim()).ok());
    let newly_minted = identity.last_actor_id.is_none() && mesh_paths.founded_new_authority();
    let provisioner = spawn_provisioner(ProvisionerDeps {
        file_secret: bootstrap_file,
        may_generate: founder_status(&mesh_paths).may_generate,
        settle: Arc::new(move || {
            if let Err(error) = record_settled(&mesh_paths) {
                tracing::warn!(
                    %error,
                    path = %mesh_paths.founder_settled().display(),
                    "could not record that the founder's bootstrap token is settled; the next start checks again"
                );
            }
        }),
        synced: {
            let mesh = mesh.clone();
            Arc::new(move || mesh.can_provision_bootstrap(previous.as_ref()))
        },
        remember_actor: Arc::new(move |actor| {
            if let Err(error) = meshuptime_orchestrator::state::write_atomic(
                &actor_path,
                actor.as_str().as_bytes(),
                0o600,
            ) {
                tracing::warn!(%error, "could not remember the bootstrap database; a restart must verify sync");
            }
        }),
        warmed_up: {
            let mesh = mesh.clone();
            Arc::new(move || newly_minted || mesh.warmup_ended())
        },
        store: store.clone(),
        clock: clock.clone(),
        node_id: identity.node_id,
        log: Arc::new(log_generated),
    });

    let grace = Duration::from_millis(config.http.shutdown_grace_ms);
    let departing = mesh.clone();
    let done = tokio::spawn(async move {
        shutdown.cancelled().await;
        // Incidents and notifications stop first: peers take over this node's monitors and
        // notifications as soon as they see it leave, and two owners would act twice.
        alerting.stop();
        tracing::info!("shutting down: readiness off, announcing departure to the mesh");
        departing.shutdown().await;
        // Open event streams end now (`event: end`, so clients reconnect elsewhere) rather
        // than hold the drain for its whole grace period.
        streams.close();
        drain.cancel();
        // Sends already started finish and are recorded while requests drain; both listeners
        // drain together.
        let public_drained = async move {
            match public_task {
                Some(task) => Some(tokio::time::timeout(grace, task).await),
                None => None,
            }
        };
        let (drained, public_drained, settled) = tokio::join!(
            tokio::time::timeout(grace, api_task),
            public_drained,
            alerting.stopped(grace)
        );
        for (listener, drained) in [("API", Some(drained)), ("public", public_drained)] {
            match drained {
                None | Some(Ok(Ok(Ok(())))) => {}
                Some(Ok(Ok(Err(e)))) => tracing::error!(error = %e, listener, "server error"),
                Some(Ok(Err(e))) => tracing::error!(error = %e, listener, "server task failed"),
                Some(Err(_)) => tracing::warn!(
                    ?grace,
                    listener,
                    "in-flight requests did not finish within the shutdown grace period"
                ),
            }
        }
        if !settled {
            tracing::warn!(
                ?grace,
                "incident and notification tasks did not stop within the shutdown grace period"
            );
        }
        tasks.cancel();
        // A provisioner still waiting for the sync, or for storage, stops with the rest.
        provisioner.abort();
        // Last: the managed agent stops after the application stopped using it.
        orchestration_stop.cancel();
        if let Some(task) = controller_task
            && tokio::time::timeout(Duration::from_secs(20), task)
                .await
                .is_err()
        {
            tracing::warn!("the managed Corrosion agent did not stop in time");
        }
        tracing::info!("stopped");
        Ok(())
    });
    Ok(Running {
        api_addr,
        metrics_addr,
        public_addr,
        mesh,
        managed,
        done,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn stream_limits_and_timings_come_from_the_config() {
        let settings = stream_settings(&StreamsConfig {
            max_streams: 50,
            per_principal: Some(5),
            lifetime_secs: 600,
            keepalive_secs: 10,
            recheck_secs: 30,
        });
        assert_eq!(
            settings,
            StreamSettings {
                max_streams: 50,
                per_principal: 5,
                lifetime: Duration::from_secs(600),
                keepalive: Duration::from_secs(10),
                recheck: Duration::from_secs(30),
            }
        );
        assert_eq!(
            stream_settings(&StreamsConfig::default()),
            StreamSettings::default(),
            "the configuration's defaults are the API's"
        );
    }

    #[tokio::test]
    async fn startup_refuses_a_token_prefixed_bootstrap_file() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let file = dir.path().join("admin.token");
        std::fs::write(&file, format!("mub_{}\n", "x".repeat(40))).unwrap();
        let env = [
            ("MESHUPTIME__NODE__DATA_DIR", data.display().to_string()),
            (
                "MESHUPTIME__AUTH__BOOTSTRAP_TOKEN_FILE",
                file.display().to_string(),
            ),
        ]
        .map(|(k, v)| (k.to_string(), v));
        let config = Config::load(None, &env).unwrap();
        let Err(error) = start(config, None, CancellationToken::new()).await else {
            panic!("started with a token-prefixed bootstrap file");
        };
        let error = format!("{error:#}");
        assert!(error.contains(&file.display().to_string()), "{error}");
        assert!(error.contains("starts with `mub_`"), "{error}");
    }

    #[test]
    fn public_settings_come_from_the_config() {
        assert_eq!(
            public_settings(&StatusPagesConfig::default()),
            PublicSettings::default(),
            "the configuration's defaults are the listener's"
        );
        let c = StatusPagesConfig {
            hosts: vec!["status.example.com".into()],
            default_page: "acme".into(),
            trusted_proxies: vec!["10.0.0.0/8".parse().unwrap()],
            max_concurrency: 9,
            request_timeout_ms: 2_500,
            max_age_secs: 45,
            stale_while_revalidate_secs: 5,
            stale_if_error_secs: 7,
            rate_limit: meshuptime_config::RateLimitConfig {
                per_minute: 60,
                burst: 3,
            },
            ..StatusPagesConfig::default()
        };
        assert_eq!(
            public_settings(&c),
            PublicSettings {
                hosts: vec!["status.example.com".into()],
                default_page: Some("acme".into()),
                trusted_proxies: vec!["10.0.0.0/8".parse().unwrap()],
                max_concurrency: 9,
                request_timeout: Duration::from_millis(2_500),
                max_age_secs: 45,
                stale_while_revalidate_secs: 5,
                stale_if_error_secs: 7,
                rate_limit: RateLimit {
                    per_minute: 60,
                    burst: 3,
                },
                render_cache_bytes: RENDER_CACHE_BYTES,
                ..PublicSettings::default()
            }
        );
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[tokio::test]
    async fn api_connections_drop_a_peer_that_stalls_for_a_minute() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _client = TcpStream::connect(addr).await.unwrap();
        let (mut accepted, _) = listener.accept().await.unwrap();
        drop_stalled(&mut accepted);
        assert_eq!(
            socket2::SockRef::from(&accepted)
                .tcp_user_timeout()
                .unwrap(),
            Some(Duration::from_secs(60))
        );
    }
}
