//! Deterministic head selection over a monitor's revisions (ADR-0005).
//!
//! Callers pass the *validated* revisions of one monitor. Invalid rows are excluded before
//! `leaves_of`, so an invalid child never hides its valid parent.

use crate::ids::RevisionId;
use crate::monitor::revision::{ContentKey, MonitorRevision};
use crate::time::RevisionClock;
use std::collections::{HashMap, HashSet};

/// A revision that no other revision names as its parent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeafRevision {
    pub revision: MonitorRevision,
    /// Clock of this revision's parent, if the parent is present.
    pub parent_clock: Option<RevisionClock>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadView<'a> {
    pub head: &'a MonitorRevision,
    /// Other leaves with different content written after the head's parent, newest first.
    pub conflicts: Vec<&'a MonitorRevision>,
}

/// Leaves of one monitor's revision set.
pub fn leaves_of(all: &[MonitorRevision]) -> Vec<LeafRevision> {
    let parents: HashSet<RevisionId> = all.iter().filter_map(|r| r.parent).collect();
    let clocks: HashMap<RevisionId, RevisionClock> =
        all.iter().map(|r| (r.revision_id, r.clock)).collect();
    all.iter()
        .filter(|r| !parents.contains(&r.revision_id))
        .map(|r| LeafRevision {
            revision: r.clone(),
            parent_clock: r.parent.and_then(|p| clocks.get(&p).copied()),
        })
        .collect()
}

fn order_key(r: &MonitorRevision) -> (RevisionClock, RevisionId) {
    (r.clock, r.revision_id)
}

/// Head = greatest `(clock, revision_id)` among the leaves.
pub fn select_head(leaves: &[LeafRevision]) -> Option<HeadView<'_>> {
    let head_leaf = leaves.iter().max_by_key(|l| order_key(&l.revision))?;
    let head = &head_leaf.revision;
    let key: ContentKey = head.content_key();
    let bound = head_leaf.parent_clock.map_or(i64::MIN, |c| c.0);
    let mut conflicts: Vec<&MonitorRevision> = leaves
        .iter()
        .map(|l| &l.revision)
        .filter(|r| {
            r.revision_id != head.revision_id && r.clock.0 > bound && r.content_key() != key
        })
        .collect();
    conflicts.sort_by_key(|r| std::cmp::Reverse(order_key(r)));
    Some(HeadView { head, conflicts })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{MonitorId, NodeId, PrincipalId, RevisionId, SpecHash};
    use crate::monitor::revision::{Author, MonitorRevision, RevisionBody, RevisionKind};
    use crate::time::{RevisionClock, TimestampMs};
    use uuid::Uuid;

    fn hash(c: char) -> SpecHash {
        SpecHash::parse(&c.to_string().repeat(64)).unwrap()
    }

    fn rev(id: u128, parent: Option<u128>, clock: i64, body: RevisionBody) -> MonitorRevision {
        let kind = match (&body, parent) {
            (RevisionBody::Tombstone, _) => RevisionKind::Delete,
            (RevisionBody::Unsupported { .. }, _) => RevisionKind::Unknown,
            (_, None) => RevisionKind::Create,
            (_, Some(_)) => RevisionKind::Update,
        };
        MonitorRevision {
            revision_id: RevisionId::from_uuid(Uuid::from_u128(id)),
            monitor_id: MonitorId::from_uuid(Uuid::from_u128(1)),
            parent: parent.map(|p| RevisionId::from_uuid(Uuid::from_u128(p))),
            clock: RevisionClock(clock),
            kind,
            body,
            author: Author {
                node_id: NodeId::from_uuid(Uuid::from_u128(9)),
                principal: PrincipalId::new("t").unwrap(),
            },
            op_id: None,
            created_at: TimestampMs(clock),
        }
    }

    fn spec_body(c: char) -> RevisionBody {
        RevisionBody::Unsupported {
            spec_version: 0,
            spec_hash: hash(c),
        }
    }

    fn id(n: u128) -> RevisionId {
        RevisionId::from_uuid(Uuid::from_u128(n))
    }

    #[test]
    fn leaves_exclude_parents_and_carry_parent_clock() {
        let all = vec![
            rev(1, None, 100, spec_body('a')),
            rev(2, Some(1), 200, spec_body('b')),
            rev(3, Some(1), 150, spec_body('c')),
        ];
        let leaves = leaves_of(&all);
        let mut ids: Vec<_> = leaves
            .iter()
            .map(|l| (l.revision.revision_id, l.parent_clock))
            .collect();
        ids.sort();
        assert_eq!(
            ids,
            vec![
                (id(2), Some(RevisionClock(100))),
                (id(3), Some(RevisionClock(100)))
            ]
        );
    }

    #[test]
    fn head_is_max_clock_then_max_revision_id() {
        let all = vec![
            rev(1, None, 100, spec_body('a')),
            rev(5, Some(1), 300, spec_body('b')),
            rev(7, Some(1), 300, spec_body('c')),
            rev(9, Some(1), 299, spec_body('d')),
        ];
        let leaves = leaves_of(&all);
        assert_eq!(select_head(&leaves).unwrap().head.revision_id, id(7));
    }

    #[test]
    fn ancestor_with_forged_greater_clock_still_loses_to_its_leaf() {
        // Clocks normally increase along a chain; a forged or merged row can break that.
        // The leaf filter keeps an ancestor from ever winning again.
        let all = vec![
            rev(1, None, 9_999, spec_body('a')),
            rev(2, Some(1), 100, spec_body('b')),
        ];
        let leaves = leaves_of(&all);
        assert_eq!(select_head(&leaves).unwrap().head.revision_id, id(2));
    }

    #[test]
    fn empty_set_has_no_head() {
        assert!(select_head(&[]).is_none());
    }

    #[test]
    fn tombstone_head_reports_deleted() {
        let all = vec![
            rev(1, None, 100, spec_body('a')),
            rev(2, Some(1), 200, RevisionBody::Tombstone),
        ];
        let leaves = leaves_of(&all);
        let view = select_head(&leaves).unwrap();
        assert!(view.head.is_tombstone());
        assert_eq!(view.head.content_key(), ContentKey::Tombstone);
    }

    #[test]
    fn unsupported_head_is_selected_not_skipped() {
        let all = vec![
            rev(1, None, 100, spec_body('a')),
            rev(
                2,
                Some(1),
                200,
                RevisionBody::Unsupported {
                    spec_version: 2,
                    spec_hash: hash('e'),
                },
            ),
        ];
        let leaves = leaves_of(&all);
        assert_eq!(select_head(&leaves).unwrap().head.revision_id, id(2));
    }

    #[test]
    fn conflicts_exclude_same_content_and_old_orphans() {
        // root(1) -> 2 (head candidate, clock 300) ; sibling 3 same content as 2 ; sibling 4 different content ;
        // 6 is an "orphan" leaf from an old branch with clock below the head's parent clock.
        let all = vec![
            rev(1, None, 100, spec_body('a')),
            rev(2, Some(1), 300, spec_body('b')),
            rev(3, Some(1), 250, spec_body('b')),
            rev(4, Some(1), 200, spec_body('c')),
            rev(6, None, 50, spec_body('f')),
        ];
        let leaves = leaves_of(&all);
        let view = select_head(&leaves).unwrap();
        assert_eq!(view.head.revision_id, id(2));
        let conflict_ids: Vec<_> = view.conflicts.iter().map(|r| r.revision_id).collect();
        assert_eq!(conflict_ids, vec![id(4)]);
    }

    #[test]
    fn conflicts_are_sorted_newest_first() {
        let all = vec![
            rev(1, None, 100, spec_body('a')),
            rev(2, Some(1), 400, spec_body('b')),
            rev(3, Some(1), 200, spec_body('c')),
            rev(4, Some(1), 300, spec_body('d')),
        ];
        let leaves = leaves_of(&all);
        let ids: Vec<_> = select_head(&leaves)
            .unwrap()
            .conflicts
            .iter()
            .map(|r| r.revision_id)
            .collect();
        assert_eq!(ids, vec![id(4), id(3)]);
    }
}
