//! Deterministic workload assignment (spec §14): weighted rendezvous hashing.
//!
//! Every node computes the same answer from the same membership, and a node joining or
//! leaving moves only the monitors it gains or loses. Nodes with different views of the
//! membership may both run a monitor (a duplicate) or briefly neither; the spec accepts
//! duplicates over gaps, and nothing here claims exactly-once.

use meshuptime_domain::ids::{MonitorId, NodeId};
pub use meshuptime_domain::monitor::placement::{Candidate, assigned_nodes, score};
use meshuptime_domain::monitor::{MonitorType, MonitoringPolicy};

/// Whether `me` should check `monitor`.
pub fn assigned(
    monitor: MonitorId,
    policy: &MonitoringPolicy,
    monitor_type: MonitorType,
    candidates: &[Candidate],
    me: NodeId,
) -> bool {
    assigned_nodes(monitor, policy, monitor_type, candidates).contains(&me)
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshuptime_domain::ids::{MonitorId, NodeId};
    use meshuptime_domain::monitor::{MonitorType, MonitoringPolicy};
    use proptest::prelude::*;
    use std::collections::BTreeSet;
    use uuid::Uuid;

    fn node(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    fn monitor(n: u128) -> MonitorId {
        MonitorId::from_uuid(Uuid::from_u128(n))
    }

    fn candidate(n: u128, region: &str, weight: u32) -> Candidate {
        Candidate {
            node_id: node(n),
            region: region.into(),
            weight,
            types: MonitorType::ALL.into_iter().collect(),
            rotation: true,
        }
    }

    #[test]
    fn all_eligible_assigns_everyone_eligible() {
        let mut tcp_only = candidate(3, "eu", 1);
        tcp_only.types = [MonitorType::Tcp].into_iter().collect();
        let candidates = vec![
            candidate(1, "eu", 1),
            candidate(2, "us", 1),
            tcp_only,
            candidate(4, "us", 0),
        ];
        let assigned = assigned_nodes(
            monitor(1),
            &MonitoringPolicy::AllEligible,
            MonitorType::Http,
            &candidates,
        );
        // Node 3 cannot run HTTP checks; node 4 has no capacity.
        assert_eq!(assigned, [node(1), node(2)].into_iter().collect());
        assert!(
            assigned_nodes(
                monitor(1),
                &MonitoringPolicy::AllEligible,
                MonitorType::Tcp,
                &candidates
            )
            .contains(&node(3))
        );
    }

    fn candidates() -> impl Strategy<Value = Vec<Candidate>> {
        prop::collection::btree_map(0u128..40, (0u8..3, 1u32..5), 0..20).prop_map(|nodes| {
            nodes
                .into_iter()
                .map(|(n, (region, weight))| candidate(n, &format!("r{region}"), weight))
                .collect()
        })
    }

    proptest! {
        #[test]
        fn assignment_is_deterministic_and_respects_counts(
            nodes in candidates(),
            m in 0u128..1_000,
            replicas in 1u16..6,
            per_region in 1u16..4,
        ) {
            let replicated = MonitoringPolicy::Replicated { replicas };
            let a = assigned_nodes(monitor(m), &replicated, MonitorType::Http, &nodes);
            prop_assert_eq!(a.len(), nodes.len().min(usize::from(replicas)));
            let mut reversed = nodes.clone();
            reversed.reverse();
            prop_assert_eq!(&a, &assigned_nodes(monitor(m), &replicated, MonitorType::Http, &reversed));

            let regions = MonitoringPolicy::Regions { regions: vec!["r0".into(), "r2".into()], per_region };
            let r = assigned_nodes(monitor(m), &regions, MonitorType::Http, &nodes);
            for region in ["r0", "r2"] {
                let available = nodes.iter().filter(|c| c.region == region).count();
                let picked = nodes.iter().filter(|c| c.region == region && r.contains(&c.node_id)).count();
                prop_assert_eq!(picked, available.min(usize::from(per_region)));
            }
            prop_assert!(nodes.iter().filter(|c| c.region == "r1").all(|c| !r.contains(&c.node_id)));
        }

        #[test]
        fn removing_a_node_moves_only_its_monitors(
            nodes in candidates(),
            removed in 0usize..20,
            replicas in 1u16..4,
        ) {
            prop_assume!(!nodes.is_empty());
            let gone = nodes[removed % nodes.len()].node_id;
            let rest: Vec<Candidate> = nodes.iter().filter(|c| c.node_id != gone).cloned().collect();
            let policy = MonitoringPolicy::Replicated { replicas };
            for m in 0..50u128 {
                let before = assigned_nodes(monitor(m), &policy, MonitorType::Http, &nodes);
                let after = assigned_nodes(monitor(m), &policy, MonitorType::Http, &rest);
                if before.contains(&gone) {
                    // Only the removed node's place moves.
                    let kept: BTreeSet<_> = before.iter().filter(|n| **n != gone).copied().collect();
                    prop_assert!(kept.is_subset(&after));
                } else {
                    prop_assert_eq!(before, after);
                }
            }
        }
    }

    #[test]
    fn one_runner_modes_assign_rank_members() {
        let mut old = candidate(1, "eu", 1);
        old.rotation = false;
        let nodes = vec![old, candidate(2, "eu", 1), candidate(3, "us", 1)];
        let all = assigned_nodes(
            monitor(1),
            &MonitoringPolicy::RoundRobin,
            MonitorType::Http,
            &nodes,
        );
        assert_eq!(all, [node(2), node(3)].into_iter().collect());
        let one = assigned_nodes(
            monitor(1),
            &MonitoringPolicy::Single,
            MonitorType::Http,
            &nodes,
        );
        assert_eq!(one.len(), 1);
        assert!(all.is_superset(&one));
    }

    #[test]
    fn heavier_nodes_take_more_monitors() {
        let nodes = vec![candidate(1, "eu", 1), candidate(2, "eu", 4)];
        let policy = MonitoringPolicy::Replicated { replicas: 1 };
        let heavy = (0..2_000u128)
            .filter(|m| assigned(monitor(*m), &policy, MonitorType::Http, &nodes, node(2)))
            .count();
        // Weight 4 of 5: about 80 %.
        assert!((1_450..=1_750).contains(&heavy), "{heavy}");
    }
}
