//! Monitor health (spec §16): a deterministic function of the per-node probe verdicts,
//! the monitor's health policy, this node's view of liveness, and the time. Computed on
//! read; never materialized, so competing writers cannot make it oscillate.

use crate::ids::{MonitorId, NodeId, RevisionId};
use crate::liveness::Liveness;
use crate::monitor::spec::{CheckSpec, MonitorSpec};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

/// How often a probe node re-publishes an unchanged verdict, so others can tell it is fresh.
pub const PROBE_STATE_REFRESH_SECS: u32 = 60;
pub const MAX_PROBE_MESSAGE_CHARS: usize = 256;

/// When fresh per-node verdicts make a monitor down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthRule {
    /// Any fresh verdict down.
    Any,
    /// More than half of the fresh verdicts down.
    #[default]
    Majority,
    /// Every fresh verdict down.
    All,
    /// Every fresh verdict in one of `regions` down.
    Regions,
}

impl HealthRule {
    pub fn as_str(&self) -> &'static str {
        match self {
            HealthRule::Any => "any",
            HealthRule::Majority => "majority",
            HealthRule::All => "all",
            HealthRule::Regions => "regions",
        }
    }
}

fn two() -> u8 {
    2
}

fn one() -> u16 {
    1
}

/// A monitor's health policy (spec §16), part of its spec (spec version 2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HealthPolicy {
    #[serde(default)]
    pub rule: HealthRule,
    /// The regions the `regions` rule watches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regions: Vec<String>,
    /// Consecutive target failures before a probe node calls the target down.
    #[serde(default = "two")]
    pub fail_after: u8,
    /// Consecutive successes before a probe node calls it up again.
    #[serde(default = "two")]
    pub recover_after: u8,
    /// Fresh verdicts needed to decide at all.
    #[serde(default = "one")]
    pub min_fresh: u16,
    /// How old a verdict may be and still count; default three refresh periods (or intervals).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness_secs: Option<u32>,
}

impl Default for HealthPolicy {
    fn default() -> Self {
        HealthPolicy {
            rule: HealthRule::Majority,
            regions: Vec::new(),
            fail_after: 2,
            recover_after: 2,
            min_fresh: 1,
            freshness_secs: None,
        }
    }
}

impl HealthPolicy {
    pub fn is_default(&self) -> bool {
        *self == HealthPolicy::default()
    }
}

/// One probe node's current verdict on a monitor; that node is the row's only writer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeVerdict {
    Up,
    Down,
    /// The node cannot check (policy, resolver, capacity): no evidence either way.
    ProbeError,
    /// One-runner monitors only: the node observed the target, but the streak it carries has
    /// not reached a verdict yet (for example a first failure). Never counts as up or down;
    /// the next window's owner continues the streak from it. Older builds quarantine it.
    Pending,
}

impl ProbeVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProbeVerdict::Up => "up",
            ProbeVerdict::Down => "down",
            ProbeVerdict::ProbeError => "probe_error",
            ProbeVerdict::Pending => "pending",
        }
    }
}

impl FromStr for ProbeVerdict {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "up" => Ok(ProbeVerdict::Up),
            "down" => Ok(ProbeVerdict::Down),
            "probe_error" => Ok(ProbeVerdict::ProbeError),
            "pending" => Ok(ProbeVerdict::Pending),
            other => Err(format!("unknown verdict: {other}")),
        }
    }
}

impl fmt::Display for ProbeVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The replicated row `probe_states` (monitor, node).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeState {
    pub monitor_id: MonitorId,
    pub node_id: NodeId,
    pub region: String,
    pub revision_id: RevisionId,
    pub verdict: ProbeVerdict,
    /// When the node last observed the monitor (its clock).
    pub observed_at_ms: i64,
    /// Consecutive observations agreeing with the verdict.
    pub consecutive: u32,
    pub latency_ms: Option<u32>,
    /// A short description of the last failure (at most 256 characters).
    pub message: String,
    /// [`probe_fingerprint`] of what the node checked: verdicts count for any revision that
    /// checks the same thing (a rename or a new health policy keeps them).
    pub fingerprint: String,
    /// Start of the window the streak below was counted in; 0 for rows from before the chain.
    pub window_start_ms: i64,
    /// The streak counters carried from node to node (schema 6).
    pub failures: u32,
    pub successes: u32,
    pub errors: u32,
    /// The tracker's target verdict, distinct from the published `verdict` (which can be
    /// `probe_error`).
    pub target: Option<ProbeVerdict>,
}

/// What a check probes: its target and assertions, and its timeout. Revisions that differ
/// only in name, interval, placement or health policy probe the same thing.
pub fn probe_fingerprint(spec: &MonitorSpec) -> String {
    use sha2::{Digest, Sha256};
    let probed = serde_json::to_string(&(&spec.check, spec.timeout_ms)).unwrap_or_default();
    hex::encode(&Sha256::digest(probed.as_bytes())[..8])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthState {
    Operational,
    Degraded,
    Down,
    Unknown,
    /// An active maintenance window covers the monitor (a disabled monitor stays `paused`).
    Maintenance,
    Paused,
}

impl HealthState {
    pub fn as_str(&self) -> &'static str {
        match self {
            HealthState::Operational => "operational",
            HealthState::Degraded => "degraded",
            HealthState::Down => "down",
            HealthState::Unknown => "unknown",
            HealthState::Maintenance => "maintenance",
            HealthState::Paused => "paused",
        }
    }
}

/// Why health is `unknown` (spec §16 distinguishes these from a target failure).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HealthReason {
    /// No probe node has reported on this monitor.
    NoObservations,
    /// Every verdict is older than the freshness window.
    Stale,
    /// The reporting probes cannot check (monitoring infrastructure failure).
    ProbeErrors,
    /// The reporting probe nodes are down or departed (network partition, from here).
    Partitioned,
    /// Probes have not reported on what the current revision checks yet.
    RevisionPending,
    /// Fewer fresh verdicts than the policy requires, none in the watched regions, or only
    /// `pending` ones (a streak that has not decided yet).
    InsufficientData,
    /// A heartbeat monitor that has never been pinged.
    AwaitingFirstPing,
}

/// Why a verdict did not count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Exclusion {
    OtherRevision,
    Stale,
    Partitioned,
    ProbeError,
    /// The node's streak has not reached a verdict yet.
    Pending,
    /// One-runner monitors: a newer run (the chain head) decides health instead.
    Superseded,
}

/// The newest run of a one-runner monitor (the chain head), whatever its verdict.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastRun {
    pub node_id: NodeId,
    pub window_start_ms: i64,
    pub verdict: ProbeVerdict,
    pub observed_at_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeAssessment {
    pub node_id: NodeId,
    pub region: String,
    pub verdict: ProbeVerdict,
    pub observed_at_ms: i64,
    pub latency_ms: Option<u32>,
    pub message: String,
    /// `None` when the verdict counted.
    pub excluded: Option<Exclusion>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorHealth {
    pub state: HealthState,
    pub reason: Option<HealthReason>,
    /// Fresh verdicts that counted, and how many of them were down.
    pub counted: u16,
    pub failing: u16,
    /// Every probe row, ordered by node id.
    pub probes: Vec<ProbeAssessment>,
    /// One-runner monitors: the chain head, when there is a fresh one.
    pub last_run: Option<LastRun>,
}

pub struct HealthInputs<'a> {
    pub states: &'a [ProbeState],
    /// This node's view of its peers; nodes missing from it count as reachable.
    pub liveness: &'a BTreeMap<NodeId, Liveness>,
    /// The newest heartbeat ping any node received (heartbeat monitors).
    pub last_ping_ms: Option<i64>,
    pub now_ms: i64,
    /// An in-progress, non-cancelled maintenance window covers the monitor.
    pub in_maintenance: bool,
}

/// How old a verdict may be and still count.
pub fn freshness_ms(spec: &MonitorSpec) -> i64 {
    match spec.health.freshness_secs {
        Some(secs) => i64::from(secs) * 1000,
        None => 3 * i64::from(spec.interval_secs.max(PROBE_STATE_REFRESH_SECS)) * 1000,
    }
}

/// The newest link of a one-runner monitor's chain before a window: the row the owner of the
/// window starting at `before_window` continues the streak from (and, with `i64::MAX`, the
/// row health reads). A row counts when it is about `fingerprint`, is for an earlier window
/// (`window_start_ms < before_window`) and was observed at or after `fresh_after_ms`; the
/// newest is the greatest (`window_start_ms`, `observed_at_ms`, `node_id`). Rows from before
/// the chain (window 0) lose to every chain row.
pub fn chain_head<'a>(
    rows: &'a [ProbeState],
    fingerprint: &str,
    before_window: i64,
    fresh_after_ms: i64,
) -> Option<&'a ProbeState> {
    rows.iter()
        .filter(|r| {
            r.fingerprint == fingerprint
                && r.window_start_ms < before_window
                && r.observed_at_ms >= fresh_after_ms
        })
        .max_by_key(|r| (r.window_start_ms, r.observed_at_ms, r.node_id))
}

pub fn aggregate(spec: &MonitorSpec, inputs: &HealthInputs<'_>) -> MonitorHealth {
    let mut health = judge(spec, inputs);
    // A maintenance window overrides the verdict (the probe assessments stay), but never a
    // disabled monitor's `paused`.
    if inputs.in_maintenance && health.state != HealthState::Paused {
        health.state = HealthState::Maintenance;
        health.reason = None;
    }
    health
}

fn judge(spec: &MonitorSpec, inputs: &HealthInputs<'_>) -> MonitorHealth {
    let decided = |state, reason| MonitorHealth {
        state,
        reason,
        counted: 0,
        failing: 0,
        probes: Vec::new(),
        last_run: None,
    };
    if !spec.enabled {
        return decided(HealthState::Paused, None);
    }
    if let CheckSpec::Heartbeat(check) = &spec.check {
        let window = (i64::from(spec.interval_secs) + i64::from(check.grace_secs)) * 1000;
        return match inputs.last_ping_ms {
            None => decided(HealthState::Unknown, Some(HealthReason::AwaitingFirstPing)),
            Some(at) if inputs.now_ms - at <= window => decided(HealthState::Operational, None),
            Some(_) => decided(HealthState::Down, None),
        };
    }

    let fresh_window = freshness_ms(spec);
    let probed = probe_fingerprint(spec);
    let one_runner = spec.policy.one_runner();
    // One-runner monitors: the newest fresh row on the current fingerprint is the verdict.
    let head = one_runner
        .then(|| {
            chain_head(
                inputs.states,
                &probed,
                i64::MAX,
                inputs.now_ms - fresh_window,
            )
        })
        .flatten();
    let mut probes: Vec<ProbeAssessment> = inputs
        .states
        .iter()
        .map(|s| {
            let excluded = if s.fingerprint != probed {
                Some(Exclusion::OtherRevision)
            } else if inputs.now_ms - s.observed_at_ms > fresh_window {
                Some(Exclusion::Stale)
            } else if one_runner && !head.is_some_and(|h| std::ptr::eq(h, s)) {
                Some(Exclusion::Superseded)
            } else if !one_runner
                && matches!(
                    inputs.liveness.get(&s.node_id),
                    Some(Liveness::Down | Liveness::Left)
                )
            {
                Some(Exclusion::Partitioned)
            } else if s.verdict == ProbeVerdict::ProbeError {
                Some(Exclusion::ProbeError)
            } else if s.verdict == ProbeVerdict::Pending {
                Some(Exclusion::Pending)
            } else {
                None
            };
            ProbeAssessment {
                node_id: s.node_id,
                region: s.region.clone(),
                verdict: s.verdict,
                observed_at_ms: s.observed_at_ms,
                latency_ms: s.latency_ms,
                message: s.message.clone(),
                excluded,
            }
        })
        .collect();
    probes.sort_by_key(|p| p.node_id);

    let counted: Vec<&ProbeAssessment> = probes.iter().filter(|p| p.excluded.is_none()).collect();
    let down = counted
        .iter()
        .filter(|p| p.verdict == ProbeVerdict::Down)
        .count();
    let total = counted.len();
    let finish = |state, reason| MonitorHealth {
        state,
        reason,
        counted: u16::try_from(total).unwrap_or(u16::MAX),
        failing: u16::try_from(down).unwrap_or(u16::MAX),
        probes: probes.clone(),
        last_run: head.map(|h| LastRun {
            node_id: h.node_id,
            window_start_ms: h.window_start_ms,
            verdict: h.verdict,
            observed_at_ms: h.observed_at_ms,
        }),
    };

    if total == 0 {
        let has = |e| probes.iter().any(|p| p.excluded == Some(e));
        let reason = if probes.is_empty() {
            HealthReason::NoObservations
        } else if has(Exclusion::Partitioned) {
            HealthReason::Partitioned
        } else if has(Exclusion::ProbeError) {
            HealthReason::ProbeErrors
        } else if has(Exclusion::Pending) {
            // Observed, but no streak has decided yet.
            HealthReason::InsufficientData
        } else if has(Exclusion::Stale) {
            HealthReason::Stale
        } else {
            HealthReason::RevisionPending
        };
        return finish(HealthState::Unknown, Some(reason));
    }
    if one_runner {
        // One verdict decides: the rule and `min_fresh` do not apply.
        let state = if down > 0 {
            HealthState::Down
        } else {
            HealthState::Operational
        };
        return finish(state, None);
    }
    if total < usize::from(spec.health.min_fresh) {
        return finish(HealthState::Unknown, Some(HealthReason::InsufficientData));
    }
    let is_down = match spec.health.rule {
        HealthRule::Any => down >= 1,
        HealthRule::Majority => down * 2 > total,
        HealthRule::All => down == total,
        HealthRule::Regions => {
            let mut watched = 0;
            let mut failed = false;
            for region in &spec.health.regions {
                let in_region: Vec<_> = counted.iter().filter(|p| &p.region == region).collect();
                if in_region.is_empty() {
                    continue;
                }
                watched += 1;
                failed |= in_region.iter().all(|p| p.verdict == ProbeVerdict::Down);
            }
            if watched == 0 {
                return finish(HealthState::Unknown, Some(HealthReason::InsufficientData));
            }
            failed
        }
    };
    let state = if is_down {
        HealthState::Down
    } else if down > 0 {
        HealthState::Degraded
    } else {
        HealthState::Operational
    };
    finish(state, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{MonitorId, NodeId, RevisionId};
    use crate::liveness::Liveness;
    use crate::monitor::spec::tests::sample_spec;
    use std::collections::BTreeMap;
    use uuid::Uuid;

    const NOW: i64 = 1_800_000_000_000;

    fn node(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    fn head() -> RevisionId {
        RevisionId::from_uuid(Uuid::from_u128(77))
    }

    fn state(n: u128, region: &str, verdict: ProbeVerdict, age_ms: i64) -> ProbeState {
        ProbeState {
            monitor_id: MonitorId::from_uuid(Uuid::from_u128(1)),
            node_id: node(n),
            region: region.into(),
            revision_id: head(),
            verdict,
            observed_at_ms: NOW - age_ms,
            consecutive: 3,
            latency_ms: Some(12),
            message: String::new(),
            fingerprint: probe_fingerprint(&sample_spec()),
            window_start_ms: 0,
            failures: 0,
            successes: 0,
            errors: 0,
            target: None,
        }
    }

    fn health(
        spec: &MonitorSpec,
        states: &[ProbeState],
        liveness: &BTreeMap<NodeId, Liveness>,
    ) -> MonitorHealth {
        aggregate(
            spec,
            &HealthInputs {
                states,
                liveness,
                last_ping_ms: None,
                now_ms: NOW,
                in_maintenance: false,
            },
        )
    }

    fn with_rule(rule: HealthRule, regions: &[&str]) -> MonitorSpec {
        let mut spec = sample_spec();
        spec.health.rule = rule;
        spec.health.regions = regions.iter().map(|r| r.to_string()).collect();
        spec
    }

    use ProbeVerdict::{Down, Pending, ProbeError, Up};

    fn chain_row(n: u128, verdict: ProbeVerdict, window: i64, age_ms: i64) -> ProbeState {
        let mut s = state(n, "eu", verdict, age_ms);
        s.window_start_ms = window;
        s
    }

    fn one_runner_spec() -> MonitorSpec {
        let mut spec = sample_spec();
        spec.policy = crate::monitor::MonitoringPolicy::RoundRobin;
        spec
    }

    #[test]
    fn one_runner_health_is_the_chain_head() {
        let rows = [chain_row(1, Down, 7, 70_000), chain_row(2, Up, 8, 10_000)];
        let h = health(&one_runner_spec(), &rows, &BTreeMap::new());
        assert_eq!(h.state, HealthState::Operational);
        assert_eq!((h.counted, h.failing), (1, 0));
        let a = h.probes.iter().find(|p| p.node_id == node(1)).unwrap();
        assert_eq!(a.excluded, Some(Exclusion::Superseded));
        let last = h.last_run.unwrap();
        assert_eq!(last.node_id, node(2));
        assert_eq!(last.window_start_ms, 8);
        assert_eq!(last.verdict, Up);
        assert_eq!(last.observed_at_ms, NOW - 10_000);
    }

    #[test]
    fn one_runner_head_counts_even_if_its_node_is_down() {
        let rows = [chain_row(1, Down, 8, 10_000), chain_row(2, Up, 7, 70_000)];
        let liveness = BTreeMap::from([(node(1), Liveness::Down)]);
        let h = health(&one_runner_spec(), &rows, &liveness);
        assert_eq!(h.state, HealthState::Down);
        assert_eq!((h.counted, h.failing), (1, 1));
    }

    #[test]
    fn one_runner_stale_head_is_unknown_stale() {
        let spec = one_runner_spec();
        let age = freshness_ms(&spec) + 1;
        let rows = [chain_row(1, Up, 8, age), chain_row(2, Up, 7, age + 5)];
        let h = health(&spec, &rows, &BTreeMap::new());
        assert_eq!(h.state, HealthState::Unknown);
        assert_eq!(h.reason, Some(HealthReason::Stale));
        assert_eq!(h.counted, 0);
        assert!(h.last_run.is_none());
        assert!(
            h.probes
                .iter()
                .all(|p| p.excluded == Some(Exclusion::Stale))
        );
    }

    #[test]
    fn one_runner_pending_and_error_heads_are_unknown() {
        let spec = one_runner_spec();
        let rows = [chain_row(1, Up, 7, 70_000), chain_row(2, Pending, 8, 1_000)];
        let h = health(&spec, &rows, &BTreeMap::new());
        assert_eq!(h.state, HealthState::Unknown);
        assert_eq!(h.reason, Some(HealthReason::InsufficientData));
        assert_eq!(h.last_run.unwrap().verdict, Pending);
        let rows = [
            chain_row(1, Up, 7, 70_000),
            chain_row(2, ProbeError, 8, 1_000),
        ];
        let h = health(&spec, &rows, &BTreeMap::new());
        assert_eq!(h.state, HealthState::Unknown);
        assert_eq!(h.reason, Some(HealthReason::ProbeErrors));
    }

    #[test]
    fn one_runner_other_revision_rows_keep_their_reason() {
        let mut old = chain_row(1, Up, 9, 1_000);
        old.fingerprint = "other".into();
        let rows = [old, chain_row(2, Down, 8, 2_000)];
        let h = health(&one_runner_spec(), &rows, &BTreeMap::new());
        assert_eq!(h.state, HealthState::Down);
        let o = h.probes.iter().find(|p| p.node_id == node(1)).unwrap();
        assert_eq!(o.excluded, Some(Exclusion::OtherRevision));
    }

    #[test]
    fn health_survives_policy_switch() {
        // Pre-chain rows (window 0) from three nodes, all up and fresh.
        let rows = [
            state(1, "eu", Up, 30_000),
            state(2, "eu", Up, 10_000),
            state(3, "us", Up, 20_000),
        ];
        let h = health(&one_runner_spec(), &rows, &BTreeMap::new());
        assert_eq!(h.state, HealthState::Operational);
        assert_eq!(h.counted, 1);
        assert_eq!(h.last_run.unwrap().node_id, node(2));
    }

    #[test]
    fn aggregate_rules_table() {
        let none = BTreeMap::new();
        let three = |a, b, c| {
            vec![
                state(1, "eu", a, 0),
                state(2, "eu", b, 0),
                state(3, "us", c, 0),
            ]
        };
        let cases: Vec<(HealthRule, &[&str], Vec<ProbeState>, HealthState)> = vec![
            (
                HealthRule::Majority,
                &[],
                three(Up, Up, Up),
                HealthState::Operational,
            ),
            (
                HealthRule::Majority,
                &[],
                three(Down, Up, Up),
                HealthState::Degraded,
            ),
            (
                HealthRule::Majority,
                &[],
                three(Down, Down, Up),
                HealthState::Down,
            ),
            (HealthRule::Any, &[], three(Down, Up, Up), HealthState::Down),
            (
                HealthRule::All,
                &[],
                three(Down, Down, Up),
                HealthState::Degraded,
            ),
            (
                HealthRule::All,
                &[],
                three(Down, Down, Down),
                HealthState::Down,
            ),
            (
                HealthRule::Regions,
                &["eu"],
                three(Down, Down, Up),
                HealthState::Down,
            ),
            (
                HealthRule::Regions,
                &["us"],
                three(Down, Down, Up),
                HealthState::Degraded,
            ),
            (
                HealthRule::Regions,
                &["eu"],
                three(Down, Up, Up),
                HealthState::Degraded,
            ),
        ];
        for (rule, regions, states, expected) in cases {
            let got = health(&with_rule(rule, regions), &states, &none);
            assert_eq!(got.state, expected, "{rule:?} {regions:?} {states:?}");
        }
    }

    #[test]
    fn pending_rows_never_count() {
        let none = BTreeMap::new();
        let spec = sample_spec();
        assert_eq!("pending".parse::<ProbeVerdict>(), Ok(Pending));
        assert_eq!(Pending.to_string(), "pending");
        // Alone: nothing counts, and the streak has not decided yet.
        let h = health(&spec, &[state(1, "eu", Pending, 0)], &none);
        assert_eq!(
            (h.state, h.reason, h.counted, h.failing),
            (
                HealthState::Unknown,
                Some(HealthReason::InsufficientData),
                0,
                0
            )
        );
        assert_eq!(h.probes[0].excluded, Some(Exclusion::Pending));
        // Beside decided verdicts it counts as neither up nor down.
        let rows = vec![
            state(1, "eu", Up, 0),
            state(2, "eu", Pending, 0),
            state(3, "eu", Pending, 0),
        ];
        let h = health(&with_rule(HealthRule::All, &[]), &rows, &none);
        assert_eq!(
            (h.state, h.counted, h.failing),
            (HealthState::Operational, 1, 0)
        );
        let rows = vec![state(1, "eu", Down, 0), state(2, "eu", Pending, 0)];
        let h = health(&with_rule(HealthRule::All, &[]), &rows, &none);
        assert_eq!((h.state, h.counted, h.failing), (HealthState::Down, 1, 1));
        // Reason order: probe errors, then pending, then stale.
        let erroring = vec![state(1, "eu", ProbeError, 0), state(2, "eu", Pending, 0)];
        assert_eq!(
            health(&spec, &erroring, &none).reason,
            Some(HealthReason::ProbeErrors)
        );
        let stale = vec![
            state(1, "eu", Up, 10 * 60 * 60 * 1000),
            state(2, "eu", Pending, 0),
        ];
        assert_eq!(
            health(&spec, &stale, &none).reason,
            Some(HealthReason::InsufficientData)
        );
    }

    #[test]
    fn unknown_states_say_why() {
        let none = BTreeMap::new();
        let spec = sample_spec();
        let h = health(&spec, &[], &none);
        assert_eq!(
            (h.state, h.reason),
            (HealthState::Unknown, Some(HealthReason::NoObservations))
        );
        // Older than the freshness window: stale, never operational.
        let stale = vec![state(1, "eu", Up, 10 * 60 * 60 * 1000)];
        assert_eq!(
            health(&spec, &stale, &none).reason,
            Some(HealthReason::Stale)
        );
        // A probe that cannot check is not the target being down.
        let erroring = vec![state(1, "eu", ProbeError, 0)];
        let h = health(&spec, &erroring, &none);
        assert_eq!(
            (h.state, h.reason),
            (HealthState::Unknown, Some(HealthReason::ProbeErrors))
        );
        // A partitioned probe node is ignored, even if it last saw the target down.
        let liveness: BTreeMap<_, _> = [(node(1), Liveness::Down)].into_iter().collect();
        let gone = vec![state(1, "eu", Down, 0)];
        assert_eq!(
            health(&spec, &gone, &liveness).reason,
            Some(HealthReason::Partitioned)
        );
        // Verdicts about what an earlier revision checked wait for the current check.
        let mut old = state(1, "eu", Down, 0);
        old.fingerprint = "0000000000000000".into();
        assert_eq!(
            health(&spec, &[old], &none).reason,
            Some(HealthReason::RevisionPending)
        );
        // Fewer fresh verdicts than the policy requires.
        let mut strict = sample_spec();
        strict.health.min_fresh = 2;
        let one = vec![state(1, "eu", Up, 0)];
        assert_eq!(
            health(&strict, &one, &none).reason,
            Some(HealthReason::InsufficientData)
        );
    }

    #[test]
    fn a_new_revision_that_checks_the_same_thing_keeps_its_verdicts() {
        let none = BTreeMap::new();
        // Renamed, or its health policy changed: same check, so earlier verdicts still count.
        let mut renamed = sample_spec();
        renamed.name = "renamed".into();
        renamed.health.fail_after = 4;
        let mut row = state(1, "eu", Up, 0);
        row.revision_id = RevisionId::from_uuid(Uuid::from_u128(5));
        let h = health(&renamed, std::slice::from_ref(&row), &none);
        assert_eq!((h.state, h.counted), (HealthState::Operational, 1));
        // A different URL (or timeout) is a different check: wait for verdicts about it.
        let mut moved = sample_spec();
        moved.timeout_ms += 1;
        assert_eq!(
            health(&moved, &[row], &none).reason,
            Some(HealthReason::RevisionPending)
        );
        assert_ne!(probe_fingerprint(&moved), probe_fingerprint(&sample_spec()));
        assert_eq!(
            probe_fingerprint(&renamed),
            probe_fingerprint(&sample_spec())
        );
    }

    #[test]
    fn disabled_monitors_are_paused() {
        let mut spec = sample_spec();
        spec.enabled = false;
        let h = health(&spec, &[state(1, "eu", Down, 0)], &BTreeMap::new());
        assert_eq!(h.state, HealthState::Paused);
    }

    #[test]
    fn heartbeats_are_up_while_pings_arrive_within_interval_and_grace() {
        let mut spec = sample_spec();
        spec.check =
            crate::monitor::spec::CheckSpec::Heartbeat(crate::monitor::spec::HeartbeatCheck {
                grace_secs: 30,
            });
        spec.interval_secs = 60;
        let at = |last: Option<i64>| {
            aggregate(
                &spec,
                &HealthInputs {
                    states: &[],
                    liveness: &BTreeMap::new(),
                    last_ping_ms: last,
                    now_ms: NOW,
                    in_maintenance: false,
                },
            )
        };
        assert_eq!(at(None).state, HealthState::Unknown);
        assert_eq!(at(Some(NOW - 89_000)).state, HealthState::Operational);
        assert_eq!(at(Some(NOW - 91_000)).state, HealthState::Down);
    }

    #[test]
    fn freshness_defaults_to_three_refresh_periods() {
        let mut spec = sample_spec();
        spec.interval_secs = 30;
        assert_eq!(
            freshness_ms(&spec),
            3 * PROBE_STATE_REFRESH_SECS as i64 * 1000
        );
        spec.interval_secs = 600;
        assert_eq!(freshness_ms(&spec), 3 * 600 * 1000);
        spec.health.freshness_secs = Some(45);
        assert_eq!(freshness_ms(&spec), 45_000);
    }

    #[test]
    fn maintenance_overrides_down_but_not_paused() {
        let spec = sample_spec();
        let none = BTreeMap::new();
        let states = vec![state(1, "eu", Down, 0), state(2, "eu", Down, 0)];
        let at = |spec: &MonitorSpec, in_maintenance| {
            aggregate(
                spec,
                &HealthInputs {
                    states: &states,
                    liveness: &none,
                    last_ping_ms: None,
                    now_ms: NOW,
                    in_maintenance,
                },
            )
        };
        let plain = at(&spec, false);
        assert_eq!(plain.state, HealthState::Down);
        let covered = at(&spec, true);
        assert_eq!(covered.state, HealthState::Maintenance);
        assert_eq!(covered.reason, None);
        // The per-probe verdicts are still reported.
        assert_eq!(covered.probes, plain.probes);
        assert_eq!((covered.counted, covered.failing), (2, 2));
        // No data at all is covered too.
        let empty = aggregate(
            &spec,
            &HealthInputs {
                states: &[],
                liveness: &none,
                last_ping_ms: None,
                now_ms: NOW,
                in_maintenance: true,
            },
        );
        assert_eq!(empty.state, HealthState::Maintenance);
        // A disabled monitor stays paused.
        let mut disabled = sample_spec();
        disabled.enabled = false;
        assert_eq!(at(&disabled, true).state, HealthState::Paused);
    }

    /// A chain row: `node` ran the window starting at `window`, observed `age_ms` ago.
    fn link(n: u128, window: i64, age_ms: i64) -> ProbeState {
        let mut s = state(n, "eu", Up, age_ms);
        s.window_start_ms = window;
        s.successes = 1;
        s.target = Some(Up);
        s
    }

    const W: i64 = NOW - 60_000;

    #[test]
    fn chain_head_keeps_only_the_fingerprint() {
        let fp = probe_fingerprint(&sample_spec());
        let mut other = link(2, W + 10_000, 0);
        other.fingerprint = "0000000000000000".into();
        let rows = vec![link(1, W, 0), other];
        assert_eq!(
            chain_head(&rows, &fp, i64::MAX, 0).unwrap().node_id,
            node(1)
        );
        assert!(chain_head(&rows, "ffff", i64::MAX, 0).is_none());
    }

    #[test]
    fn chain_head_is_before_the_window_exclusive() {
        let fp = probe_fingerprint(&sample_spec());
        let rows = vec![link(1, W, 0), link(2, W + 10_000, 0)];
        // A row for the window itself (or a later one) is not before it.
        assert_eq!(
            chain_head(&rows, &fp, W + 10_000, 0).unwrap().node_id,
            node(1)
        );
        assert_eq!(
            chain_head(&rows, &fp, W + 10_001, 0).unwrap().node_id,
            node(2)
        );
        assert!(chain_head(&rows, &fp, W, 0).is_none());
    }

    #[test]
    fn chain_head_skips_rows_observed_before_the_freshness_bound() {
        let fp = probe_fingerprint(&sample_spec());
        let old = link(2, W + 10_000, 200_000);
        let rows = vec![link(1, W, 0), old.clone()];
        // Observed exactly at the bound still counts; a millisecond earlier does not.
        assert_eq!(
            chain_head(&rows, &fp, i64::MAX, old.observed_at_ms)
                .unwrap()
                .node_id,
            node(2)
        );
        assert_eq!(
            chain_head(&rows, &fp, i64::MAX, old.observed_at_ms + 1)
                .unwrap()
                .node_id,
            node(1)
        );
        assert!(chain_head(&rows, &fp, i64::MAX, NOW + 1).is_none());
    }

    #[test]
    fn chain_head_breaks_ties_by_observation_then_node() {
        let fp = probe_fingerprint(&sample_spec());
        // The same window: the later observation wins, then the higher node id.
        let rows = vec![link(3, W, 500), link(1, W, 100), link(2, W, 100)];
        assert_eq!(
            chain_head(&rows, &fp, i64::MAX, 0).unwrap().node_id,
            node(2)
        );
        let rows = vec![link(3, W, 500), link(1, W, 100)];
        assert_eq!(
            chain_head(&rows, &fp, i64::MAX, 0).unwrap().node_id,
            node(1)
        );
        // A pre-chain row (window 0) loses to any chain row, however recently observed.
        let mut pre_chain = state(4, "eu", Down, 0);
        pre_chain.observed_at_ms = NOW;
        let rows = vec![pre_chain.clone(), link(1, W, 100_000)];
        assert_eq!(
            chain_head(&rows, &fp, i64::MAX, 0).unwrap().node_id,
            node(1)
        );
        // Among pre-chain rows only, the newest observation is the head.
        let older = state(5, "eu", Up, 30_000);
        assert_eq!(
            chain_head(&[older, pre_chain], &fp, i64::MAX, 0)
                .unwrap()
                .node_id,
            node(4)
        );
    }
}
