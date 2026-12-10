//! Bounded revision history (ADR-0005). Compaction deletes the oldest part of the head's
//! ancestor chain. It never deletes leaves, and every batch is ancestor-closed, so an
//! ancestor orphaned by out-of-order deletes (from another node's batch) still has a lower
//! clock than its surviving descendants and can never become head.

use crate::ids::RevisionId;
use crate::time::{RevisionClock, TimestampMs};
use std::collections::{HashMap, HashSet};

/// What compaction needs to know about a revision.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RevisionMeta {
    pub revision_id: RevisionId,
    pub parent: Option<RevisionId>,
    pub clock: RevisionClock,
    pub created_at: TimestampMs,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactionPolicy {
    /// Newest revisions on the head chain that are always kept (head included). At least 2,
    /// so the head's parent survives and conflict reporting stays bounded.
    pub keep_newest: usize,
    /// Revisions younger than this (by `created_at`) are kept.
    pub min_age_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("keep_newest must be at least 2 (got {0})")]
pub struct InvalidCompactionPolicy(pub usize);

impl CompactionPolicy {
    pub fn new(keep_newest: usize, min_age_ms: i64) -> Result<Self, InvalidCompactionPolicy> {
        if keep_newest < 2 {
            return Err(InvalidCompactionPolicy(keep_newest));
        }
        Ok(Self {
            keep_newest,
            min_age_ms,
        })
    }
}

impl Default for CompactionPolicy {
    fn default() -> Self {
        Self {
            keep_newest: 25,
            min_age_ms: 30 * 86_400_000,
        }
    }
}

/// Revisions of one monitor that may be deleted now: the longest run, starting from the
/// oldest end of the head's chain, beyond `keep_newest`, of revisions that are old enough
/// and are not leaves.
pub fn plan_compaction(
    metas: &[RevisionMeta],
    head: RevisionId,
    leaves: &HashSet<RevisionId>,
    now: TimestampMs,
    policy: &CompactionPolicy,
) -> Vec<RevisionId> {
    let by_id: HashMap<RevisionId, &RevisionMeta> =
        metas.iter().map(|m| (m.revision_id, m)).collect();
    let mut chain: Vec<&RevisionMeta> = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = by_id.get(&head).copied();
    while let Some(meta) = cursor {
        if !seen.insert(meta.revision_id) {
            break; // defensive: a parent cycle can only come from corrupt rows
        }
        chain.push(meta);
        cursor = meta.parent.and_then(|p| by_id.get(&p).copied());
    }
    let keep = policy.keep_newest.max(2);
    if chain.len() <= keep {
        return Vec::new();
    }
    let cutoff = now.0.saturating_sub(policy.min_age_ms);
    chain[keep..]
        .iter()
        .rev() // oldest first
        .take_while(|m| m.created_at.0 < cutoff && !leaves.contains(&m.revision_id))
        .map(|m| m.revision_id)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    const DAY_MS: i64 = 86_400_000;

    fn id(n: u128) -> RevisionId {
        RevisionId::from_uuid(Uuid::from_u128(n))
    }

    /// Chain r0 (root) <- r1 <- ... <- r(n-1) (head); r_i created at `created(i)`.
    fn chain(n: u128, created: impl Fn(u128) -> i64) -> Vec<RevisionMeta> {
        (0..n)
            .map(|i| RevisionMeta {
                revision_id: id(i),
                parent: if i == 0 { None } else { Some(id(i - 1)) },
                clock: RevisionClock(i as i64),
                created_at: TimestampMs(created(i)),
            })
            .collect()
    }

    fn leaves(ids: &[u128]) -> HashSet<RevisionId> {
        ids.iter().map(|&n| id(n)).collect()
    }

    const NOW: TimestampMs = TimestampMs(100 * DAY_MS);

    #[test]
    fn policy_requires_keeping_head_and_parent() {
        assert!(CompactionPolicy::new(1, 0).is_err());
        assert!(CompactionPolicy::new(2, 0).is_ok());
        assert_eq!(
            CompactionPolicy::default(),
            CompactionPolicy::new(25, 30 * DAY_MS).unwrap()
        );
    }

    #[test]
    fn keeps_newest_k_on_head_chain() {
        let metas = chain(40, |_| 0);
        let mut deleted = plan_compaction(
            &metas,
            id(39),
            &leaves(&[39]),
            NOW,
            &CompactionPolicy::default(),
        );
        deleted.sort();
        assert_eq!(deleted, (0..15).map(id).collect::<Vec<_>>());
    }

    #[test]
    fn short_chains_are_untouched() {
        let metas = chain(25, |_| 0);
        assert!(
            plan_compaction(
                &metas,
                id(24),
                &leaves(&[24]),
                NOW,
                &CompactionPolicy::default()
            )
            .is_empty()
        );
    }

    #[test]
    fn never_deletes_leaves_or_head() {
        let mut metas = chain(40, |_| 0);
        // A losing branch leaf hanging off r3.
        metas.push(RevisionMeta {
            revision_id: id(100),
            parent: Some(id(3)),
            clock: RevisionClock(4),
            created_at: TimestampMs(0),
        });
        let policy = CompactionPolicy::new(2, 0).unwrap();
        let deleted = plan_compaction(&metas, id(39), &leaves(&[39, 100]), NOW, &policy);
        assert!(!deleted.contains(&id(39)) && !deleted.contains(&id(100)));
        assert!(!deleted.contains(&id(38)), "the head's parent is kept");
        assert_eq!(deleted.len(), 38);
    }

    #[test]
    fn deletion_set_is_ancestor_closed() {
        let metas = chain(60, |i| if i == 30 { 0 } else { i as i64 });
        let deleted: HashSet<_> = plan_compaction(
            &metas,
            id(59),
            &leaves(&[59]),
            NOW,
            &CompactionPolicy::new(5, 0).unwrap(),
        )
        .into_iter()
        .collect();
        assert!(!deleted.is_empty());
        for m in metas.iter().filter(|m| deleted.contains(&m.revision_id)) {
            if let Some(p) = m.parent {
                assert!(
                    deleted.contains(&p),
                    "{:?} deleted but its parent {p:?} kept",
                    m.revision_id
                );
            }
        }
    }

    #[test]
    fn young_revisions_stop_the_suffix() {
        // r0..r3 are old, r4 is young: only r0..r3 may go, even though r5.. are old again.
        let metas = chain(40, |i| if i == 4 { NOW.0 } else { 0 });
        let mut deleted = plan_compaction(
            &metas,
            id(39),
            &leaves(&[39]),
            NOW,
            &CompactionPolicy::default(),
        );
        deleted.sort();
        assert_eq!(deleted, (0..4).map(id).collect::<Vec<_>>());
    }
}
