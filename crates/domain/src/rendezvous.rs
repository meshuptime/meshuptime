//! Rendezvous (highest-random-weight) hashing: every node that sees the same set of live
//! nodes picks the same owner for a key, and removing a node moves only the keys it owned.

use crate::ids::NodeId;
use sha2::{Digest, Sha256};

const TAG: &[u8] = b"meshuptime/owner/v1\0";

fn score(key: &[u8], node: NodeId) -> u64 {
    let digest = Sha256::new()
        .chain_update(TAG)
        .chain_update(key)
        .chain_update(node.as_uuid().as_bytes())
        .finalize();
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(first)
}

/// The node with the highest score for `key` (ties go to the larger node id); `None` when
/// `nodes` is empty. Duplicates in `nodes` are harmless.
pub fn owner(key: &[u8], nodes: &[NodeId]) -> Option<NodeId> {
    nodes
        .iter()
        .copied()
        .max_by_key(|node| (score(key, *node), *node))
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn node(n: u128) -> NodeId {
        NodeId::from_uuid(Uuid::from_u128(n))
    }

    #[test]
    fn empty_has_no_owner_and_single_node_owns_everything() {
        assert_eq!(owner(b"k", &[]), None);
        assert_eq!(owner(b"k", &[node(5)]), Some(node(5)));
        assert_eq!(owner(b"k", &[node(5), node(5)]), Some(node(5)));
    }

    #[test]
    fn score_is_the_documented_prefix_of_sha256() {
        // Pins the wire definition: SHA-256(tag || key || uuid bytes), first 8 bytes big-endian.
        let mut input = TAG.to_vec();
        input.extend_from_slice(b"abc");
        input.extend_from_slice(Uuid::from_u128(1).as_bytes());
        let d = Sha256::digest(&input);
        let want = u64::from_be_bytes(d[..8].try_into().unwrap());
        assert_eq!(score(b"abc", node(1)), want);
    }
}
