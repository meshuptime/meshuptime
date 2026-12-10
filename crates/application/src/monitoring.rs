//! Monitor health, this node's history, and heartbeats (spec §13, §16).
//!
//! Health is computed on read from the replicated per-node verdicts (or, for heartbeat
//! monitors, the newest ping any node received), this node's view of its peers' liveness,
//! and the time: a deterministic function, never materialized. History and uptime are this
//! node's own observations (ADR-0003); other nodes keep theirs.

use crate::errors::AppError;
use crate::monitors::{MonitorFilter, MonitorService, MonitorView};
use crate::ports::Clock;
use base64::Engine as _;
use meshuptime_domain::ids::{MonitorId, NodeId, RevisionId};
use meshuptime_domain::liveness::Liveness;
use meshuptime_domain::monitor::{
    CheckSpec, HealthInputs, HealthState, HeartbeatPing, HeartbeatToken, MonitorHealth,
    MonitorSpec, MonitorType, Observation, ProbeState, RevisionBody, aggregate, current_token,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::{MonitoringState, MonitoringWrite, StorageError};
use meshuptime_telemetry::{TelemetryStore, Uptime};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

/// This node's view of its peers' liveness.
pub type LivenessSource = Arc<dyn Fn() -> BTreeMap<NodeId, Liveness> + Send + Sync>;

/// The monitors an in-progress, non-cancelled maintenance window covers at a time (Unix ms).
pub type MaintenanceSource = Arc<dyn Fn(i64) -> BTreeSet<MonitorId> + Send + Sync>;

/// No maintenance windows: nothing is ever covered.
pub fn no_maintenance() -> MaintenanceSource {
    Arc::new(|_| BTreeSet::new())
}

/// Liveness as the mesh runtime sees it.
pub fn liveness_from_mesh(mesh: Arc<dyn crate::ports::MeshViewProvider>) -> LivenessSource {
    Arc::new(move || {
        mesh.mesh_view()
            .peers
            .into_iter()
            .map(|p| (p.node_id, p.liveness))
            .collect()
    })
}

/// Monitors read per page by `all_health`.
const ALL_HEALTH_PAGE: u32 = 1000;
/// A node writes a monitor's ping row at most this often (others still answer every ping).
const PING_WRITE_EVERY_MS: i64 = 10_000;
pub const HEARTBEAT_TOKEN_PREFIX: &str = "muh_";

/// A monitor's health with what it was computed for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorHealthView {
    pub monitor_id: MonitorId,
    pub name: String,
    pub monitor_type: MonitorType,
    pub revision_id: RevisionId,
    pub health: MonitorHealth,
}

/// Counts over the live monitors, for the console's header.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MonitorSummary {
    pub total: u32,
    /// Monitors whose head this build can read, enabled or disabled: a head written by a newer
    /// build counts in `total` and `conflicted` only.
    pub enabled: u32,
    pub disabled: u32,
    /// Monitors whose head view reports conflicting revisions.
    pub conflicted: u32,
    /// Only the types that occur.
    pub by_type: BTreeMap<MonitorType, u32>,
    /// Only the states that occur; counted from the same assessment as [`MonitoringService::all_health`].
    pub by_health: HashMap<HealthState, u32>,
}

/// What one assessment pass reads besides the monitors' own rows.
struct Reads<'a> {
    liveness: &'a BTreeMap<NodeId, Liveness>,
    /// Monitors an in-progress maintenance window covers.
    covered: &'a BTreeSet<MonitorId>,
    now_ms: i64,
}

pub struct MonitoringService {
    pub(crate) monitors: Arc<MonitorService>,
    pub(crate) state: Arc<dyn MonitoringState>,
    telemetry: Option<TelemetryStore>,
    liveness: LivenessSource,
    maintenance: MaintenanceSource,
    clock: Arc<dyn Clock>,
    node_id: NodeId,
    ping_writes: Mutex<HashMap<MonitorId, i64>>,
    /// What `schedule` reads; absent, a monitor has no candidates.
    pub(crate) schedule_reads: Option<crate::schedule::ScheduleReads>,
}

fn storage(e: StorageError) -> AppError {
    crate::errors::read_error(e)
}

impl MonitoringService {
    pub fn new(
        monitors: Arc<MonitorService>,
        state: Arc<dyn MonitoringState>,
        telemetry: Option<TelemetryStore>,
        liveness: LivenessSource,
        maintenance: MaintenanceSource,
        clock: Arc<dyn Clock>,
        node_id: NodeId,
    ) -> MonitoringService {
        MonitoringService {
            monitors,
            state,
            telemetry,
            liveness,
            maintenance,
            clock,
            node_id,
            ping_writes: Mutex::new(HashMap::new()),
            schedule_reads: None,
        }
    }

    /// Whether this node runs checks (and so keeps local history).
    pub fn runs_checks(&self) -> bool {
        self.telemetry.is_some()
    }

    /// This node's clock, in Unix milliseconds.
    pub fn now_ms(&self) -> i64 {
        self.clock.now().0
    }

    pub async fn health(&self, id: MonitorId) -> Result<MonitorHealthView, AppError> {
        let view = self.monitors.get(id).await?;
        self.health_of(&view).await
    }

    /// Health of an already-read monitor (so callers that need the view too read it once).
    pub(crate) async fn health_of(
        &self,
        view: &MonitorView,
    ) -> Result<MonitorHealthView, AppError> {
        let id = view.identity.monitor_id;
        let spec = readable_spec(view)?;
        let states = ok_rows(self.state.probe_states(id).await.map_err(storage)?);
        let pings = ok_rows(self.state.heartbeat_pings(id).await.map_err(storage)?);
        let now_ms = self.now_ms();
        let reads = Reads {
            liveness: &(self.liveness)(),
            covered: &(self.maintenance)(now_ms),
            now_ms,
        };
        Ok(self.assess(view, spec, &states, &pings, &reads))
    }

    /// Live monitors in id order (like the monitor listing), each with its health.
    pub async fn health_page(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<(Vec<MonitorHealthView>, Option<String>), AppError> {
        let (views, next) = self
            .monitors
            .list(after, limit, MonitorFilter::default())
            .await?;
        Ok((self.assess_all(&views).await?, next))
    }

    /// Every live monitor with its health: one read of all probe states and pings, one of
    /// liveness and maintenance, the same assessment as [`MonitoringService::health_page`].
    pub async fn all_health(&self) -> Result<Vec<MonitorHealthView>, AppError> {
        self.assess_all(&self.all_views().await?).await
    }

    /// Counts of every live monitor, from the same single pass as [`all_health`](Self::all_health).
    pub async fn summary(&self) -> Result<MonitorSummary, AppError> {
        let views = self.all_views().await?;
        let mut out = MonitorSummary {
            total: views.len() as u32,
            ..Default::default()
        };
        for view in &views {
            if !view.conflicts.is_empty() {
                out.conflicted += 1;
            }
            if let Some(spec) = view.head.spec() {
                if spec.enabled {
                    out.enabled += 1;
                } else {
                    out.disabled += 1;
                }
                *out.by_type.entry(spec.check.monitor_type()).or_default() += 1;
            }
        }
        for h in self.assess_all(&views).await? {
            *out.by_health.entry(h.health.state).or_default() += 1;
        }
        Ok(out)
    }

    async fn all_views(&self) -> Result<Vec<MonitorView>, AppError> {
        let mut views = Vec::new();
        let mut after = None;
        loop {
            let (page, next) = self
                .monitors
                .list(after, ALL_HEALTH_PAGE, MonitorFilter::default())
                .await?;
            views.extend(page);
            match next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        Ok(views)
    }

    async fn assess_all(&self, views: &[MonitorView]) -> Result<Vec<MonitorHealthView>, AppError> {
        let mut states: BTreeMap<MonitorId, Vec<ProbeState>> = BTreeMap::new();
        for s in ok_rows(self.state.all_probe_states().await.map_err(storage)?) {
            states.entry(s.monitor_id).or_default().push(s);
        }
        let mut pings: BTreeMap<MonitorId, Vec<HeartbeatPing>> = BTreeMap::new();
        for p in ok_rows(self.state.all_heartbeat_pings().await.map_err(storage)?) {
            pings.entry(p.monitor_id).or_default().push(p);
        }
        let now_ms = self.now_ms();
        let reads = Reads {
            liveness: &(self.liveness)(),
            covered: &(self.maintenance)(now_ms),
            now_ms,
        };
        Ok(views
            .iter()
            .filter_map(|view| {
                let spec = readable_spec(view).ok()?;
                let id = view.identity.monitor_id;
                Some(self.assess(
                    view,
                    spec,
                    states.get(&id).map_or(&[][..], Vec::as_slice),
                    pings.get(&id).map_or(&[][..], Vec::as_slice),
                    &reads,
                ))
            })
            .collect())
    }

    fn assess(
        &self,
        view: &MonitorView,
        spec: &MonitorSpec,
        states: &[ProbeState],
        pings: &[HeartbeatPing],
        reads: &Reads<'_>,
    ) -> MonitorHealthView {
        let health = aggregate(
            spec,
            &HealthInputs {
                states,
                liveness: reads.liveness,
                last_ping_ms: pings.iter().map(|p| p.last_ping_at_ms).max(),
                now_ms: reads.now_ms,
                in_maintenance: reads.covered.contains(&view.identity.monitor_id),
            },
        );
        MonitorHealthView {
            monitor_id: view.identity.monitor_id,
            name: spec.name.clone(),
            monitor_type: spec.check.monitor_type(),
            revision_id: view.head.revision_id,
            health,
        }
    }

    fn telemetry(&self) -> Result<&TelemetryStore, AppError> {
        self.telemetry.as_ref().ok_or_else(|| {
            AppError::NotApplicable("this node does not run checks, so it keeps no history".into())
        })
    }

    /// This node's observations of a monitor, newest first.
    pub async fn observations(
        &self,
        id: MonitorId,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<Observation>, AppError> {
        self.monitors.get(id).await?;
        self.telemetry()?
            .observations(id, before, limit)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))
    }

    /// This node's uptime of a monitor since `since_ms` (whole hours).
    pub async fn uptime(&self, id: MonitorId, since_ms: i64) -> Result<Uptime, AppError> {
        self.monitors.get(id).await?;
        self.telemetry()?
            .uptime(id, since_ms)
            .await
            .map_err(|e| AppError::Internal(e.to_string()))
    }

    /// Issues a new ping token for a heartbeat monitor (the old one stops working). The
    /// token is returned once; only its SHA-256 is stored.
    pub async fn issue_heartbeat_token(&self, id: MonitorId) -> Result<String, AppError> {
        let view = self.monitors.get(id).await?;
        let spec = readable_spec(&view)?;
        if !matches!(spec.check, CheckSpec::Heartbeat(_)) {
            return Err(AppError::NotApplicable(
                "only heartbeat monitors take pings".into(),
            ));
        }
        let mut secret = [0u8; 32];
        rand::fill(&mut secret);
        let token = format!(
            "{HEARTBEAT_TOKEN_PREFIX}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret)
        );
        // Strictly newer than every earlier token, whatever the clocks of their issuers.
        let newest = ok_rows(self.state.heartbeat_tokens(id).await.map_err(storage)?)
            .iter()
            .map(|t| t.issued_at.0)
            .max()
            .unwrap_or(0);
        let issued_at = self.clock.now().0.max(newest + 1);
        self.state
            .apply_monitoring(&[MonitoringWrite::InsertHeartbeatToken(HeartbeatToken {
                token_hash: hash(&token),
                monitor_id: id,
                issued_by: self.node_id,
                issued_at: TimestampMs(issued_at),
            })])
            .await
            .map_err(storage)?;
        Ok(token)
    }

    /// Records a ping. Unknown and superseded tokens are `NotFound`.
    pub async fn ping(&self, token: &str) -> Result<MonitorId, AppError> {
        if !token.starts_with(HEARTBEAT_TOKEN_PREFIX) || token.len() > 128 {
            return Err(AppError::NotFound);
        }
        let Some(Ok(record)) = self
            .state
            .heartbeat_token(&hash(token))
            .await
            .map_err(storage)?
        else {
            return Err(AppError::NotFound);
        };
        let tokens = ok_rows(
            self.state
                .heartbeat_tokens(record.monitor_id)
                .await
                .map_err(storage)?,
        );
        if current_token(&tokens) != Some(&record) {
            return Err(AppError::NotFound);
        }
        // Only a live heartbeat monitor takes pings (a deleted one's token stops working).
        let view = self
            .monitors
            .get(record.monitor_id)
            .await
            .map_err(|e| match e {
                AppError::Deleted { .. } => AppError::NotFound,
                other => other,
            })?;
        let window_ms = match &readable_spec(&view)?.check {
            CheckSpec::Heartbeat(h) => {
                (i64::from(view_interval(&view)) + i64::from(h.grace_secs)) * 1000
            }
            _ => return Err(AppError::NotFound),
        };
        // Writes are throttled, but never so much that a ping on time would not count: at most
        // a quarter of the monitor's window between writes.
        let every = PING_WRITE_EVERY_MS.min(window_ms / 4);
        let now = self.clock.now().0;
        let due = self
            .ping_writes
            .lock()
            .map_err(|_| AppError::Internal("ping lock poisoned".into()))?
            .get(&record.monitor_id)
            .is_none_or(|at| now - at >= every);
        if due {
            self.state
                .apply_monitoring(&[MonitoringWrite::PutHeartbeatPing(HeartbeatPing {
                    monitor_id: record.monitor_id,
                    node_id: self.node_id,
                    last_ping_at_ms: now,
                })])
                .await
                .map_err(storage)?;
            // Recorded only once written, so a failed write is retried by the next ping.
            self.ping_writes
                .lock()
                .map_err(|_| AppError::Internal("ping lock poisoned".into()))?
                .insert(record.monitor_id, now);
        }
        Ok(record.monitor_id)
    }
}

pub(crate) fn readable_spec(view: &MonitorView) -> Result<&MonitorSpec, AppError> {
    match &view.head.body {
        RevisionBody::Spec { spec, .. } => Ok(spec),
        RevisionBody::Tombstone => Err(AppError::NotFound),
        RevisionBody::Unsupported { spec_version, .. } => Err(AppError::Unsupported {
            spec_version: *spec_version,
        }),
        RevisionBody::Unreadable { spec_version, .. } => Err(AppError::Unsupported {
            spec_version: *spec_version,
        }),
    }
}

fn view_interval(view: &MonitorView) -> u32 {
    readable_spec(view).map_or(0, |s| s.interval_secs)
}

pub(crate) fn ok_rows<T>(rows: Vec<meshuptime_storage::Loaded<T>>) -> Vec<T> {
    rows.into_iter().filter_map(Result::ok).collect()
}

pub fn hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}
