#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Node identity, actor binding, warm-up and readiness: no runtime involved.

use meshuptime_application::Clock;
use meshuptime_domain::ids::{ActorId, NodeId};
use meshuptime_domain::mesh::WarmupState;
use meshuptime_domain::time::TimestampMs;
use meshuptime_mesh::{
    ActorChange, ReadinessInputs, WarmupInput, WarmupMachine, compute_readiness,
    load_or_create_identity, record_actor,
};
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};
use uuid::Uuid;

struct At(i64);

impl Clock for At {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.0)
    }
}

fn node(n: u128) -> NodeId {
    NodeId::from_uuid(Uuid::from_u128(n))
}

fn actor(c: char) -> ActorId {
    ActorId::parse(&c.to_string().repeat(32)).unwrap()
}

#[test]
fn identity_created_once_then_reloaded() {
    let dir = tempfile::tempdir().unwrap();
    let first = load_or_create_identity(dir.path(), None, &At(1_000)).unwrap();
    assert_eq!(first.created_at, TimestampMs(1_000));
    assert_eq!(first.last_actor_id, None);
    let again = load_or_create_identity(dir.path(), None, &At(9_999)).unwrap();
    assert_eq!(again, first, "reloaded, not minted again");
    let mode = std::fs::metadata(dir.path().join("node.json"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
    assert!(!dir.path().join("node.json.tmp").exists());
}

#[test]
fn configured_id_is_used_and_must_match_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let id = load_or_create_identity(dir.path(), Some(node(7)), &At(1)).unwrap();
    assert_eq!(id.node_id, node(7));
    assert_eq!(
        load_or_create_identity(dir.path(), Some(node(7)), &At(2))
            .unwrap()
            .node_id,
        node(7)
    );
    let err = load_or_create_identity(dir.path(), Some(node(8)), &At(3))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains(&node(7).to_string()) && err.contains(&node(8).to_string()),
        "{err}"
    );
}

#[test]
fn corrupt_identity_file_is_an_error_not_a_new_identity() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("node.json");
    std::fs::write(&path, "{garbage").unwrap();
    let err = load_or_create_identity(dir.path(), None, &At(1))
        .unwrap_err()
        .to_string();
    assert!(err.contains(&path.display().to_string()), "{err}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        "{garbage",
        "left untouched"
    );
}

#[test]
fn unwritable_data_dir_is_actionable_error() {
    let dir = tempfile::tempdir().unwrap();
    // A data_dir under a regular file can never be created, not even by root (CI runs as root).
    let file = dir.path().join("file");
    std::fs::write(&file, b"").unwrap();
    let under_file = file.join("data");
    let err = load_or_create_identity(&under_file, None, &At(1))
        .unwrap_err()
        .to_string();
    assert!(err.contains(&under_file.display().to_string()), "{err}");

    // A read-only directory: permissions bind everyone but a privileged user.
    let locked = dir.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
    let privileged = std::fs::write(locked.join("probe"), b"").is_ok();
    let result = load_or_create_identity(&locked, None, &At(1));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
    if !privileged {
        let err = result.unwrap_err().to_string();
        assert!(err.contains(&locked.display().to_string()), "{err}");
    }
}

#[test]
fn actor_change_detects_wipe() {
    let dir = tempfile::tempdir().unwrap();
    load_or_create_identity(dir.path(), None, &At(1)).unwrap();
    assert_eq!(
        record_actor(dir.path(), &actor('a')).unwrap(),
        ActorChange::First
    );
    assert_eq!(
        record_actor(dir.path(), &actor('a')).unwrap(),
        ActorChange::Same
    );
    assert_eq!(
        record_actor(dir.path(), &actor('b')).unwrap(),
        ActorChange::Changed {
            previous: actor('a')
        }
    );
    let reloaded = load_or_create_identity(dir.path(), None, &At(2)).unwrap();
    assert_eq!(reloaded.last_actor_id, Some(actor('b')));
}

fn input(peer: bool, gaps: Option<i64>, counts: (u64, u64, u64), now: Instant) -> WarmupInput {
    WarmupInput {
        peer_heartbeat_seen: peer,
        gaps,
        counts,
        now,
    }
}

#[test]
fn warmup_not_required_in_standalone() {
    let t0 = Instant::now();
    let mut m = WarmupMachine::new(false, Duration::from_secs(120), t0);
    assert_eq!(
        m.step(input(false, Some(5), (0, 0, 0), t0)),
        WarmupState::NotRequired
    );
}

#[test]
fn warmup_completes_on_peer_and_stable_counts() {
    let t0 = Instant::now();
    let mut m = WarmupMachine::new(true, Duration::from_secs(120), t0);
    let at = |s: u64| t0 + Duration::from_secs(s);
    assert_eq!(
        m.step(input(false, None, (1, 1, 1), at(2))),
        WarmupState::Waiting,
        "no peer yet"
    );
    assert_eq!(
        m.step(input(true, None, (5, 9, 2), at(4))),
        WarmupState::Waiting,
        "counts still moving"
    );
    assert_eq!(
        m.step(input(true, None, (5, 9, 2), at(6))),
        WarmupState::Waiting
    );
    assert_eq!(
        m.step(input(true, Some(0), (5, 9, 2), at(8))),
        WarmupState::Complete
    );
    assert_eq!(
        m.step(input(false, Some(9), (0, 0, 0), at(200))),
        WarmupState::Complete,
        "terminal"
    );
}

#[test]
fn warmup_blocks_while_gaps_positive() {
    let t0 = Instant::now();
    let mut m = WarmupMachine::new(true, Duration::from_secs(120), t0);
    for s in 1..10 {
        let state = m.step(input(true, Some(3), (5, 9, 2), t0 + Duration::from_secs(s)));
        assert_eq!(state, WarmupState::Waiting);
    }
    assert_eq!(
        m.step(input(
            true,
            Some(0),
            (5, 9, 2),
            t0 + Duration::from_secs(10)
        )),
        WarmupState::Complete
    );
}

#[test]
fn warmup_times_out_to_timed_out() {
    let t0 = Instant::now();
    let mut m = WarmupMachine::new(true, Duration::from_secs(120), t0);
    assert_eq!(
        m.step(input(false, None, (0, 0, 0), t0 + Duration::from_secs(119))),
        WarmupState::Waiting
    );
    assert_eq!(
        m.step(input(false, None, (0, 0, 0), t0 + Duration::from_secs(120))),
        WarmupState::TimedOut
    );
    assert!(WarmupState::TimedOut.allows_ready());
}

fn healthy(now: Instant) -> ReadinessInputs {
    ReadinessInputs {
        local_read_ok: true,
        last_write_ok_at: Some(now),
        heartbeat_interval: Duration::from_secs(5),
        schema_ok: true,
        warmup: WarmupState::Complete,
        shutting_down: false,
        now,
    }
}

#[test]
fn ready_requires_all_conditions() {
    let now = Instant::now();
    assert!(compute_readiness(healthy(now)).ready);
    let broken: [fn(&mut ReadinessInputs); 6] = [
        |i| i.local_read_ok = false,
        |i| i.last_write_ok_at = None,
        |i| i.schema_ok = false,
        |i| i.warmup = WarmupState::Waiting,
        |i| i.shutting_down = true,
        |i| i.warmup = WarmupState::Waiting,
    ];
    for (n, f) in broken.iter().enumerate() {
        let mut i = healthy(now);
        f(&mut i);
        assert!(!compute_readiness(i).ready, "condition {n}");
    }
    let snapshot = compute_readiness(healthy(now));
    assert!(
        snapshot.local_read_ok
            && snapshot.local_write_ok
            && snapshot.schema_ok
            && !snapshot.shutting_down
    );
}

#[test]
fn partition_alone_does_not_unready() {
    // Readiness takes no peer input at all: unreachable or down peers cannot make this node
    // unready while its own storage works (the runtime test checks the same end to end).
    let now = Instant::now();
    let mut i = healthy(now);
    i.warmup = WarmupState::NotRequired;
    assert!(compute_readiness(i).ready);
}

#[test]
fn write_failures_for_three_intervals_unready() {
    let now = Instant::now() + Duration::from_secs(60);
    let mut i = healthy(now);
    i.last_write_ok_at = Some(now - Duration::from_millis(14_900));
    assert!(compute_readiness(i).ready, "within 3 intervals");
    i.last_write_ok_at = Some(now - Duration::from_millis(15_100));
    let s = compute_readiness(i);
    assert!(
        !s.ready && !s.local_write_ok,
        "more than 3 intervals since the last successful write"
    );
}
