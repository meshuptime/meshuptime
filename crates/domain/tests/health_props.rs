#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Health aggregation properties (spec §16): deterministic, order-independent, and never
//! "operational" on evidence that is stale or comes from probes that could not check.

use meshuptime_domain::ids::{MonitorId, NodeId, RevisionId};
use meshuptime_domain::liveness::Liveness;
use meshuptime_domain::monitor::{
    HealthInputs, HealthRule, HealthState, MonitorSpec, ProbeState, ProbeVerdict, aggregate,
    freshness_ms, probe_fingerprint,
};
use proptest::prelude::*;
use std::collections::BTreeMap;
use uuid::Uuid;

const NOW: i64 = 1_800_000_000_000;

fn spec(rule: HealthRule) -> MonitorSpec {
    let mut spec: MonitorSpec = serde_json::from_str(
        r#"{"name":"p","check":{"type":"tcp","host":"example.com","port":443},"interval_secs":60,"timeout_ms":1000,"enabled":true}"#,
    )
    .unwrap();
    spec.health.rule = rule;
    if rule == HealthRule::Regions {
        spec.health.regions = vec!["r0".into()];
    }
    spec
}

fn head() -> RevisionId {
    RevisionId::from_uuid(Uuid::from_u128(9))
}

#[derive(Clone, Debug)]
struct Row {
    node: u8,
    region: u8,
    verdict: u8,
    age_s: u32,
    current_revision: bool,
    live: u8,
}

fn row() -> impl Strategy<Value = Row> {
    (0u8..12, 0u8..3, 0u8..3, 0u32..2_000, any::<bool>(), 0u8..4).prop_map(
        |(node, region, verdict, age_s, current_revision, live)| Row {
            node,
            region,
            verdict,
            age_s,
            current_revision,
            live,
        },
    )
}

fn rule() -> impl Strategy<Value = HealthRule> {
    prop_oneof![
        Just(HealthRule::Any),
        Just(HealthRule::Majority),
        Just(HealthRule::All),
        Just(HealthRule::Regions),
    ]
}

fn build(rows: &[Row]) -> (Vec<ProbeState>, BTreeMap<NodeId, Liveness>) {
    let current = probe_fingerprint(&spec(HealthRule::Any));
    let mut seen = std::collections::BTreeSet::new();
    let mut states = Vec::new();
    let mut liveness = BTreeMap::new();
    for r in rows {
        // One row per (monitor, node): the table's key.
        if !seen.insert(r.node) {
            continue;
        }
        let node = NodeId::from_uuid(Uuid::from_u128(u128::from(r.node) + 1));
        states.push(ProbeState {
            monitor_id: MonitorId::from_uuid(Uuid::from_u128(1)),
            node_id: node,
            region: format!("r{}", r.region),
            revision_id: if r.current_revision {
                head()
            } else {
                RevisionId::from_uuid(Uuid::from_u128(3))
            },
            verdict: match r.verdict {
                0 => ProbeVerdict::Up,
                1 => ProbeVerdict::Down,
                _ => ProbeVerdict::ProbeError,
            },
            observed_at_ms: NOW - i64::from(r.age_s) * 1000,
            consecutive: 1,
            latency_ms: None,
            message: String::new(),
            fingerprint: if r.current_revision {
                current.clone()
            } else {
                "0000000000000000".into()
            },
            window_start_ms: 0,
            failures: 0,
            successes: 0,
            errors: 0,
            target: None,
        });
        liveness.insert(
            node,
            match r.live {
                0 => Liveness::Alive,
                1 => Liveness::Unknown,
                2 => Liveness::Suspect,
                _ => Liveness::Down,
            },
        );
    }
    (states, liveness)
}

proptest! {
    #[test]
    fn stale_or_probe_error_rows_never_make_a_monitor_operational(
        rows in prop::collection::vec(row(), 0..12),
        rule in rule(),
    ) {
        let spec = spec(rule);
        let (states, liveness) = build(&rows);
        let health = aggregate(&spec, &HealthInputs {
            states: &states,
            liveness: &liveness,
            last_ping_ms: None,
            now_ms: NOW,
            in_maintenance: false,
        });
        let fresh = freshness_ms(&spec);
        let counted_up = states.iter().filter(|s| {
            s.verdict == ProbeVerdict::Up
                && s.fingerprint == probe_fingerprint(&spec)
                && NOW - s.observed_at_ms <= fresh
                && !matches!(liveness.get(&s.node_id), Some(Liveness::Down | Liveness::Left))
        }).count();
        if health.state == HealthState::Operational {
            prop_assert!(counted_up >= 1, "operational without a fresh, live, current up verdict");
        }
    }

    #[test]
    fn aggregate_is_order_independent(
        rows in prop::collection::vec(row(), 0..12),
        rule in rule(),
        seed in any::<u64>(),
    ) {
        let spec = spec(rule);
        let (states, liveness) = build(&rows);
        let mut shuffled = states.clone();
        // A deterministic shuffle from the seed.
        let len = shuffled.len();
        if len > 1 {
            let mut x = seed | 1;
            for i in (1..len).rev() {
                x ^= x << 13; x ^= x >> 7; x ^= x << 17;
                shuffled.swap(i, (x % (i as u64 + 1)) as usize);
            }
        }
        let inputs = |s: &[ProbeState]| aggregate(&spec, &HealthInputs {
            states: s,
            liveness: &liveness,
            last_ping_ms: None,
            now_ms: NOW,
            in_maintenance: false,
        });
        prop_assert_eq!(inputs(&states), inputs(&shuffled));
    }

    #[test]
    fn stale_partitioned_or_erroring_rows_never_make_a_monitor_down(
        rows in prop::collection::vec(row(), 0..12),
        rule in rule(),
    ) {
        let spec = spec(rule);
        let (states, liveness) = build(&rows);
        let health = aggregate(&spec, &HealthInputs {
            states: &states,
            liveness: &liveness,
            last_ping_ms: None,
            now_ms: NOW,
            in_maintenance: false,
        });
        let fresh = freshness_ms(&spec);
        let counted_down = states.iter().filter(|s| {
            s.verdict == ProbeVerdict::Down
                && s.fingerprint == probe_fingerprint(&spec)
                && NOW - s.observed_at_ms <= fresh
                && !matches!(liveness.get(&s.node_id), Some(Liveness::Down | Liveness::Left))
        }).count();
        if matches!(health.state, HealthState::Down | HealthState::Degraded) {
            prop_assert!(counted_down >= 1, "down without a fresh, live, current down verdict");
        }
    }
}
