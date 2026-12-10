//! Choosing Corrosion bootstrap peers: a bounded, diverse and stable subset of authorized,
//! reachable full members.
//!
//! - **Bounded:** at most `max` entries (5 by default), never every node.
//! - **Diverse:** one peer per failure domain (region, then zone) in turn before a second
//!   one from any domain.
//! - **Stable:** ranked by `sha256(self ‖ peer)`, so the list does not churn between passes
//!   and different nodes spread over different peers.
//! - **Fresh first:** peers verified recently rank before peers known only from the registry
//!   or an old cache.
//!
//! Authorization is the caller's job: only members that are enrolled, not revoked, and full
//! replicas may be candidates (see [`authorized_candidates`]).

use crate::MemberRole;
use crate::state::{MeshState, PeerHint};
use meshuptime_domain::ids::NodeId;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;

pub const DEFAULT_MAX_BOOTSTRAP: usize = 5;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub node_id: NodeId,
    pub gossip: SocketAddr,
    pub region: String,
    pub zone: Option<String>,
    /// When this node last verified the peer itself (0: never, a registry or relayed hint).
    pub verified_at_ms: i64,
}

fn rank_key(me: NodeId, peer: NodeId) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(me.as_uuid().as_bytes());
    hash.update(peer.as_uuid().as_bytes());
    hash.finalize().into()
}

/// The bootstrap list for `me`.
pub fn select_bootstrap(
    me: NodeId,
    candidates: &[Candidate],
    max: usize,
    now_ms: i64,
    fresh_ms: i64,
) -> Vec<SocketAddr> {
    // One entry per node: the most recently verified.
    let mut by_node: BTreeMap<NodeId, &Candidate> = BTreeMap::new();
    for c in candidates.iter().filter(|c| c.node_id != me) {
        match by_node.get(&c.node_id) {
            Some(existing) if existing.verified_at_ms >= c.verified_at_ms => {}
            _ => {
                by_node.insert(c.node_id, c);
            }
        }
    }
    let fresh = |c: &Candidate| c.verified_at_ms > 0 && now_ms - c.verified_at_ms <= fresh_ms;
    let mut ranked: Vec<&Candidate> = by_node.into_values().collect();
    ranked.sort_by_key(|c| (!fresh(c), rank_key(me, c.node_id)));
    // Group by failure domain, keeping rank order inside each group; domains are visited in
    // the order of their best member.
    let mut domains: Vec<(String, Option<String>)> = Vec::new();
    let mut groups: BTreeMap<(String, Option<String>), Vec<&Candidate>> = BTreeMap::new();
    for c in ranked {
        let domain = (c.region.clone(), c.zone.clone());
        if !groups.contains_key(&domain) {
            domains.push(domain.clone());
        }
        groups.entry(domain).or_default().push(c);
    }
    let mut picked = Vec::new();
    let mut seen = BTreeSet::new();
    let mut round = 0;
    while picked.len() < max {
        let mut any = false;
        for domain in &domains {
            if let Some(c) = groups.get(domain).and_then(|g| g.get(round)) {
                any = true;
                if seen.insert(c.gossip) {
                    picked.push(c.gossip);
                }
                if picked.len() == max {
                    break;
                }
            }
        }
        if !any {
            break;
        }
        round += 1;
    }
    picked
}

/// Bootstrap candidates from what this node knows: verified peers and cached bootstrap hints,
/// plus registry hints. A candidate must be a full member that is not revoked. When the
/// registry is readable, `members` (node → enrolled role) decides: only enrolled nodes, and
/// with the role the authority recorded, never the one a hint or a peer's hello claims.
pub fn authorized_candidates(
    state: &MeshState,
    registry_hints: &[PeerHint],
    members: Option<&BTreeMap<NodeId, MemberRole>>,
) -> Vec<Candidate> {
    state
        .peers
        .iter()
        .chain(state.bootstrap.iter())
        .chain(registry_hints.iter())
        .filter(|h| {
            let role = match members {
                Some(m) => m.get(&h.node_id).copied(),
                None => Some(h.role),
            };
            role == Some(MemberRole::Full)
        })
        .filter(|h| h.node_id != state.node_id && !state.is_revoked(h.node_id))
        // A recreated member can inherit the old id's stable Service address.
        .filter(|h| h.endpoints.gossip != state.endpoints.gossip)
        .filter_map(|h| {
            Some(Candidate {
                node_id: h.node_id,
                gossip: h.endpoints.gossip?,
                region: h.region.clone(),
                zone: h.zone.clone(),
                verified_at_ms: h.verified_at_ms,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::Endpoints;
    use uuid::Uuid;

    fn node(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    fn candidate(n: u128, region: &str, verified_at_ms: i64) -> Candidate {
        Candidate {
            node_id: node(n),
            gossip: format!("10.0.0.{n}:8787").parse().unwrap(),
            region: region.into(),
            zone: None,
            verified_at_ms,
        }
    }

    #[test]
    fn bootstrap_selection_is_bounded_diverse_and_stable() {
        let me = node(100);
        let mut candidates = vec![candidate(100, "eu", 50)];
        for n in 1..=4 {
            candidates.push(candidate(n, "eu", 50));
        }
        for n in 5..=8 {
            candidates.push(candidate(n, "us", 50));
        }
        candidates.push(candidate(9, "ap", 50));
        let picked = select_bootstrap(me, &candidates, 5, 100, 1_000);
        assert_eq!(picked.len(), 5);
        assert!(
            !picked.contains(&"10.0.0.100:8787".parse().unwrap()),
            "itself"
        );
        let region_of = |addr: &SocketAddr| {
            candidates
                .iter()
                .find(|c| c.gossip == *addr)
                .map(|c| c.region.clone())
                .unwrap()
        };
        let regions: BTreeSet<String> = picked.iter().map(region_of).collect();
        assert_eq!(regions.len(), 3, "every failure domain is represented");
        // The same input in any order gives the same list.
        let mut shuffled = candidates.clone();
        shuffled.reverse();
        assert_eq!(select_bootstrap(me, &shuffled, 5, 100, 1_000), picked);
        // Another node ranks the same peers differently (load spreads).
        let other = select_bootstrap(node(101), &candidates, 2, 100, 1_000);
        assert_eq!(other.len(), 2);
    }

    #[test]
    fn fresh_peers_rank_before_stale_hints() {
        let me = node(100);
        let candidates = vec![
            candidate(1, "eu", 0),
            candidate(2, "eu", 0),
            candidate(3, "eu", 990),
        ];
        let picked = select_bootstrap(me, &candidates, 1, 1_000, 100);
        assert_eq!(picked, vec!["10.0.0.3:8787".parse().unwrap()]);
        // Duplicates of a node keep their most recent verification.
        let dup = vec![
            candidate(1, "eu", 0),
            candidate(1, "eu", 995),
            candidate(2, "eu", 0),
        ];
        assert_eq!(
            select_bootstrap(me, &dup, 1, 1_000, 100),
            vec!["10.0.0.1:8787".parse().unwrap()]
        );
        assert!(select_bootstrap(me, &[], 5, 0, 0).is_empty());
    }

    fn hint(n: u128, role: MemberRole) -> PeerHint {
        PeerHint {
            node_id: node(n),
            name: format!("n{n}"),
            role,
            endpoints: Endpoints {
                gossip: Some(format!("10.0.0.{n}:8787").parse().unwrap()),
                ..Endpoints::default()
            },
            region: "eu".into(),
            zone: None,
            verified_at_ms: 1,
            authority: false,
        }
    }

    #[test]
    fn revoked_unenrolled_or_non_replica_peers_are_never_candidates() {
        let mut state = crate::state::tests::sample();
        state.endpoints.gossip = Some("10.0.0.100:8787".parse().unwrap());
        state.peers = vec![hint(1, MemberRole::Full), hint(2, MemberRole::Api)];
        state.bootstrap = vec![hint(3, MemberRole::Full)];
        let registry = vec![hint(4, MemberRole::Full), hint(5, MemberRole::Full)];
        state.revoke(node(3));
        let ids = |c: Vec<Candidate>| c.iter().map(|c| c.node_id).collect::<BTreeSet<_>>();
        assert_eq!(
            ids(authorized_candidates(&state, &registry, None)),
            [node(1), node(4), node(5)].into_iter().collect()
        );
        // With the registry readable, only enrolled members remain, with the role the registry
        // records: node 4 claims full (in a hello, say) but was enrolled as a worker.
        let members: BTreeMap<NodeId, MemberRole> = [
            (node(1), MemberRole::Full),
            (node(4), MemberRole::Worker),
            (node(5), MemberRole::Full),
        ]
        .into_iter()
        .collect();
        assert_eq!(
            ids(authorized_candidates(&state, &registry, Some(&members))),
            [node(1), node(5)].into_iter().collect()
        );
        // And a member the registry records as full counts, whatever a stale hint said.
        let promoted: BTreeMap<NodeId, MemberRole> =
            [(node(2), MemberRole::Full)].into_iter().collect();
        assert_eq!(
            ids(authorized_candidates(&state, &[], Some(&promoted))),
            [node(2)].into_iter().collect()
        );
        // A revoked node offered again by the registry is still refused.
        let again = vec![hint(3, MemberRole::Full)];
        assert!(!ids(authorized_candidates(&state, &again, None)).contains(&node(3)));
        // The previous occupant of our address can still be a non-revoked member.
        state.endpoints.gossip = registry[1].endpoints.gossip;
        assert!(!ids(authorized_candidates(&state, &registry, None)).contains(&node(5)));
    }
}
