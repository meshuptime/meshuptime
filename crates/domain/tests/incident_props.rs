#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Incident properties: the fold, the canonical pick and rendezvous ownership give the same
//! answer whatever order the rows arrive in.

use meshuptime_domain::ids::{IncidentEventId, IncidentId, MonitorId, NodeId, PrincipalId};
use meshuptime_domain::incident::*;
use meshuptime_domain::monitor::Author;
use meshuptime_domain::rendezvous;
use meshuptime_domain::time::{RevisionClock, TimestampMs};
use proptest::prelude::*;
use uuid::Uuid;

fn inc(n: u128) -> IncidentId {
    IncidentId::from_uuid(Uuid::from_u128(n))
}

fn mon(n: u128) -> MonitorId {
    MonitorId::from_uuid(Uuid::from_u128(n))
}

fn node(n: u128) -> NodeId {
    NodeId::from_uuid(Uuid::from_u128(n))
}

fn identity(n: u128, kind: IncidentKind, opened_at: i64) -> IncidentIdentity {
    IncidentIdentity {
        incident_id: inc(n),
        kind,
        monitor_id: Some(mon(1)),
        opened_at: TimestampMs(opened_at),
        created_by_node: node(7),
        created_by: PrincipalId::system(),
        created_op: None,
    }
}

fn event(id: u128, n: u128, clock: i64, who: &str, change: IncidentChange) -> IncidentEvent {
    IncidentEvent {
        event_id: IncidentEventId::from_uuid(Uuid::from_u128(id)),
        incident_id: inc(n),
        clock: RevisionClock(clock),
        change,
        author: Author {
            node_id: node(7),
            principal: PrincipalId::new(who).unwrap(),
        },
        created_at: TimestampMs(clock),
    }
}

fn by(by: ResolvedBy) -> Resolution {
    Resolution { by, message: None }
}

fn arb_by() -> impl Strategy<Value = ResolvedBy> {
    prop::sample::select(vec![ResolvedBy::Auto, ResolvedBy::User])
}

fn arb_change() -> impl Strategy<Value = IncidentChange> {
    prop_oneof![
        Just(IncidentChange::Detected(Detected {
            state: "down".into(),
            reason: "rule_met".into(),
        })),
        Just(IncidentChange::Confirmed),
        Just(IncidentChange::Acknowledged),
        Just(IncidentChange::Cancelled),
        arb_by().prop_map(|b| IncidentChange::Resolved(by(b))),
        arb_by().prop_map(|b| IncidentChange::Reopened(by(b))),
        (2u128..4).prop_map(|n| IncidentChange::Merged(MergedInto { into: inc(n) })),
        prop::sample::select(vec![Progress::Investigating, Progress::Monitoring]).prop_map(
            |status| IncidentChange::Update(Update {
                status,
                message: "m".into(),
                impact: Some(Impact::Minor),
                monitors: None,
            })
        ),
        (0i64..4).prop_map(|s| IncidentChange::Scheduled(Scheduled {
            title: "t".into(),
            monitors: vec![mon(1)],
            starts_at_ms: s * 100,
            ends_at_ms: s * 100 + 50,
            message: None,
        })),
        Just(IncidentChange::Opened(Opened {
            title: "t".into(),
            impact: Impact::Major,
            monitors: vec![mon(2)],
            message: None,
        })),
    ]
}

fn arb_kind() -> impl Strategy<Value = IncidentKind> {
    prop::sample::select(vec![
        IncidentKind::Auto,
        IncidentKind::Manual,
        IncidentKind::Maintenance,
    ])
}

fn arb_events() -> impl Strategy<Value = (IncidentKind, Vec<IncidentEvent>, Vec<IncidentEvent>)> {
    (
        arb_kind(),
        prop::collection::vec(
            (
                0i64..5,
                prop::sample::select(vec!["system", "user:a"]),
                arb_change(),
            ),
            0..14,
        ),
    )
        .prop_map(|(kind, raw)| {
            let events: Vec<IncidentEvent> = raw
                .into_iter()
                .enumerate()
                .map(|(i, (clock, who, change))| event(i as u128 + 1, 1, clock, who, change))
                .collect();
            (kind, events)
        })
        .prop_flat_map(|(k, v)| (Just(k), Just(v.clone()), Just(v).prop_shuffle()))
}

proptest! {
    #[test]
    fn fold_is_order_independent((kind, events, shuffled) in arb_events()) {
        let id = identity(1, kind, 0);
        let a = fold(&id, &events);
        let mut reversed = events.clone();
        reversed.reverse();
        prop_assert_eq!(&a, &fold(&id, &reversed));
        prop_assert_eq!(&a, &fold(&id, &shuffled));
    }

    #[test]
    fn canonical_is_the_earliest_and_order_independent(
        raw in prop::collection::vec(
            (arb_kind(), 0i64..6, prop::collection::vec(arb_change(), 0..3)),
            0..8,
        ),
        rotate in 0usize..8,
    ) {
        let rows: Vec<(IncidentIdentity, IncidentState)> = raw
            .into_iter()
            .enumerate()
            .map(|(i, (kind, opened, changes))| {
                let n = i as u128 + 1;
                let id = identity(n, kind, opened);
                let events: Vec<IncidentEvent> = changes
                    .into_iter()
                    .enumerate()
                    .map(|(j, c)| event(n * 100 + j as u128, n, opened + j as i64, "system", c))
                    .collect();
                let state = fold(&id, &events);
                (id, state)
            })
            .collect();
        let picked = canonical(&rows);
        let eligible = |(id, state): &&(IncidentIdentity, IncidentState)| {
            id.kind == IncidentKind::Auto
                && matches!(state.lifecycle, Lifecycle::Provisional | Lifecycle::Open)
        };
        let expected = rows
            .iter()
            .filter(eligible)
            .map(|(id, _)| (id.opened_at, id.incident_id))
            .min()
            .map(|(_, id)| id);
        prop_assert_eq!(picked, expected);
        // Nothing eligible has an earlier key than the pick.
        if let Some(p) = picked {
            let (pid, _) = rows.iter().find(|(id, _)| id.incident_id == p).unwrap();
            for (id, _) in rows.iter().filter(eligible) {
                prop_assert!((pid.opened_at, pid.incident_id) <= (id.opened_at, id.incident_id));
            }
        }
        let mut rotated = rows.clone();
        if !rotated.is_empty() {
            let k = rotate % rotated.len();
            rotated.rotate_left(k);
        }
        rotated.reverse();
        prop_assert_eq!(picked, canonical(&rotated));
    }

    #[test]
    fn owner_is_deterministic_and_moves_only_departed_keys(
        ids in prop::collection::btree_set(1u128..1000, 1..8),
        keys in prop::collection::vec(prop::collection::vec(any::<u8>(), 0..8), 1..20),
        drop_ix in any::<prop::sample::Index>(),
    ) {
        let nodes: Vec<NodeId> = ids.iter().copied().map(node).collect();
        let mut reversed = nodes.clone();
        reversed.reverse();
        let departed = nodes[drop_ix.index(nodes.len())];
        let rest: Vec<NodeId> = nodes.iter().copied().filter(|n| *n != departed).collect();
        for key in &keys {
            let o = rendezvous::owner(key, &nodes);
            prop_assert!(o.is_some());
            prop_assert!(nodes.contains(&o.unwrap()));
            prop_assert_eq!(o, rendezvous::owner(key, &reversed));
            if o != Some(departed) {
                prop_assert_eq!(o, rendezvous::owner(key, &rest));
            }
        }
    }
}
