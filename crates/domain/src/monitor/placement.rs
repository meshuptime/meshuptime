//! Placement: which node checks a monitor, as pure functions of the membership.
//!
//! Weighted rendezvous hashing ranks the eligible nodes per monitor. Every node computes the
//! same rank from the same membership; nodes with different views may briefly disagree
//! (a duplicate or a gap), and nothing here claims exactly-once.

use crate::ids::{MonitorId, NodeId};
use crate::monitor::spec::{MonitorType, MonitoringPolicy};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// A node that may run checks: a registered worker seen alive, with its region, capacity
/// (weight) and the check types it supports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub node_id: NodeId,
    pub region: String,
    pub weight: u32,
    pub types: BTreeSet<MonitorType>,
    /// The node runs one-runner modes (schema version 6 or newer).
    pub rotation: bool,
}

/// This node's view of who may run checks, as placement reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CandidateView {
    /// The nodes that may run checks now (workers seen alive or suspect, this node included).
    pub nodes: Vec<Candidate>,
    /// Liveness has classified every peer that runs checks (or long enough has passed since
    /// the engine started). Until then the rank may be missing nodes, so one-runner monitors
    /// wait: otherwise a starting node would own every window.
    pub settled: bool,
}

/// The rendezvous score of `node` for `monitor`: higher wins. Weighted so a node's share of
/// monitors is proportional to its weight (score = -weight / ln u, u uniform in (0, 1)).
pub fn score(monitor: MonitorId, node: NodeId, weight: u32) -> f64 {
    let mut hash = Sha256::new();
    hash.update(b"meshuptime/assign/v1\0");
    hash.update(monitor.as_uuid().as_bytes());
    hash.update(node.as_uuid().as_bytes());
    let digest = hash.finalize();
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    // 53 random bits, offset by half a step so u is never 0 or 1.
    let u = ((u64::from_be_bytes(first) >> 11) as f64 + 0.5) / (1u64 << 53) as f64;
    -f64::from(weight) / u.ln()
}

/// The nodes that can run one-runner checks of `monitor_type`, best first: descending score,
/// ties by node id. Independent of the order of `candidates`.
pub fn rank(
    monitor: MonitorId,
    monitor_type: MonitorType,
    candidates: &[Candidate],
) -> Vec<NodeId> {
    let mut ranked: Vec<(f64, NodeId)> = candidates
        .iter()
        .filter(|c| c.weight > 0 && c.rotation && c.types.contains(&monitor_type))
        .map(|c| (score(monitor, c.node_id, c.weight), c.node_id))
        .collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    ranked.into_iter().map(|(_, id)| id).collect()
}

/// Which node owns check window `window_index` under a one-runner `policy`. `None` for an
/// empty rank or a multi-runner policy.
pub fn owner_of_window(
    policy: &MonitoringPolicy,
    rank: &[NodeId],
    window_index: i64,
) -> Option<NodeId> {
    match policy {
        MonitoringPolicy::RoundRobin => {
            let n = i64::try_from(rank.len()).ok().filter(|n| *n > 0)?;
            rank.get(usize::try_from(window_index.rem_euclid(n)).ok()?)
                .copied()
        }
        MonitoringPolicy::Single => rank.first().copied(),
        _ => None,
    }
}

/// The nodes that should check `monitor` under `policy`.
pub fn assigned_nodes(
    monitor: MonitorId,
    policy: &MonitoringPolicy,
    monitor_type: MonitorType,
    candidates: &[Candidate],
) -> BTreeSet<NodeId> {
    let eligible: Vec<&Candidate> = candidates
        .iter()
        .filter(|c| c.weight > 0 && c.types.contains(&monitor_type))
        .collect();
    let top = |pool: Vec<&Candidate>, n: usize| -> Vec<NodeId> {
        let mut ranked: Vec<(f64, NodeId)> = pool
            .into_iter()
            .map(|c| (score(monitor, c.node_id, c.weight), c.node_id))
            .collect();
        ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        ranked.into_iter().take(n).map(|(_, id)| id).collect()
    };
    match policy {
        MonitoringPolicy::AllEligible => eligible.iter().map(|c| c.node_id).collect(),
        // Rank members keep the queue entry; which of them runs a window is the scheduler's call.
        MonitoringPolicy::RoundRobin => rank(monitor, monitor_type, candidates)
            .into_iter()
            .collect(),
        MonitoringPolicy::Single => rank(monitor, monitor_type, candidates)
            .into_iter()
            .take(1)
            .collect(),
        MonitoringPolicy::Replicated { replicas } => {
            top(eligible, usize::from(*replicas)).into_iter().collect()
        }
        MonitoringPolicy::Regions {
            regions,
            per_region,
        } => regions
            .iter()
            .flat_map(|region| {
                let pool = eligible
                    .iter()
                    .copied()
                    .filter(|c| &c.region == region)
                    .collect();
                top(pool, usize::from(*per_region))
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{MonitorId, NodeId};
    use crate::monitor::{MonitorType, MonitoringPolicy};
    use proptest::prelude::*;
    use uuid::Uuid;

    fn node(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    fn monitor(n: u128) -> MonitorId {
        MonitorId::from_uuid(Uuid::from_u128(n))
    }

    fn candidate(n: u128) -> Candidate {
        Candidate {
            node_id: node(n),
            region: "eu".into(),
            weight: 1,
            types: MonitorType::ALL.into_iter().collect(),
            rotation: true,
        }
    }

    #[test]
    fn owner_of_window_rotates_through_the_rank() {
        let rank = [node(1), node(2), node(3)];
        let got: Vec<_> = (0..6)
            .map(|k| owner_of_window(&MonitoringPolicy::RoundRobin, &rank, k).unwrap())
            .collect();
        assert_eq!(got, [1, 2, 3, 1, 2, 3].map(node));
        // Negative windows rotate too.
        assert_eq!(
            owner_of_window(&MonitoringPolicy::RoundRobin, &rank, -1),
            Some(node(3))
        );
    }

    #[test]
    fn owner_of_window_single_and_empty() {
        let rank = [node(1), node(2)];
        for k in -3..5 {
            assert_eq!(
                owner_of_window(&MonitoringPolicy::Single, &rank, k),
                Some(node(1))
            );
            assert_eq!(
                owner_of_window(&MonitoringPolicy::RoundRobin, &[node(9)], k),
                Some(node(9))
            );
        }
        assert_eq!(owner_of_window(&MonitoringPolicy::Single, &[], 0), None);
        assert_eq!(owner_of_window(&MonitoringPolicy::RoundRobin, &[], 0), None);
        assert_eq!(
            owner_of_window(&MonitoringPolicy::AllEligible, &rank, 0),
            None
        );
    }

    #[test]
    fn rank_skips_nodes_without_rotation_or_type() {
        let mut old = candidate(1);
        old.rotation = false;
        let mut tcp_only = candidate(2);
        tcp_only.types = [MonitorType::Tcp].into_iter().collect();
        let mut idle = candidate(3);
        idle.weight = 0;
        let rank = rank(
            monitor(1),
            MonitorType::Http,
            &[old, tcp_only, idle, candidate(4)],
        );
        assert_eq!(rank, vec![node(4)]);
    }

    #[test]
    fn score_keeps_its_hash_tag() {
        // Assignments must not move: pin the v1 hash for one (monitor, node). This is the first
        // 8 bytes of SHA-256("meshuptime/assign/v1\0" ‖ monitor uuid ‖ node uuid), big-endian.
        const PREFIX: u64 = 0xf54a_99d9_d77f_92fd;
        let u = ((PREFIX >> 11) as f64 + 0.5) / (1u64 << 53) as f64;
        assert_eq!(u.to_bits(), 0.958_169_570_621_519_9_f64.to_bits());
        assert_eq!(score(monitor(1), node(2), 1), -1.0 / u.ln());
        assert_eq!(score(monitor(1), node(2), 3), -3.0 / u.ln());
        assert!((score(monitor(1), node(2), 1) - 23.402_481_194_121_74).abs() < 1e-9);
    }

    proptest! {
        #[test]
        fn consecutive_windows_differ_when_two_or_more(n in 2usize..9, k in -1000i64..1000) {
            let rank: Vec<NodeId> = (0..n as u128).map(node).collect();
            let policy = MonitoringPolicy::RoundRobin;
            prop_assert_ne!(
                owner_of_window(&policy, &rank, k),
                owner_of_window(&policy, &rank, k + 1)
            );
        }

        #[test]
        fn rank_is_view_independent(ids in prop::collection::btree_set(0u128..50, 0..12), m in 0u128..500, seed in any::<u64>()) {
            let mut a: Vec<Candidate> = ids.iter().map(|n| candidate(*n)).collect();
            let first = rank(monitor(m), MonitorType::Http, &a);
            // A deterministic shuffle.
            let len = a.len();
            if len > 1 {
                for i in (1..len).rev() {
                    a.swap(i, (seed.wrapping_mul(i as u64 + 7) % (i as u64 + 1)) as usize);
                }
            }
            prop_assert_eq!(first, rank(monitor(m), MonitorType::Http, &a));
        }
    }
}
