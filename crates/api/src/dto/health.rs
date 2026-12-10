//! Monitor health, this node's history and heartbeats.

use super::monitor::PolicyModeDto;
use super::rfc3339;
use meshuptime_application::{MonitorHealthView, ScheduleView};
use meshuptime_domain::monitor::{
    Exclusion, HealthReason, HealthState, LastRun, Observation, ProbeAssessment, ProbeVerdict,
};
use meshuptime_domain::time::TimestampMs;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// Health as this node computes it from every probe node's latest verdict (spec §16).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MonitorHealthResponse {
    pub monitor_id: Uuid,
    pub name: String,
    /// `http`, `tcp`, `dns`, `tls` or `heartbeat`.
    pub monitor_type: String,
    /// The revision health is computed for: verdicts about other revisions do not count.
    pub revision_id: Uuid,
    /// `operational`, `degraded`, `down`, `unknown`, `maintenance` or `paused`.
    pub state: String,
    /// Why the state is `unknown`: `no_observations`, `stale`, `probe_errors`, `partitioned`,
    /// `revision_pending`, `insufficient_data` or `awaiting_first_ping`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Fresh verdicts that counted, and how many of them were down.
    pub counted: u16,
    pub failing: u16,
    /// Every probe node's verdict, counted or not (and why not).
    pub probes: Vec<ProbeResponse>,
    /// One-runner monitors: the newest run, which decides health. Absent when none is fresh.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<LastRunResponse>,
}

/// A probe node's published verdict on a monitor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum VerdictDto {
    Up,
    Down,
    /// The node could not check.
    ProbeError,
    /// One-runner monitors: the node checked, but the streak has not decided yet.
    Pending,
}

impl From<ProbeVerdict> for VerdictDto {
    fn from(v: ProbeVerdict) -> Self {
        match v {
            ProbeVerdict::Up => VerdictDto::Up,
            ProbeVerdict::Down => VerdictDto::Down,
            ProbeVerdict::ProbeError => VerdictDto::ProbeError,
            ProbeVerdict::Pending => VerdictDto::Pending,
        }
    }
}

/// The newest run of a one-runner monitor (the chain head).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LastRunResponse {
    pub node_id: Uuid,
    /// The check window the run was for.
    pub window_start: String,
    pub verdict: VerdictDto,
    pub observed_at: String,
}

impl From<&LastRun> for LastRunResponse {
    fn from(r: &LastRun) -> Self {
        LastRunResponse {
            node_id: r.node_id.as_uuid(),
            window_start: rfc3339(TimestampMs(r.window_start_ms)),
            verdict: r.verdict.into(),
            observed_at: rfc3339(TimestampMs(r.observed_at_ms)),
        }
    }
}

/// Where a monitor's checks run, as this node sees the mesh.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MonitorScheduleResponse {
    pub monitor_id: Uuid,
    /// The monitor's `policy.mode`.
    pub mode: PolicyModeDto,
    /// The nodes that can run the monitor, best first (for `replicated`, `regions` and
    /// `all_eligible`: the assigned nodes).
    pub rank: Vec<ScheduleNode>,
    /// False while this node is still learning which peers are alive; the rank may be short.
    pub settled: bool,
    /// The current check window and the next three. One-runner modes name the owner of each.
    /// The other modes have no owner, and their windows are indicative: they sit on the
    /// monitor's shared phase, while each assigned node runs every window at a phase of its own.
    pub windows: Vec<ScheduleWindow>,
    /// The nodes that run every window under `replicated`, `regions` and `all_eligible`.
    pub assigned: Vec<Uuid>,
    /// One-runner modes: the newest run, which decides health.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_run: Option<LastRunResponse>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ScheduleNode {
    pub node_id: Uuid,
    /// The registered name, or the node id when the node has not registered.
    pub name: String,
    pub region: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ScheduleWindow {
    /// When the window opens.
    pub start: String,
    /// The node that runs this window; null when no node can, or when every assigned node does.
    pub owner: Option<Uuid>,
}

impl From<&ScheduleView> for MonitorScheduleResponse {
    fn from(v: &ScheduleView) -> Self {
        MonitorScheduleResponse {
            monitor_id: v.monitor_id.as_uuid(),
            mode: PolicyModeDto::from(&v.policy),
            rank: v
                .rank
                .iter()
                .map(|n| ScheduleNode {
                    node_id: n.node_id.as_uuid(),
                    name: n.name.clone(),
                    region: n.region.clone(),
                })
                .collect(),
            settled: v.settled,
            windows: v
                .windows
                .iter()
                .map(|w| ScheduleWindow {
                    start: rfc3339(TimestampMs(w.start_ms)),
                    owner: w.owner.map(|o| o.as_uuid()),
                })
                .collect(),
            assigned: v.assigned.iter().map(|n| n.as_uuid()).collect(),
            last_run: v.last_run.as_ref().map(LastRunResponse::from),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ProbeResponse {
    pub node_id: Uuid,
    pub region: String,
    /// `up`, `down`, `probe_error` (the node could not check) or `pending` (one-runner
    /// monitors: the node checked, but the failure or recovery streak has not decided yet).
    pub verdict: String,
    pub observed_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u32>,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub message: String,
    /// Why this verdict did not count: `other_revision`, `stale`, `partitioned`,
    /// `probe_error`, `pending` or `superseded` (one-runner monitors: a newer run decides).
    /// Absent when it counted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub excluded: Option<String>,
}

fn state_str(s: HealthState) -> &'static str {
    s.as_str()
}

fn reason_str(r: HealthReason) -> &'static str {
    match r {
        HealthReason::NoObservations => "no_observations",
        HealthReason::Stale => "stale",
        HealthReason::ProbeErrors => "probe_errors",
        HealthReason::Partitioned => "partitioned",
        HealthReason::RevisionPending => "revision_pending",
        HealthReason::InsufficientData => "insufficient_data",
        HealthReason::AwaitingFirstPing => "awaiting_first_ping",
    }
}

fn exclusion_str(e: Exclusion) -> &'static str {
    match e {
        Exclusion::OtherRevision => "other_revision",
        Exclusion::Stale => "stale",
        Exclusion::Partitioned => "partitioned",
        Exclusion::ProbeError => "probe_error",
        Exclusion::Pending => "pending",
        Exclusion::Superseded => "superseded",
    }
}

fn verdict_str(v: ProbeVerdict) -> &'static str {
    v.as_str()
}

impl From<&ProbeAssessment> for ProbeResponse {
    fn from(p: &ProbeAssessment) -> Self {
        ProbeResponse {
            node_id: p.node_id.as_uuid(),
            region: p.region.clone(),
            verdict: verdict_str(p.verdict).to_string(),
            observed_at: rfc3339(TimestampMs(p.observed_at_ms)),
            latency_ms: p.latency_ms,
            message: p.message.clone(),
            excluded: p.excluded.map(|e| exclusion_str(e).to_string()),
        }
    }
}

impl From<&MonitorHealthView> for MonitorHealthResponse {
    fn from(v: &MonitorHealthView) -> Self {
        MonitorHealthResponse {
            monitor_id: v.monitor_id.as_uuid(),
            name: v.name.clone(),
            monitor_type: v.monitor_type.as_str().to_string(),
            revision_id: v.revision_id.as_uuid(),
            state: state_str(v.health.state).to_string(),
            reason: v.health.reason.map(|r| reason_str(r).to_string()),
            counted: v.health.counted,
            failing: v.health.failing,
            probes: v.health.probes.iter().map(ProbeResponse::from).collect(),
            last_run: v.health.last_run.as_ref().map(LastRunResponse::from),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MonitorHealthPage {
    pub items: Vec<MonitorHealthResponse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HealthPageQuery {
    /// Page size, 1–200 (default 50).
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
}

/// One check this node made.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ObservationResponse {
    /// The logical observation id (monitor, revision, node, window).
    pub id: String,
    pub revision_id: Uuid,
    pub window_start: String,
    pub started_at: String,
    /// `up`, `down` or `probe_error`.
    pub outcome: String,
    /// Why it was not up, e.g. `timeout`, `http_status`, `target_refused`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    #[serde(skip_serializing_if = "String::is_empty", default)]
    pub message: String,
}

impl From<&Observation> for ObservationResponse {
    fn from(o: &Observation) -> Self {
        ObservationResponse {
            id: o.id.to_string(),
            revision_id: o.revision_id.as_uuid(),
            window_start: rfc3339(TimestampMs(o.window_start_ms)),
            started_at: rfc3339(TimestampMs(o.started_at_ms)),
            outcome: o.outcome.kind().to_string(),
            failure: o.outcome.failure().map(str::to_string),
            latency_ms: o.latency_ms,
            status: o.status,
            message: o.message.clone(),
        }
    }
}

/// This node's observations, newest first. Other nodes keep their own history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ObservationPage {
    /// The node whose history this is.
    pub node_id: Uuid,
    pub items: Vec<ObservationResponse>,
    /// Pass as `before` for the next page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before: Option<i64>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ObservationQuery {
    /// Page size, 1–200 (default 50).
    pub limit: Option<u32>,
    /// `next_before` from the previous page (a window start, Unix milliseconds).
    pub before: Option<i64>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct UptimeQuery {
    /// Hours to look back, 1–9600 (400 days; default 24).
    pub hours: Option<u32>,
}

/// This node's uptime of a monitor: up / (up + down) over its checks. Checks this node could
/// not perform (`probe_errors`) never count.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct UptimeResponse {
    pub node_id: Uuid,
    pub since: String,
    pub up: u64,
    pub down: u64,
    pub probe_errors: u64,
    /// Absent when nothing was observed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_avg_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_max_ms: Option<u32>,
}

/// A heartbeat monitor's ping token, shown once.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct HeartbeatTokenResponse {
    pub token: String,
    /// Send `POST` (or `GET`) here from the job being monitored, on any node.
    pub ping_path: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PingResponse {
    pub monitor_id: Uuid,
}
