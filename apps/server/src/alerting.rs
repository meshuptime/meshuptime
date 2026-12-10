//! Incidents and notifications on this node (ADR-0019).
//!
//! Every node, whatever its roles, runs the incident projection, the health watcher, the
//! incident reconciler (which acts for the monitors this node owns) and the outbox. With
//! `notifications.enabled` it also runs the dispatcher, with providers built from this node's
//! secrets and SMTP settings, and publishes its `node_notifiers` row so peers know what it
//! can deliver. A node with notifications off delivers nothing and publishes no row.

use anyhow::{Context, Result};
use async_trait::async_trait;
use meshuptime_alerting::dispatch::{DispatchConfig, Dispatcher, Provider, Providers};
use meshuptime_alerting::outbox::Materializer;
use meshuptime_alerting::providers::{
    ChatProvider, EmailProvider, HttpSender, NotifierSecrets, SmtpSettings, WebhookProvider,
};
use meshuptime_alerting::reconcile::{IncidentConfig, OwnerSource, Reconciler};
use meshuptime_application::{
    Clock, HealthSnapshot, HealthWatcher, IncidentProjection, MeshViewProvider, MonitoringService,
    UuidV7Ids,
};
use meshuptime_config::{
    IncidentsConfig, MonitoringConfig, NotificationsConfig, SmtpConfig, read_secret_file,
};
use meshuptime_domain::ids::NodeId;
use meshuptime_domain::liveness::Liveness;
use meshuptime_domain::notify::NodeNotifiers;
use meshuptime_domain::time::TimestampMs;
use meshuptime_observability::names;
use meshuptime_probe::{GuardedResolver, HickoryLookup, TargetPolicy};
use meshuptime_storage::{AlertingState, AlertingWrite, NodeRepository};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// The first schema with the incident and notification tables: older builds neither own a
/// monitor's incidents nor deliver.
pub const FIRST_ALERTING_SCHEMA: u32 = 5;
/// How often this node republishes its `node_notifiers` row. A peer counts the row for five
/// minutes after it last saw `updated_at` change.
pub const NOTIFIERS_EVERY: Duration = Duration::from_secs(60);
/// How soon a failed publication is tried again.
pub const NOTIFIERS_RETRY: Duration = Duration::from_secs(5);
/// How often the incident projection reads new rows.
pub const PROJECTION_EVERY: Duration = Duration::from_secs(2);

/// Who may own a monitor's incidents or a notification, as this node sees the mesh: the
/// registered nodes on a build with the alerting tables that this node sees alive or suspect
/// (a node that just missed heartbeats keeps what it owns), whatever their roles. This node is
/// not listed: the reconciler and the dispatcher add themselves.
pub struct MeshOwners {
    nodes: Arc<dyn NodeRepository>,
    mesh: Arc<dyn MeshViewProvider>,
    me: NodeId,
    /// The nodes on the alerting schema, as last read: used when the registrations cannot be
    /// read, since an empty list would make this node the owner of everything.
    on_schema: Mutex<Vec<NodeId>>,
}

impl MeshOwners {
    pub fn new(
        nodes: Arc<dyn NodeRepository>,
        mesh: Arc<dyn MeshViewProvider>,
        me: NodeId,
    ) -> MeshOwners {
        MeshOwners {
            nodes,
            mesh,
            me,
            on_schema: Mutex::new(Vec::new()),
        }
    }

    fn remembered(&self) -> std::sync::MutexGuard<'_, Vec<NodeId>> {
        self.on_schema
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait]
impl OwnerSource for MeshOwners {
    async fn candidates(&self) -> Vec<NodeId> {
        let on_schema = match self.nodes.registrations().await {
            Ok(registrations) => {
                let ids: Vec<NodeId> = registrations
                    .into_iter()
                    .filter_map(Result::ok)
                    .filter(|r| r.schema_version >= FIRST_ALERTING_SCHEMA)
                    .map(|r| r.node_id)
                    .collect();
                self.remembered().clone_from(&ids);
                ids
            }
            Err(error) => {
                // Asked every pass: the projection and the watcher report the outage itself.
                tracing::debug!(%error, "reading node registrations failed; using the last ones read");
                self.remembered().clone()
            }
        };
        let liveness: BTreeMap<NodeId, Liveness> = self
            .mesh
            .mesh_view()
            .peers
            .into_iter()
            .map(|p| (p.node_id, p.liveness))
            .collect();
        on_schema
            .into_iter()
            .filter(|id| *id != self.me)
            .filter(|id| matches!(liveness.get(id), Some(Liveness::Alive | Liveness::Suspect)))
            .collect()
    }
}

/// What this node delivers with: its providers, and what it advertises in `node_notifiers`
/// (secret names, never values).
pub struct Notifiers {
    pub providers: Providers,
    /// The secret refs this node holds, sorted.
    pub refs: Vec<String>,
    /// SMTP is configured.
    pub email: bool,
}

impl Notifiers {
    /// Reads every secret file and the SMTP password, once (at startup). Webhook, Slack and
    /// Discord deliveries go through the same target policy and resolvers as this node's
    /// checks (`monitoring.allow_targets`, `monitoring.nameservers`).
    pub fn load(
        notifications: &NotificationsConfig,
        monitoring: &MonitoringConfig,
    ) -> Result<Notifiers> {
        let secrets = Arc::new(
            NotifierSecrets::load(&notifications.secrets).context("notifications.secrets")?,
        );
        let lookup = if monitoring.nameservers.is_empty() {
            HickoryLookup::system()
        } else {
            HickoryLookup::with_nameservers(&monitoring.nameservers)
        }
        .map_err(|e| anyhow::anyhow!("setting up name resolution for notifications: {e}"))?;
        let resolver = GuardedResolver::new(
            TargetPolicy::allowing(monitoring.allow_targets.clone()),
            Arc::new(lookup),
        );
        let http =
            Arc::new(HttpSender::new(resolver).context("setting up the notification HTTP client")?);
        let mut providers: Vec<Arc<dyn Provider>> = vec![
            Arc::new(WebhookProvider::new(http.clone(), secrets.clone())),
            Arc::new(ChatProvider::new(http, secrets.clone())),
        ];
        if let Some(smtp) = &notifications.smtp {
            providers.push(Arc::new(email_provider(smtp)?));
        }
        Ok(Notifiers {
            providers: Providers::new(providers),
            refs: secrets.refs(),
            email: notifications.smtp.is_some(),
        })
    }
}

fn email_provider(smtp: &SmtpConfig) -> Result<EmailProvider> {
    let password = smtp
        .password_file
        .as_deref()
        .map(|path| read_secret_file(path, 1))
        .transpose()
        .context("reading the SMTP password (notifications.smtp.password_file)")?;
    EmailProvider::new(SmtpSettings {
        host: smtp.host.clone(),
        port: smtp.port,
        security: match smtp.security {
            meshuptime_config::SmtpSecurity::StartTls => {
                meshuptime_alerting::providers::SmtpSecurity::StartTls
            }
            meshuptime_config::SmtpSecurity::Tls => {
                meshuptime_alerting::providers::SmtpSecurity::Tls
            }
        },
        username: smtp.username.clone(),
        password,
        from: smtp.from.clone(),
    })
    .context("notifications.smtp")
}

/// Publishes this node's `node_notifiers` row now and then every [`NOTIFIERS_EVERY`] (a failed
/// write again after [`NOTIFIERS_RETRY`]), until `cancel` fires. Every publication has a newer
/// `updated_at` than the last, even if the clock has not moved: peers count the row as fresh
/// only while they see that value change.
pub async fn publish_notifiers(
    store: Arc<dyn AlertingState>,
    me: NodeId,
    refs: Vec<String>,
    email: bool,
    clock: Arc<dyn Clock>,
    cancel: CancellationToken,
) {
    let mut last: Option<i64> = None;
    loop {
        let now = clock.now().0;
        let updated_at = last.map_or(now, |previous| now.max(previous + 1));
        let row = NodeNotifiers {
            node_id: me,
            refs: refs.clone(),
            email,
            updated_at: TimestampMs(updated_at),
        };
        let wait = match store
            .apply_alerting(&[AlertingWrite::PutNodeNotifiers(row)])
            .await
        {
            Ok(_) => {
                last = Some(updated_at);
                NOTIFIERS_EVERY
            }
            Err(error) => {
                metrics::counter!(names::ALERTING_ERRORS_TOTAL, "task" => "notifiers").increment(1);
                tracing::warn!(%error, "publishing what this node can deliver failed; trying again");
                NOTIFIERS_RETRY
            }
        };
        tokio::select! {
            () = cancel.cancelled() => break,
            () = tokio::time::sleep(wait) => {}
        }
    }
}

/// What the alerting tasks read and write.
pub struct AlertingDeps {
    pub catalog: Arc<meshuptime_application::StatusCatalog>,
    pub store: Arc<dyn AlertingState>,
    pub nodes: Arc<dyn NodeRepository>,
    pub mesh: Arc<dyn MeshViewProvider>,
    /// Its maintenance source must be `projection.maintenance_covering`.
    pub monitoring: Arc<MonitoringService>,
    /// The one projection of this node, shared with the API's incident service (it observes
    /// the rows the API writes).
    pub projection: Arc<IncidentProjection>,
    pub clock: Arc<dyn Clock>,
    pub me: NodeId,
}

/// Notification delivery from this node.
pub struct Delivery {
    pub notifiers: Notifiers,
    pub cooldown_secs: u32,
}

/// The running alerting tasks.
pub struct Alerting {
    stop: CancellationToken,
    loops: Vec<JoinHandle<()>>,
    dispatcher: Option<Arc<Dispatcher>>,
    health: watch::Receiver<Arc<HealthSnapshot>>,
}

impl Alerting {
    /// Starts the projection's refresh loop, the health watcher, the reconciler and the
    /// outbox (its incident passes and its announcement pass), plus the dispatcher and the
    /// `node_notifiers` publisher with `delivery`. Every loop runs until `stop` fires.
    pub fn start(
        deps: AlertingDeps,
        incidents: &IncidentsConfig,
        delivery: Option<Delivery>,
        stop: CancellationToken,
    ) -> Alerting {
        let AlertingDeps {
            catalog,
            store,
            nodes,
            mesh,
            monitoring,
            projection,
            clock,
            me,
        } = deps;
        let owners: Arc<dyn OwnerSource> = Arc::new(MeshOwners::new(nodes, mesh, me));
        let watcher = Arc::new(HealthWatcher::new(
            monitoring,
            Duration::from_millis(incidents.evaluate_ms),
        ));
        let reconciler = Arc::new(Reconciler::new(
            store.clone(),
            projection.clone(),
            owners.clone(),
            me,
            clock.clone(),
            Arc::new(UuidV7Ids),
            IncidentConfig {
                confirm_secs: incidents.confirm_secs,
                resolve_secs: incidents.resolve_secs,
                reopen_secs: incidents.reopen_secs,
            },
        ));
        let materializer = Arc::new(
            Materializer::new(
                store.clone(),
                projection.clone(),
                watcher.subscribe(),
                me,
                clock.clone(),
            )
            .with_catalog(catalog),
        );
        let health = watcher.subscribe();
        let mut loops = vec![
            tokio::spawn(projection.run(PROJECTION_EVERY, stop.clone())),
            tokio::spawn(reconciler.run(watcher.subscribe(), stop.clone())),
            tokio::spawn(materializer.clone().run_announcements(stop.clone())),
            tokio::spawn(materializer.run(stop.clone())),
            tokio::spawn(watcher.run(stop.clone())),
        ];
        let dispatcher = delivery.map(|d| {
            let dispatcher = Arc::new(Dispatcher::new(
                store.clone(),
                owners,
                d.notifiers.providers,
                me,
                clock.clone(),
                DispatchConfig {
                    cooldown_secs: d.cooldown_secs,
                    ..DispatchConfig::default()
                },
            ));
            loops.push(tokio::spawn(dispatcher.clone().run(stop.clone())));
            loops.push(tokio::spawn(publish_notifiers(
                store,
                me,
                d.notifiers.refs,
                d.notifiers.email,
                clock,
                stop.clone(),
            )));
            dispatcher
        });
        Alerting {
            stop,
            loops,
            dispatcher,
            health,
        }
    }

    /// The health watcher's snapshots (every monitor's health, every `incidents.evaluate_ms`).
    /// The sender goes away when the watcher stops.
    pub fn health(&self) -> watch::Receiver<Arc<HealthSnapshot>> {
        self.health.clone()
    }

    /// Asks every loop to stop: each ends once the pass it is in is over, so no later pass
    /// decides an incident or starts a send. Called first at shutdown, before the node
    /// announces its departure, because peers take over its monitors and notifications as soon
    /// as they see it leave.
    pub fn stop(&self) {
        self.stop.cancel();
    }

    /// Waits, at most `within`, for every loop to end and for the sends already started to
    /// finish and be recorded. False when that took longer.
    pub async fn stopped(self, within: Duration) -> bool {
        tokio::time::timeout(within, async {
            for task in self.loops {
                if let Err(error) = task.await {
                    tracing::warn!(%error, "an alerting task ended abnormally");
                }
            }
            if let Some(dispatcher) = &self.dispatcher {
                dispatcher.settle().await;
            }
        })
        .await
        .is_ok()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use meshuptime_application::{MonitorService, SystemClock, UuidV7Ids};
    use meshuptime_domain::liveness::Liveness;
    use meshuptime_domain::mesh::{MeshView, PeerView};
    use meshuptime_domain::node::{NodeRegistration, NodeRole};
    use meshuptime_domain::notify::{
        ChannelSpec, ChannelTarget, MonitorSelector, NodeNotifiers, default_events,
    };
    use meshuptime_domain::time::TimestampMs;
    use meshuptime_observability::{Metrics, build_recorder};
    use meshuptime_storage::StorageError;
    use meshuptime_storage::contract::registration;
    use meshuptime_storage::memory::MemoryStore;
    use std::collections::BTreeSet;
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::Mutex;

    fn id(n: u128) -> NodeId {
        NodeId::from_uuid(uuid::Uuid::from_u128(n))
    }

    struct View(Mutex<Vec<(NodeId, Liveness)>>);

    impl MeshViewProvider for View {
        fn mesh_view(&self) -> MeshView {
            MeshView {
                local_node: id(1),
                local_isolated: false,
                peers: self
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(node_id, liveness)| PeerView {
                        node_id: *node_id,
                        name: String::new(),
                        region: String::new(),
                        liveness: *liveness,
                        since_change_ms: None,
                        skew_estimate_ms: None,
                        app_version: String::new(),
                        schema_version: 5,
                        ready: Some(true),
                    })
                    .collect(),
                transport: None,
            }
        }
    }

    fn node(n: u128, schema: u32, roles: Vec<NodeRole>) -> NodeRegistration {
        let mut r = registration(n, &format!("n{n}"));
        r.schema_version = schema;
        r.roles = roles;
        r
    }

    /// A clock that never moves, so only the publisher can make `updated_at` change.
    struct Frozen(i64);

    impl Clock for Frozen {
        fn now(&self) -> TimestampMs {
            TimestampMs(self.0)
        }
    }

    async fn rows(store: &MemoryStore) -> Vec<NodeNotifiers> {
        store
            .node_notifiers()
            .await
            .unwrap()
            .into_iter()
            .map(Result::unwrap)
            .collect()
    }

    fn counter(metrics: &Metrics, line_start: &str) -> u64 {
        metrics
            .render()
            .lines()
            .find(|l| l.starts_with(line_start))
            .and_then(|l| l.rsplit(' ').next())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }

    #[tokio::test]
    async fn owners_are_the_live_nodes_on_the_alerting_schema() {
        let store = Arc::new(MemoryStore::new());
        let both = vec![NodeRole::Api, NodeRole::Worker];
        for r in [
            node(1, 5, both.clone()),        // this node: the reconciler adds itself
            node(2, 5, both.clone()),        // alive
            node(3, 4, both.clone()),        // an older build: no incident tables
            node(4, 5, both.clone()),        // suspect: keeps what it owns
            node(5, 5, both.clone()),        // down
            node(6, 5, both.clone()),        // left the mesh
            node(7, 5, vec![NodeRole::Api]), // any role: incidents are not checks
            node(8, 5, both.clone()),        // never seen
        ] {
            store.upsert_registration(&r).await.unwrap();
        }
        let view = Arc::new(View(Mutex::new(vec![
            (id(1), Liveness::Alive),
            (id(2), Liveness::Alive),
            (id(3), Liveness::Alive),
            (id(4), Liveness::Suspect),
            (id(5), Liveness::Down),
            (id(6), Liveness::Left),
            (id(7), Liveness::Alive),
        ])));
        let owners = MeshOwners::new(store.clone(), view.clone(), id(1));
        let set = |v: Vec<NodeId>| v.into_iter().collect::<BTreeSet<_>>();
        assert_eq!(
            set(owners.candidates().await),
            set(vec![id(2), id(4), id(7)])
        );

        // The registrations cannot be read: the last ones read still count, under the
        // current liveness (an empty list would make this node own every monitor).
        store.set_failure(Some(StorageError::Unavailable("down".into())));
        view.0.lock().unwrap()[1].1 = Liveness::Down;
        assert_eq!(set(owners.candidates().await), set(vec![id(4), id(7)]));
    }

    #[tokio::test(start_paused = true)]
    async fn the_notifier_row_is_published_at_once_then_every_minute_with_a_newer_time() {
        let (recorder, metrics) = build_recorder();
        let _local = ::metrics::set_default_local_recorder(&recorder);
        let store = Arc::new(MemoryStore::new());
        store.set_write_failure(Some(StorageError::Unavailable("starting".into())));
        let cancel = CancellationToken::new();
        let publisher = tokio::spawn(publish_notifiers(
            store.clone(),
            id(1),
            vec!["hook-key".into(), "ops-slack".into()],
            true,
            Arc::new(Frozen(5_000)),
            cancel.clone(),
        ));
        tokio::time::sleep(Duration::from_millis(10)).await;
        assert!(rows(&store).await.is_empty(), "the first write failed");
        assert_eq!(
            counter(
                &metrics,
                "meshuptime_alerting_errors_total{task=\"notifiers\"}"
            ),
            1
        );

        // A failed write is tried again soon, not a minute later.
        store.set_write_failure(None);
        tokio::time::sleep(NOTIFIERS_RETRY).await;
        let first = rows(&store).await;
        assert_eq!(
            first,
            vec![NodeNotifiers {
                node_id: id(1),
                refs: vec!["hook-key".into(), "ops-slack".into()],
                email: true,
                updated_at: TimestampMs(5_000),
            }]
        );

        // Peers judge freshness by seeing `updated_at` change: it moves even when the clock
        // does not.
        tokio::time::sleep(NOTIFIERS_EVERY).await;
        let second = rows(&store).await;
        assert_eq!(second[0].updated_at, TimestampMs(5_001));
        tokio::time::sleep(NOTIFIERS_EVERY).await;
        assert_eq!(rows(&store).await[0].updated_at, TimestampMs(5_002));

        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), publisher)
            .await
            .expect("the publisher stops when cancelled")
            .unwrap();
    }

    fn secret_file(dir: &tempfile::TempDir, name: &str, content: &str) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::File::create(&path)
            .unwrap()
            .write_all(content.as_bytes())
            .unwrap();
        path
    }

    fn channel(target: ChannelTarget) -> ChannelSpec {
        ChannelSpec {
            name: "ops".into(),
            enabled: true,
            target,
            monitors: MonitorSelector::All,
            events: default_events(),
        }
    }

    const SLACK_URL: &str = "https://hooks.slack.test/services/T000/B000/XXXXSECRET";

    #[test]
    fn notifiers_hold_their_secrets_and_advertise_only_names() {
        let dir = tempfile::tempdir().unwrap();
        let mut n = NotificationsConfig::default();
        n.secrets.insert(
            "ops-slack".into(),
            secret_file(&dir, "slack", &format!("{SLACK_URL}\n")),
        );
        n.secrets.insert(
            "hook-key".into(),
            secret_file(&dir, "hook", "whsec-0123456789"),
        );
        let notifiers = Notifiers::load(&n, &MonitoringConfig::default()).unwrap();
        assert_eq!(
            notifiers.refs,
            vec!["hook-key".to_string(), "ops-slack".to_string()]
        );
        assert!(!notifiers.email, "no SMTP settings, no email");
        let p = &notifiers.providers;
        for (target, deliverable) in [
            (
                ChannelTarget::Webhook {
                    url: "https://example.com/hook".into(),
                    secret_ref: None,
                },
                true,
            ),
            (
                ChannelTarget::Webhook {
                    url: "https://example.com/hook".into(),
                    secret_ref: Some("hook-key".into()),
                },
                true,
            ),
            (
                ChannelTarget::Slack {
                    url_ref: "ops-slack".into(),
                },
                true,
            ),
            (
                ChannelTarget::Discord {
                    url_ref: "ops-discord".into(),
                },
                false,
            ),
            (
                ChannelTarget::Email {
                    to: vec!["ops@example.com".into()],
                },
                false,
            ),
        ] {
            assert_eq!(
                p.can_deliver(&channel(target.clone())),
                deliverable,
                "{target:?}"
            );
        }

        n.smtp = Some(meshuptime_config::SmtpConfig {
            host: "smtp.example.com".into(),
            port: 587,
            security: meshuptime_config::SmtpSecurity::StartTls,
            username: Some("meshuptime".into()),
            password_file: Some(secret_file(&dir, "smtp", "hunter2-smtp\n")),
            from: "meshuptime <alerts@example.com>".into(),
        });
        let notifiers = Notifiers::load(&n, &MonitoringConfig::default()).unwrap();
        assert!(notifiers.email);
        assert!(
            notifiers
                .providers
                .can_deliver(&channel(ChannelTarget::Email {
                    to: vec!["ops@example.com".into()],
                }))
        );
    }

    #[test]
    fn a_missing_or_empty_secret_stops_startup_without_showing_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut n = NotificationsConfig::default();
        n.secrets
            .insert("ops-slack".into(), dir.path().join("absent"));
        let e = format!(
            "{:#}",
            Notifiers::load(&n, &MonitoringConfig::default())
                .err()
                .unwrap()
        );
        assert!(e.contains("ops-slack") && e.contains("cannot read"), "{e}");

        n.secrets
            .insert("ops-slack".into(), secret_file(&dir, "blank", " \n"));
        let e = format!(
            "{:#}",
            Notifiers::load(&n, &MonitoringConfig::default())
                .err()
                .unwrap()
        );
        assert!(e.contains("ops-slack") && e.contains("empty"), "{e}");

        n.secrets
            .insert("ops-slack".into(), secret_file(&dir, "slack", SLACK_URL));
        n.smtp = Some(meshuptime_config::SmtpConfig {
            host: "smtp.example.com".into(),
            port: 587,
            security: meshuptime_config::SmtpSecurity::Tls,
            username: Some("meshuptime".into()),
            password_file: Some(secret_file(&dir, "smtp", "\n")),
            from: "alerts@example.com".into(),
        });
        let e = format!(
            "{:#}",
            Notifiers::load(&n, &MonitoringConfig::default())
                .err()
                .unwrap()
        );
        assert!(e.contains("SMTP password") && e.contains("empty"), "{e}");
        assert!(!e.contains(SLACK_URL), "{e}");

        n.smtp.as_mut().unwrap().password_file = Some(secret_file(&dir, "smtp", "pw"));
        n.smtp.as_mut().unwrap().from = "not an address@".into();
        let e = format!(
            "{:#}",
            Notifiers::load(&n, &MonitoringConfig::default())
                .err()
                .unwrap()
        );
        assert!(e.contains("notifications.smtp"), "{e}");
    }

    fn deps(store: &Arc<MemoryStore>) -> AlertingDeps {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let monitors = Arc::new(MonitorService::new(
            store.clone(),
            store.clone(),
            clock.clone(),
            Arc::new(UuidV7Ids),
        ));
        let view: Arc<dyn MeshViewProvider> = Arc::new(View(Mutex::new(Vec::new())));
        let projection = Arc::new(IncidentProjection::new(store.clone(), clock.clone()));
        let maintenance = {
            let projection = projection.clone();
            Arc::new(move |now| projection.maintenance_covering(now))
        };
        AlertingDeps {
            catalog: Arc::new(meshuptime_application::StatusCatalog::new(
                store.clone(),
                clock.clone(),
            )),
            store: store.clone(),
            nodes: store.clone(),
            mesh: view.clone(),
            monitoring: Arc::new(MonitoringService::new(
                monitors,
                store.clone(),
                None,
                meshuptime_application::liveness_from_mesh(view),
                maintenance,
                clock.clone(),
                id(1),
            )),
            projection,
            clock,
            me: id(1),
        }
    }

    async fn eventually(what: &str, mut check: impl AsyncFnMut() -> bool) {
        for _ in 0..200 {
            if check().await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{what}");
    }

    #[tokio::test]
    async fn every_loop_runs_until_stopped_and_only_a_delivering_node_advertises() {
        let incidents = IncidentsConfig {
            evaluate_ms: 100,
            ..IncidentsConfig::default()
        };

        // Notifications off: no dispatcher and no `node_notifiers` row, but incidents still
        // run (the projection loads).
        let store = Arc::new(MemoryStore::new());
        let d = deps(&store);
        let projection = d.projection.clone();
        let alerting = Alerting::start(d, &incidents, None, CancellationToken::new());
        eventually("the projection loads", async || projection.is_loaded()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            rows(&store).await.is_empty(),
            "a node that cannot deliver advertises nothing"
        );
        alerting.stop();
        assert!(
            alerting.stopped(Duration::from_secs(5)).await,
            "every loop ends"
        );

        // Notifications on: the row is published at once.
        let store = Arc::new(MemoryStore::new());
        let notifiers = Notifiers::load(
            &NotificationsConfig::default(),
            &MonitoringConfig::default(),
        )
        .unwrap();
        let alerting = Alerting::start(
            deps(&store),
            &incidents,
            Some(Delivery {
                notifiers,
                cooldown_secs: 300,
            }),
            CancellationToken::new(),
        );
        eventually("the notifier row is published", async || {
            rows(&store).await.len() == 1
        })
        .await;
        let row = &rows(&store).await[0];
        assert_eq!((row.node_id, row.refs.len(), row.email), (id(1), 0, false));
        alerting.stop();
        assert!(
            alerting.stopped(Duration::from_secs(5)).await,
            "every loop ends"
        );
    }

    /// The announcement loop runs with the others: this node's publication reaches the outbox
    /// of an opted-in channel within a pass, on a node that does not deliver.
    #[tokio::test]
    async fn the_announcement_loop_writes_this_nodes_publications() {
        use meshuptime_domain::config_doc::{DocChange, DocType};
        use meshuptime_domain::notify::NotifyOn;
        use meshuptime_domain::status::{AnnouncementSpec, PageSelector, Severity};
        use meshuptime_storage::contract::{doc_event, doc_identity};
        let store = Arc::new(MemoryStore::new());
        let now = SystemClock.now().0;
        let mut hears = channel(ChannelTarget::Webhook {
            url: "https://example.com/hook".into(),
            secret_ref: None,
        });
        hears.events.push(NotifyOn::Announcement);
        let spec = AnnouncementSpec {
            title: "Planned upgrade".into(),
            body: "Expect brief errors.".into(),
            severity: Severity::Info,
            pages: PageSelector::All,
            published: true,
            starts_at_ms: None,
            ends_at_ms: None,
            notify: true,
        };
        let mut publication = doc_event(21, 2, now, DocChange::Set(spec.canonical_json().unwrap()));
        publication.author.node_id = id(1);
        let writes = vec![
            AlertingWrite::InsertDoc(doc_identity(1, DocType::Channel)),
            AlertingWrite::InsertDocEvent(doc_event(
                11,
                1,
                10,
                DocChange::Set(hears.canonical_json().unwrap()),
            )),
            AlertingWrite::InsertDoc(doc_identity(2, DocType::Announcement)),
            AlertingWrite::InsertDocEvent(publication),
        ];
        for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
            store.apply_alerting(&batch).await.unwrap();
        }
        let alerting = Alerting::start(
            deps(&store),
            &IncidentsConfig {
                evaluate_ms: 100,
                ..IncidentsConfig::default()
            },
            None,
            CancellationToken::new(),
        );
        eventually("the announcement's row is written", async || {
            store
                .notifications_since(None, 10)
                .await
                .unwrap()
                .iter()
                .any(|n| n.as_ref().is_ok_and(|n| n.on == NotifyOn::Announcement))
        })
        .await;
        alerting.stop();
        assert!(
            alerting.stopped(Duration::from_secs(5)).await,
            "every loop ends"
        );
    }
}
