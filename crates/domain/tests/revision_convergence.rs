#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Model-based tests for monitor revision head selection (ADR-0005).
//!
//! The model: three replicas with skewed wall clocks. Each replica writes revisions on top of
//! its *local* head and receives other replicas' revisions in arbitrary order. Replicas
//! never share a revision id: every write gets a fresh id, as the real service does.

use meshuptime_domain::ids::{MonitorId, NodeId, PrincipalId, RevisionId};
use meshuptime_domain::monitor::{
    Author, CheckSpec, CompactionPolicy, HeartbeatCheck, MonitorRevision, MonitorSpec,
    MonitoringPolicy, RevisionBody, RevisionKind, RevisionMeta, canonical_json, leaves_of,
    plan_compaction, select_head, spec_hash,
};
use meshuptime_domain::time::{TimestampMs, next_clock};
use proptest::prelude::*;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use uuid::Uuid;

const REPLICAS: usize = 3;

fn spec(content: u8) -> MonitorSpec {
    MonitorSpec {
        name: format!("monitor-{content}"),
        check: CheckSpec::Heartbeat(HeartbeatCheck { grace_secs: 60 }),
        interval_secs: 60,
        timeout_ms: 1000,
        enabled: true,
        policy: MonitoringPolicy::AllEligible,
        health: Default::default(),
    }
}

fn spec_body(content: u8) -> RevisionBody {
    let spec = spec(content);
    let spec_hash = spec_hash(&canonical_json(&spec));
    RevisionBody::Spec {
        spec: Box::new(spec),
        spec_hash,
    }
}

#[derive(Clone, Debug)]
enum Op {
    Root {
        replica: usize,
        content: u8,
    },
    Update {
        replica: usize,
        content: u8,
    },
    Delete {
        replica: usize,
    },
    /// Re-send the content of an earlier write from another replica (a client retry).
    Retry {
        replica: usize,
        op: usize,
    },
    DeliverOne {
        from: usize,
        to: usize,
        pick: usize,
    },
    DeliverAll {
        from: usize,
        to: usize,
    },
    Tick {
        ms: u16,
    },
    /// Run revision compaction on one replica's local view (deletes propagate later).
    Compact {
        replica: usize,
    },
    DeliverDeletes {
        from: usize,
        to: usize,
    },
}

fn op_strategy() -> impl Strategy<Value = Op> {
    prop_oneof![
        1 => (0..REPLICAS, 0u8..4).prop_map(|(replica, content)| Op::Root { replica, content }),
        4 => (0..REPLICAS, 0u8..4).prop_map(|(replica, content)| Op::Update { replica, content }),
        1 => (0..REPLICAS).prop_map(|replica| Op::Delete { replica }),
        1 => (0..REPLICAS, 0usize..64).prop_map(|(replica, op)| Op::Retry { replica, op }),
        3 => (0..REPLICAS, 0..REPLICAS, 0usize..64).prop_map(|(from, to, pick)| Op::DeliverOne { from, to, pick }),
        1 => (0..REPLICAS, 0..REPLICAS).prop_map(|(from, to)| Op::DeliverAll { from, to }),
        2 => (0u16..5000).prop_map(|ms| Op::Tick { ms }),
        2 => (0..REPLICAS).prop_map(|replica| Op::Compact { replica }),
        2 => (0..REPLICAS, 0..REPLICAS).prop_map(|(from, to)| Op::DeliverDeletes { from, to }),
    ]
}

struct World {
    replicas: Vec<BTreeMap<RevisionId, MonitorRevision>>,
    skew_ms: [i64; REPLICAS],
    now_ms: i64,
    next_id: u128,
    /// (was a root?, body) of every write, for retries.
    writes: Vec<(bool, RevisionBody)>,
    /// Revision ids each replica has deleted; a delete wins over any later delivery.
    deleted: Vec<BTreeSet<RevisionId>>,
    /// Every revision ever written, ignoring deletions.
    all_written: BTreeMap<RevisionId, MonitorRevision>,
}

impl World {
    fn new(skew_ms: [i64; REPLICAS]) -> Self {
        World {
            replicas: vec![BTreeMap::new(); REPLICAS],
            skew_ms,
            now_ms: 1_000_000,
            next_id: 1,
            writes: vec![],
            deleted: vec![BTreeSet::new(); REPLICAS],
            all_written: BTreeMap::new(),
        }
    }

    /// Scrambled but unique ids, so id order does not follow creation order.
    fn fresh_id(&mut self) -> RevisionId {
        let n = self.next_id;
        self.next_id += 1;
        RevisionId::from_uuid(Uuid::from_u128(
            n.wrapping_mul(0x9E37_79B9_7F4A_7C15_F39C_C060_5CED_C835),
        ))
    }

    fn local_head(&self, replica: usize) -> Option<MonitorRevision> {
        let all: Vec<_> = self.replicas[replica].values().cloned().collect();
        let leaves = leaves_of(&all);
        select_head(&leaves).map(|v| v.head.clone())
    }

    fn write(&mut self, replica: usize, as_root: bool, body: RevisionBody) {
        let parent = if as_root {
            None
        } else {
            self.local_head(replica)
        };
        let now = TimestampMs(self.now_ms + self.skew_ms[replica]);
        let clock = next_clock(parent.as_ref().map(|p| p.clock), now).expect("clock in range");
        let kind = match (&body, parent.is_some()) {
            (RevisionBody::Tombstone, _) => RevisionKind::Delete,
            (_, false) => RevisionKind::Create,
            (_, true) => RevisionKind::Update,
        };
        let revision = MonitorRevision {
            revision_id: self.fresh_id(),
            monitor_id: MonitorId::from_uuid(Uuid::from_u128(42)),
            parent: parent.map(|p| p.revision_id),
            clock,
            kind,
            body: body.clone(),
            author: Author {
                node_id: NodeId::from_uuid(Uuid::from_u128(replica as u128)),
                principal: PrincipalId::new("p").unwrap(),
            },
            op_id: None,
            created_at: now,
        };
        self.writes.push((as_root, body));
        self.all_written
            .insert(revision.revision_id, revision.clone());
        self.replicas[replica].insert(revision.revision_id, revision);
    }

    fn apply(&mut self, op: &Op) {
        match *op {
            Op::Root { replica, content } => self.write(replica, true, spec_body(content)),
            Op::Update { replica, content } => {
                let as_root = self.replicas[replica].is_empty();
                self.write(replica, as_root, spec_body(content));
            }
            Op::Delete { replica } => {
                if !self.replicas[replica].is_empty() {
                    self.write(replica, false, RevisionBody::Tombstone);
                }
            }
            Op::Retry { replica, op } => {
                if !self.writes.is_empty() {
                    let (was_root, body) = self.writes[op % self.writes.len()].clone();
                    let as_root = was_root || self.replicas[replica].is_empty();
                    self.write(replica, as_root, body);
                }
            }
            Op::DeliverOne { from, to, pick } => {
                let picked = self.replicas[from]
                    .values()
                    .nth(pick % self.replicas[from].len().max(1))
                    .cloned();
                if let Some(r) = picked {
                    self.receive(to, r);
                }
            }
            Op::DeliverAll { from, to } => {
                let all: Vec<_> = self.replicas[from].values().cloned().collect();
                for r in all {
                    self.receive(to, r);
                }
            }
            Op::Tick { ms } => self.now_ms += i64::from(ms),
            Op::Compact { replica } => self.compact(replica),
            Op::DeliverDeletes { from, to } => {
                let ids: Vec<_> = self.deleted[from].iter().copied().collect();
                for id in ids {
                    self.replicas[to].remove(&id);
                    self.deleted[to].insert(id);
                }
            }
        }
    }

    /// Deliver one revision; a replica that already deleted it ignores it (delete wins).
    fn receive(&mut self, to: usize, r: MonitorRevision) {
        if !self.deleted[to].contains(&r.revision_id) {
            self.replicas[to].insert(r.revision_id, r);
        }
    }

    fn compact(&mut self, replica: usize) {
        let all: Vec<_> = self.replicas[replica].values().cloned().collect();
        let leaves = leaves_of(&all);
        let Some(head) = select_head(&leaves).map(|v| v.head.revision_id) else {
            return;
        };
        let leaf_ids: HashSet<RevisionId> = leaves.iter().map(|l| l.revision.revision_id).collect();
        let metas: Vec<RevisionMeta> = all
            .iter()
            .map(|r| RevisionMeta {
                revision_id: r.revision_id,
                parent: r.parent,
                clock: r.clock,
                created_at: r.created_at,
            })
            .collect();
        let now = TimestampMs(self.now_ms + self.skew_ms[replica]);
        let policy = CompactionPolicy::new(2, 0).unwrap();
        for id in plan_compaction(&metas, head, &leaf_ids, now, &policy) {
            self.replicas[replica].remove(&id);
            self.deleted[replica].insert(id);
        }
    }

    fn deliver_everything(&mut self) {
        let deleted: BTreeSet<RevisionId> = self.deleted.iter().flatten().copied().collect();
        let mut union = BTreeMap::new();
        for r in &self.replicas {
            union.extend(
                r.iter()
                    .filter(|(k, _)| !deleted.contains(k))
                    .map(|(k, v)| (*k, v.clone())),
            );
        }
        for (i, r) in self.replicas.iter_mut().enumerate() {
            *r = union.clone();
            self.deleted[i] = deleted.clone();
        }
    }

    /// Head over every revision ever written, as if nothing had been compacted.
    fn uncompacted_head(&self) -> Option<RevisionId> {
        let all: Vec<_> = self.all_written.values().cloned().collect();
        let leaves = leaves_of(&all);
        select_head(&leaves).map(|v| v.head.revision_id)
    }
}

fn run(ops: &[Op], skew: [i64; REPLICAS]) -> World {
    let mut w = World::new(skew);
    for op in ops {
        w.apply(op);
    }
    w.deliver_everything();
    w
}

fn world_strategy() -> impl Strategy<Value = (Vec<Op>, [i64; REPLICAS])> {
    (
        proptest::collection::vec(op_strategy(), 1..80),
        proptest::array::uniform3(-10_000i64..10_000),
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn replicas_converge_after_full_delivery((ops, skew) in world_strategy()) {
        let w = run(&ops, skew);
        let heads: Vec<_> = (0..REPLICAS).map(|r| w.local_head(r).map(|h| h.revision_id)).collect();
        prop_assert!(heads.windows(2).all(|p| p[0] == p[1]), "heads differ: {heads:?}");
    }

    #[test]
    fn head_is_never_an_ancestor((ops, skew) in world_strategy()) {
        let w = run(&ops, skew);
        if let Some(head) = w.local_head(0) {
            let has_child = w.replicas[0].values().any(|r| r.parent == Some(head.revision_id));
            prop_assert!(!has_child, "head {} has a child", head.revision_id);
        }
    }

    #[test]
    fn compaction_in_any_order_never_changes_converged_head((ops, skew) in world_strategy()) {
        let w = run(&ops, skew);
        let expected = w.uncompacted_head();
        for r in 0..REPLICAS {
            prop_assert_eq!(w.local_head(r).map(|h| h.revision_id), expected, "replica {} head differs", r);
        }
    }

    #[test]
    fn child_clock_exceeds_parent_clock((ops, skew) in world_strategy()) {
        let w = run(&ops, skew);
        let all = &w.replicas[0];
        for r in all.values() {
            if let Some(p) = r.parent.and_then(|p| all.get(&p)) {
                prop_assert!(r.clock > p.clock, "child {} clock {:?} <= parent {:?}", r.revision_id, r.clock, p.clock);
            }
        }
    }
}

/// The adversarial review's sequence (ADR-0004 counterexample), replayed with random ids.
#[test]
fn review_sequence_edit_is_never_undone_by_its_ancestor() {
    let mut w = World::new([0, 0, 0]);
    let (a, c) = (0, 2);
    w.write(a, true, spec_body(1)); // R1 at clock 1_000_000
    let r1 = w.local_head(a).unwrap();
    w.now_ms += 5;
    w.write(a, false, spec_body(2)); // R2: edit of R1
    let r2 = w.local_head(a).unwrap();
    assert_eq!(r2.parent, Some(r1.revision_id));
    w.now_ms += 1000;
    w.write(c, true, spec_body(1)); // C retries the keyed create before seeing R1: new root R1'
    let r1_retry = w.local_head(c).unwrap();
    w.deliver_everything();

    for replica in 0..REPLICAS {
        let all: Vec<_> = w.replicas[replica].values().cloned().collect();
        let leaves = leaves_of(&all);
        let view = select_head(&leaves).unwrap();
        assert_ne!(
            view.head.revision_id, r1.revision_id,
            "the ancestor must never be head again"
        );
        assert_eq!(
            view.head.revision_id, r1_retry.revision_id,
            "the later concurrent root wins by clock"
        );
        let conflicts: Vec<_> = view.conflicts.iter().map(|r| r.revision_id).collect();
        assert_eq!(
            conflicts,
            vec![r2.revision_id],
            "the superseded edit is reported, not lost"
        );
    }
}
