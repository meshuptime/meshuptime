//! Unified mesh orchestration (ADR-0017, `docs/architecture/orchestration.md`).
//!
//! Rust owns the desired state of the mesh: who is a member, with which credentials and
//! addresses, under which transport policy. Corrosion keeps owning database membership
//! (SWIM), replication, sync and merges. Every full node runs its own controller; the
//! certificate authority is a designated role, not a runtime leader.
//!
//! - [`authority`]: the designated certificate authority: enrollment, renewal, revocation lists.
//! - [`state`]: the durable local cache that lets a node recover without a working database.
//! - [`package`]: enrollment packages, the one artifact a new node needs to join.
//! - [`protocol`]: the typed, versioned peer messages.
//! - [`transport`]: the post-quantum peer and enrollment listeners, and the peer client.

pub mod admin;
pub mod authority;
pub mod bootstrap;
pub mod controller;
pub mod corrosion;
pub mod lifecycle;
pub mod package;
pub mod peer_service;
pub mod protocol;
pub mod reconcile;
pub mod state;
pub mod supervisor;
pub mod transport;

/// What a member does; only `full` members hold a Corrosion replica.
pub use meshuptime_domain::membership::MeshRole as MemberRole;

/// The identity URIs in a node certificate: who the holder is and which mesh it belongs to.
/// Peers are identified by these, never by address.
pub mod identity_uri {
    use uuid::Uuid;

    const NODE: &str = "urn:meshuptime:node:";
    const CLUSTER: &str = "urn:meshuptime:cluster:";

    pub fn node(id: Uuid) -> String {
        format!("{NODE}{id}")
    }

    pub fn cluster(id: Uuid) -> String {
        format!("{CLUSTER}{id}")
    }

    /// The node and cluster named by a certificate's URI SANs. Exactly one of each, in
    /// canonical form, or `None`.
    pub fn parse(uris: &[String]) -> Option<(Uuid, Uuid)> {
        let one = |prefix: &str| -> Option<Uuid> {
            let mut found = uris.iter().filter_map(|u| u.strip_prefix(prefix));
            let first = found.next()?;
            if found.next().is_some() {
                return None;
            }
            let id = Uuid::parse_str(first).ok()?;
            (id.hyphenated().to_string() == first).then_some(id)
        };
        Some((one(NODE)?, one(CLUSTER)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn identity_uris_round_trip_and_reject_ambiguity() {
        let (node, cluster) = (Uuid::now_v7(), Uuid::now_v7());
        let uris = vec![identity_uri::node(node), identity_uri::cluster(cluster)];
        assert_eq!(identity_uri::parse(&uris), Some((node, cluster)));
        // Two node identities, a missing cluster, or a non-canonical id are not an identity.
        let mut two = uris.clone();
        two.push(identity_uri::node(Uuid::now_v7()));
        assert_eq!(identity_uri::parse(&two), None);
        assert_eq!(identity_uri::parse(&uris[..1]), None);
        let upper = vec![
            format!(
                "urn:meshuptime:node:{}",
                node.hyphenated().to_string().to_uppercase()
            ),
            identity_uri::cluster(cluster),
        ];
        assert_eq!(identity_uri::parse(&upper), None);
    }
}
