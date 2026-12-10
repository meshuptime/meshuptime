//! The behavioural contract every storage implementation must satisfy. Each check panics
//! with its own name on failure. Run against the memory store in unit tests and against real
//! Corrosion in `meshuptime-storage-corrosion`'s integration tests.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use crate::{
    AuditRepository, AuthWrite, InsertOutcome, MonitorIdentity, MonitorRepository,
    MonitorRevisionRepository, NodeRepository, StorageHealth, UserRepository,
};
use meshuptime_domain::auth::{
    AuditAction, AuditEvent, AuditTargetKind, CredentialKind, CredentialRecord, PasskeyRecord,
    Profile, Role, Scope, TokenHash, UserChange, UserEvent, UserIdentity, UserStatus, Username,
};
use meshuptime_domain::config_doc::{ConfigDocEvent, ConfigDocIdentity, DocChange, DocType};
use meshuptime_domain::ids::{
    ActorId, AttemptId, AuditEventId, BootId, ConfigDocEventId, ConfigDocId, CredentialId,
    IncidentEventId, IncidentId, MonitorId, NodeId, NotificationId, OperationId, PasskeyId,
    PrincipalId, RevisionId, UserEventId, UserId,
};
use meshuptime_domain::incident::{
    Detected, Impact, IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind, Opened,
};
use meshuptime_domain::monitor::{
    Author, CheckSpec, HeartbeatCheck, MonitorRevision, MonitorSpec, MonitorType, MonitoringPolicy,
    RevisionBody, RevisionKind, canonical_json, spec_hash,
};
use meshuptime_domain::node::{GeoPoint, NodeHeartbeat, NodeRegistration, NodeRole, NodeRunState};
use meshuptime_domain::notify::{
    Attempt, NodeNotifiers, Notification, NotifyOn, Outcome, Payload, render_test,
};
use meshuptime_domain::time::{RevisionClock, TimestampMs};
use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use uuid::Uuid;

/// Everything a full store implements.
pub trait Store:
    MonitorRepository + MonitorRevisionRepository + NodeRepository + StorageHealth
{
}
impl<T> Store for T where
    T: MonitorRepository + MonitorRevisionRepository + NodeRepository + StorageHealth
{
}

pub fn monitor_id(n: u128) -> MonitorId {
    MonitorId::from_uuid(Uuid::from_u128(n))
}

pub fn revision_id(n: u128) -> RevisionId {
    RevisionId::from_uuid(Uuid::from_u128(n))
}

pub fn node_id(n: u128) -> NodeId {
    NodeId::from_uuid(Uuid::from_u128(n))
}

pub fn op(c: char) -> OperationId {
    OperationId::parse(&c.to_string().repeat(64)).unwrap()
}

pub fn spec(name: &str) -> MonitorSpec {
    MonitorSpec {
        name: name.to_string(),
        check: CheckSpec::Heartbeat(HeartbeatCheck { grace_secs: 30 }),
        interval_secs: 60,
        timeout_ms: 1000,
        enabled: true,
        policy: MonitoringPolicy::AllEligible,
        health: Default::default(),
    }
}

pub fn spec_body(name: &str) -> RevisionBody {
    let spec = spec(name);
    let spec_hash = spec_hash(&canonical_json(&spec));
    RevisionBody::Spec {
        spec: Box::new(spec),
        spec_hash,
    }
}

pub fn revision(
    monitor: MonitorId,
    id: RevisionId,
    parent: Option<RevisionId>,
    clock: i64,
    body: RevisionBody,
    op_id: Option<OperationId>,
) -> MonitorRevision {
    let kind = match (&body, parent) {
        (RevisionBody::Tombstone, _) => RevisionKind::Delete,
        (_, None) => RevisionKind::Create,
        (_, Some(_)) => RevisionKind::Update,
    };
    MonitorRevision {
        revision_id: id,
        monitor_id: monitor,
        parent,
        clock: RevisionClock(clock),
        kind,
        body,
        author: Author {
            node_id: node_id(900),
            principal: PrincipalId::new("bootstrap-admin").unwrap(),
        },
        op_id,
        created_at: TimestampMs(clock),
    }
}

pub fn identity(monitor: MonitorId) -> MonitorIdentity {
    MonitorIdentity {
        monitor_id: monitor,
        created_at: TimestampMs(1_000),
        created_by: node_id(900),
        created_op: None,
    }
}

pub fn registration(n: u128, name: &str) -> NodeRegistration {
    NodeRegistration {
        node_id: node_id(n),
        name: name.to_string(),
        region: "eu-west".to_string(),
        deployment_id: "dev".to_string(),
        app_version: "0.1.0".to_string(),
        schema_version: 1,
        corrosion_actor_id: None,
        roles: vec![NodeRole::Api, NodeRole::Worker],
        capabilities: vec![MonitorType::Http, MonitorType::Tcp],
        capacity: 100,
        labels: BTreeMap::new(),
        geo: None,
        registered_at: TimestampMs(1_000),
        updated_at: TimestampMs(1_000),
    }
}

pub fn heartbeat(n: u128, boot: u128, seq: u64) -> NodeHeartbeat {
    NodeHeartbeat {
        node_id: node_id(n),
        boot_id: BootId::from_uuid(Uuid::from_u128(boot)),
        seq,
        sent_at: TimestampMs(i64::try_from(seq).unwrap() * 1000),
        state: NodeRunState::Running,
        ready: true,
    }
}

/// Run every check, each on a fresh store from `make`.
pub async fn run_all<S, F, Fut>(make: F)
where
    S: Store,
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
{
    create_is_idempotent(&make().await).await;
    append_and_get_round_trip(&make().await).await;
    revisions_for_returns_all_revisions_of_requested_monitors(&make().await).await;
    find_by_op_returns_all_revisions_with_op(&make().await).await;
    list_identities_is_keyset_ordered_by_monitor_id(&make().await).await;
    history_pages_by_clock_desc(&make().await).await;
    delete_is_idempotent_and_never_resurrects(&make().await).await;
    heartbeat_seq_never_regresses(&make().await).await;
    registration_upsert_replaces_all_columns(&make().await).await;
    registration_write_is_validated(&make().await).await;
    health_reports_compatible_schema(&make().await).await;
}

pub async fn create_is_idempotent<S: Store>(s: &S) {
    let m = monitor_id(1);
    let r = revision(
        m,
        revision_id(10),
        None,
        1000,
        spec_body("a"),
        Some(op('a')),
    );
    assert_eq!(
        s.create(&identity(m), &r).await.unwrap(),
        InsertOutcome::Inserted,
        "create_is_idempotent: first create"
    );
    assert_eq!(
        s.create(&identity(m), &r).await.unwrap(),
        InsertOutcome::AlreadyExisted,
        "create_is_idempotent: replay"
    );
    assert_eq!(
        s.count_monitors().await.unwrap(),
        1,
        "create_is_idempotent: one monitor"
    );
    assert_eq!(
        s.count_revisions().await.unwrap(),
        1,
        "create_is_idempotent: one revision"
    );
    assert_eq!(
        s.get_identity(m).await.unwrap(),
        Some(Ok(identity(m))),
        "create_is_idempotent: identity"
    );
    assert_eq!(
        s.get_identity(monitor_id(2)).await.unwrap(),
        None,
        "create_is_idempotent: unknown identity"
    );
}

pub async fn append_and_get_round_trip<S: Store>(s: &S) {
    let m = monitor_id(1);
    let root = revision(
        m,
        revision_id(10),
        None,
        1000,
        spec_body("root 'quoted' 😀"),
        None,
    );
    let update = revision(
        m,
        revision_id(11),
        Some(revision_id(10)),
        2000,
        spec_body("updated"),
        Some(op('b')),
    );
    let tomb = revision(
        m,
        revision_id(12),
        Some(revision_id(11)),
        3000,
        RevisionBody::Tombstone,
        None,
    );
    s.create(&identity(m), &root).await.unwrap();
    assert_eq!(
        s.append(&update).await.unwrap(),
        InsertOutcome::Inserted,
        "append_and_get_round_trip: append"
    );
    assert_eq!(
        s.append(&update).await.unwrap(),
        InsertOutcome::AlreadyExisted,
        "append_and_get_round_trip: replay"
    );
    s.append(&tomb).await.unwrap();
    for r in [&root, &update, &tomb] {
        assert_eq!(
            s.get(r.revision_id).await.unwrap(),
            Some(Ok(r.clone())),
            "append_and_get_round_trip: {}",
            r.revision_id
        );
    }
    assert_eq!(
        s.get(revision_id(99)).await.unwrap(),
        None,
        "append_and_get_round_trip: unknown"
    );
}

pub async fn revisions_for_returns_all_revisions_of_requested_monitors<S: Store>(s: &S) {
    for m in 1..=3u128 {
        let root = revision(
            monitor_id(m),
            revision_id(m * 10),
            None,
            1000,
            spec_body("x"),
            None,
        );
        s.create(&identity(monitor_id(m)), &root).await.unwrap();
        s.append(&revision(
            monitor_id(m),
            revision_id(m * 10 + 1),
            Some(revision_id(m * 10)),
            2000,
            spec_body("y"),
            None,
        ))
        .await
        .unwrap();
    }
    let got: BTreeSet<RevisionId> = s
        .revisions_for(&[monitor_id(1), monitor_id(3)])
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.unwrap().revision_id)
        .collect();
    let want: BTreeSet<RevisionId> = [10, 11, 30, 31].into_iter().map(revision_id).collect();
    assert_eq!(
        got, want,
        "revisions_for_returns_all_revisions_of_requested_monitors"
    );
    assert!(
        s.revisions_for(&[]).await.unwrap().is_empty(),
        "revisions_for_returns_all_revisions_of_requested_monitors: empty"
    );
}

pub async fn find_by_op_returns_all_revisions_with_op<S: Store>(s: &S) {
    let m = monitor_id(1);
    s.create(
        &identity(m),
        &revision(
            m,
            revision_id(10),
            None,
            1000,
            spec_body("a"),
            Some(op('a')),
        ),
    )
    .await
    .unwrap();
    s.append(&revision(
        m,
        revision_id(11),
        None,
        1001,
        spec_body("a"),
        Some(op('a')),
    ))
    .await
    .unwrap();
    s.append(&revision(
        m,
        revision_id(12),
        Some(revision_id(10)),
        2000,
        spec_body("b"),
        Some(op('b')),
    ))
    .await
    .unwrap();
    let ids: BTreeSet<RevisionId> = s
        .find_by_op(&op('a'))
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.unwrap().revision_id)
        .collect();
    assert_eq!(
        ids,
        [10, 11].into_iter().map(revision_id).collect(),
        "find_by_op_returns_all_revisions_with_op"
    );
    assert!(
        s.find_by_op(&op('c')).await.unwrap().is_empty(),
        "find_by_op_returns_all_revisions_with_op: none"
    );
}

pub async fn list_identities_is_keyset_ordered_by_monitor_id<S: Store>(s: &S) {
    // Insert in a scrambled order; listing must be ascending by id.
    let mut order: Vec<u128> = (1..=120).collect();
    order.sort_by_key(|n| (n * 37) % 120);
    for n in order {
        let m = monitor_id(n);
        s.create(
            &identity(m),
            &revision(m, revision_id(1000 + n), None, 1000, spec_body("x"), None),
        )
        .await
        .unwrap();
    }
    let mut pages = Vec::new();
    let mut after = None;
    for _ in 0..4 {
        let page = s.list_identities(after.clone(), 50).await.unwrap();
        after = page.last_key.clone();
        pages.push(
            page.rows
                .into_iter()
                .map(|r| r.unwrap())
                .collect::<Vec<_>>(),
        );
    }
    assert_eq!(
        pages.iter().map(Vec::len).collect::<Vec<_>>(),
        vec![50, 50, 20, 0],
        "list_identities_is_keyset_ordered_by_monitor_id: page sizes"
    );
    assert_eq!(
        pages.concat(),
        (1..=120)
            .map(|n| identity(monitor_id(n)))
            .collect::<Vec<_>>(),
        "list_identities_is_keyset_ordered_by_monitor_id: order and content"
    );
    assert_eq!(
        s.list_identities(Some(monitor_id(119).to_string()), 50)
            .await
            .unwrap()
            .last_key,
        Some(monitor_id(120).to_string()),
        "list_identities_is_keyset_ordered_by_monitor_id: last_key is the raw key"
    );
}

pub async fn history_pages_by_clock_desc<S: Store>(s: &S) {
    let m = monitor_id(1);
    s.create(
        &identity(m),
        &revision(m, revision_id(1), None, 100, spec_body("1"), None),
    )
    .await
    .unwrap();
    for (id, clock) in [(2u128, 200i64), (3, 300), (4, 300), (5, 400)] {
        s.append(&revision(
            m,
            revision_id(id),
            Some(revision_id(1)),
            clock,
            spec_body(&id.to_string()),
            None,
        ))
        .await
        .unwrap();
    }
    let ids = |page: &crate::KeysetPage<MonitorRevision, crate::HistoryKey>| {
        page.rows
            .iter()
            .map(|r| r.as_ref().unwrap().revision_id)
            .collect::<Vec<_>>()
    };
    let p1 = s.history(m, None, 2).await.unwrap();
    assert_eq!(
        ids(&p1),
        vec![revision_id(5), revision_id(4)],
        "history_pages_by_clock_desc: page 1"
    );
    let p2 = s.history(m, p1.last_key.clone(), 2).await.unwrap();
    assert_eq!(
        ids(&p2),
        vec![revision_id(3), revision_id(2)],
        "history_pages_by_clock_desc: page 2 (tie on clock 300 broken by id desc)"
    );
    let p3 = s.history(m, p2.last_key.clone(), 2).await.unwrap();
    assert_eq!(
        ids(&p3),
        vec![revision_id(1)],
        "history_pages_by_clock_desc: page 3"
    );
    assert_eq!(
        p3.last_key,
        Some(crate::HistoryKey {
            clock_ms: 100,
            revision_id: revision_id(1).to_string()
        }),
        "history_pages_by_clock_desc: last_key is the raw key"
    );
}

pub async fn delete_is_idempotent_and_never_resurrects<S: Store>(s: &S) {
    let m = monitor_id(1);
    s.create(
        &identity(m),
        &revision(m, revision_id(1), None, 100, spec_body("1"), None),
    )
    .await
    .unwrap();
    s.append(&revision(
        m,
        revision_id(2),
        Some(revision_id(1)),
        200,
        spec_body("2"),
        None,
    ))
    .await
    .unwrap();
    s.append(&revision(
        m,
        revision_id(3),
        Some(revision_id(2)),
        300,
        spec_body("3"),
        None,
    ))
    .await
    .unwrap();
    assert_eq!(
        s.delete(&[revision_id(1), revision_id(2)]).await.unwrap(),
        2,
        "delete_is_idempotent_and_never_resurrects: delete"
    );
    assert_eq!(
        s.delete(&[revision_id(1)]).await.unwrap(),
        0,
        "delete_is_idempotent_and_never_resurrects: again"
    );
    assert_eq!(
        s.get(revision_id(1)).await.unwrap(),
        None,
        "delete_is_idempotent_and_never_resurrects: gone"
    );
    assert_eq!(
        s.count_revisions().await.unwrap(),
        1,
        "delete_is_idempotent_and_never_resurrects: count"
    );
    assert_eq!(
        s.count_monitors().await.unwrap(),
        1,
        "delete_is_idempotent_and_never_resurrects: identity kept"
    );
}

/// `seq` only ever grows, across boots and across a wiped database: a heartbeat with a lower
/// `seq` than the stored one is not applied, and the receipt says so.
pub async fn heartbeat_seq_never_regresses<S: Store>(s: &S) {
    let stored = |hbs: Vec<crate::Loaded<NodeHeartbeat>>| {
        let hb = hbs
            .into_iter()
            .map(|h| h.unwrap())
            .find(|h| h.node_id == node_id(1))
            .unwrap();
        (hb.boot_id, hb.seq)
    };
    let boot = |n: u128| BootId::from_uuid(Uuid::from_u128(n));
    let name = "heartbeat_seq_never_regresses";
    assert!(
        s.write_heartbeat(&heartbeat(1, 7, 500))
            .await
            .unwrap()
            .applied,
        "{name}: first write"
    );
    assert!(
        !s.write_heartbeat(&heartbeat(1, 7, 400))
            .await
            .unwrap()
            .applied,
        "{name}: same-boot regression"
    );
    assert!(
        !s.write_heartbeat(&heartbeat(1, 8, 450))
            .await
            .unwrap()
            .applied,
        "{name}: new boot below the stored seq"
    );
    assert_eq!(
        stored(s.heartbeats().await.unwrap()),
        (boot(7), 500),
        "{name}: regressions ignored"
    );
    assert!(
        s.write_heartbeat(&heartbeat(1, 8, 600))
            .await
            .unwrap()
            .applied,
        "{name}: new boot above it"
    );
    assert_eq!(
        stored(s.heartbeats().await.unwrap()),
        (boot(8), 600),
        "{name}: new boot"
    );
    let mut stopping = heartbeat(1, 8, 601);
    stopping.state = NodeRunState::Stopping;
    stopping.ready = false;
    assert!(s.write_heartbeat(&stopping).await.unwrap().applied);
    let hb = s
        .heartbeats()
        .await
        .unwrap()
        .into_iter()
        .map(|h| h.unwrap())
        .find(|h| h.node_id == node_id(1))
        .unwrap();
    assert_eq!(hb, stopping, "{name}: stopping round-trips");
}

pub async fn registration_upsert_replaces_all_columns<S: Store>(s: &S) {
    let v1 = registration(1, "node-a");
    let receipt = s.upsert_registration(&v1).await.unwrap();
    assert!(
        receipt.applied,
        "registration_upsert_replaces_all_columns: applied"
    );
    assert!(
        receipt.actor_id.is_some(),
        "registration_upsert_replaces_all_columns: actor reported"
    );
    let mut v2 = registration(1, "node-a-renamed");
    v2.region = "us-east".into();
    v2.labels.insert("tier".into(), "edge".into());
    v2.geo = Some(GeoPoint {
        lat: 48.85,
        lon: 2.35,
    });
    v2.corrosion_actor_id = Some(ActorId::parse("d5f143e7ba65421c938c850ce78fc9f2").unwrap());
    v2.schema_version = 2;
    v2.roles = vec![NodeRole::Worker];
    v2.capabilities = vec![MonitorType::Dns];
    v2.updated_at = TimestampMs(5_000);
    s.upsert_registration(&v2).await.unwrap();
    assert_eq!(
        s.registration(node_id(1)).await.unwrap(),
        Some(Ok(v2.clone())),
        "registration_upsert_replaces_all_columns: read back"
    );
    assert_eq!(
        s.registrations().await.unwrap(),
        vec![Ok(v2)],
        "registration_upsert_replaces_all_columns: list"
    );
    assert_eq!(
        s.registration(node_id(2)).await.unwrap(),
        None,
        "registration_upsert_replaces_all_columns: unknown"
    );
    assert_eq!(
        s.count_nodes().await.unwrap(),
        1,
        "registration_upsert_replaces_all_columns: count"
    );
}

pub async fn registration_write_is_validated<S: Store>(s: &S) {
    // Readers are lenient, so the writer must not store a row its peers would mis-handle.
    let mut r = registration(1, "node-a");
    r.labels = (0..33)
        .map(|i| (format!("k{i}"), "v".to_string()))
        .collect();
    let res = s.upsert_registration(&r).await;
    assert!(
        matches!(res, Err(crate::StorageError::Rejected(_))),
        "registration_write_is_validated: too many labels: {res:?}"
    );
    let mut r = registration(1, "node-a");
    r.name = String::new();
    let res = s.upsert_registration(&r).await;
    assert!(
        matches!(res, Err(crate::StorageError::Rejected(_))),
        "registration_write_is_validated: empty name: {res:?}"
    );
    assert_eq!(
        s.count_nodes().await.unwrap(),
        0,
        "registration_write_is_validated: nothing written"
    );
}

pub async fn health_reports_compatible_schema<S: Store>(s: &S) {
    s.ping().await.unwrap();
    let status = s.schema_status().await.unwrap();
    assert!(
        status.compatible,
        "health_reports_compatible_schema: {:?}",
        status.missing
    );
    s.replication().await.unwrap();
}

// ---------------------------------------------------------------------------------------
// Auth contract (users, user events, credentials, passkeys, audit).
// ---------------------------------------------------------------------------------------

/// Everything the auth services need from a store.
pub trait AuthStore: UserRepository + AuditRepository {}
impl<T> AuthStore for T where T: UserRepository + AuditRepository {}

pub fn user_id(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(n))
}

pub fn credential_id(n: u128) -> CredentialId {
    CredentialId::from_uuid(Uuid::from_u128(n))
}

pub fn passkey_id(n: u128) -> PasskeyId {
    PasskeyId::from_uuid(Uuid::from_u128(n))
}

pub fn user_event_id(n: u128) -> UserEventId {
    UserEventId::from_uuid(Uuid::from_u128(n))
}

pub fn audit_id(n: u128) -> AuditEventId {
    AuditEventId::from_uuid(Uuid::from_u128(n))
}

fn principal() -> PrincipalId {
    PrincipalId::new("bootstrap-admin").unwrap()
}

pub fn user_identity(n: u128, username: &str) -> UserIdentity {
    UserIdentity {
        user_id: user_id(n),
        username: Some(Username::parse(username).unwrap()),
        created_at: TimestampMs(1_000),
        created_by_node: node_id(1),
        created_by: principal(),
        created_op: None,
    }
}

pub fn user_event(id: u128, user: u128, clock: i64, change: UserChange) -> UserEvent {
    UserEvent {
        event_id: user_event_id(id),
        user_id: user_id(user),
        clock: RevisionClock(clock),
        change,
        author: Author {
            node_id: node_id(1),
            principal: principal(),
        },
        created_at: TimestampMs(clock),
    }
}

/// An API token never expires; sessions and enrollments expire at `expires`.
pub fn credential(
    id: u128,
    user: u128,
    kind: CredentialKind,
    expires: Option<i64>,
) -> CredentialRecord {
    CredentialRecord {
        credential_id: credential_id(id),
        user_id: Some(user_id(user)),
        kind,
        name: if kind == CredentialKind::ApiToken {
            "ci".to_string()
        } else {
            String::new()
        },
        secret_hash: TokenHash::parse(&format!("{:064x}", id)).unwrap(),
        scopes: if kind == CredentialKind::ApiToken {
            vec![Scope::MonitorsRead, Scope::MonitorsWrite]
        } else {
            vec![]
        },
        created_at: TimestampMs(1_000),
        expires_at: expires.map(TimestampMs),
        revoked_at: None,
        retires: None,
        created_by_node: node_id(1),
        created_by: principal(),
    }
}

/// A bootstrap credential as a file-derived one is stored: no owner, no scopes, no expiry,
/// created at 0 by the nil node.
pub fn bootstrap_credential(id: u128) -> CredentialRecord {
    CredentialRecord {
        credential_id: credential_id(id),
        user_id: None,
        kind: CredentialKind::Bootstrap,
        name: "bootstrap".to_string(),
        secret_hash: TokenHash::parse(&format!("{:064x}", id)).unwrap(),
        scopes: vec![],
        created_at: TimestampMs(0),
        expires_at: None,
        revoked_at: None,
        retires: None,
        created_by_node: NodeId::from_uuid(Uuid::nil()),
        created_by: PrincipalId::bootstrap(),
    }
}

pub fn passkey(id: u128, user: u128, credential: &str) -> PasskeyRecord {
    PasskeyRecord {
        passkey_id: passkey_id(id),
        user_id: user_id(user),
        credential_id: credential.to_string(),
        name: "laptop".to_string(),
        passkey_json: r#"{"cred":{"counter":0}}"#.to_string(),
        created_at: TimestampMs(1_000),
        created_by_node: node_id(1),
    }
}

pub fn audit_event(id: u128, at: i64) -> AuditEvent {
    let mut details = serde_json::Map::new();
    details.insert("role".into(), serde_json::Value::from("editor"));
    AuditEvent::new(
        audit_id(id),
        TimestampMs(at),
        node_id(1),
        principal(),
        AuditAction::UserUpdated,
        (AuditTargetKind::User, user_id(1).to_string()),
    )
    .with_details(details)
    .with_request_id(Some(format!("req-{id}")))
}

fn ok<T: std::fmt::Debug>(rows: Vec<crate::Loaded<T>>, check: &str) -> Vec<T> {
    rows.into_iter()
        .map(|r| r.unwrap_or_else(|e| panic!("{check}: unexpected invalid row {e:?}")))
        .collect()
}

pub async fn run_auth_all<S, F, Fut>(make: F)
where
    S: AuthStore,
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
{
    auth_batch_is_atomic(&make().await).await;
    user_round_trip_and_events(&make().await).await;
    users_by_username_finds_all_matches(&make().await).await;
    list_users_keyset(&make().await).await;
    credential_round_trip_and_delete_is_idempotent(&make().await).await;
    credentials_for_user_filters_kind(&make().await).await;
    cluster_token_round_trips(&make().await).await;
    expired_credentials_before(&make().await).await;
    bootstrap_rows_have_no_owner_and_round_trip(&make().await).await;
    an_enrollment_carries_the_credential_it_retires(&make().await).await;
    revoke_marks_and_never_deletes(&make().await).await;
    a_revocation_that_arrives_before_its_credential_still_applies(&make().await).await;
    insert_if_absent_keeps_a_revoked_row_revoked(&make().await).await;
    delete_of_a_bootstrap_row_is_rejected(&make().await).await;
    revoke_is_only_for_bootstrap_credentials(&make().await).await;
    compaction_never_selects_bootstrap_rows(&make().await).await;
    list_credentials_keyset_by_kind(&make().await).await;
    passkeys_by_credential_and_user(&make().await).await;
    any_passkey_follows_the_rows(&make().await).await;
    audit_pages_newest_first(&make().await).await;
    audit_before_cutoff(&make().await).await;
    inserts_are_idempotent(&make().await).await;
    scrub_user_clears_username_and_is_idempotent(&make().await).await;
    delete_user_event_removes_only_that_event(&make().await).await;
    batched_reads_return_only_the_requested_rows(&make().await).await;
}

pub async fn auth_batch_is_atomic<S: AuthStore>(s: &S) {
    let mut bad = credential(10, 1, CredentialKind::ApiToken, None);
    bad.scopes.clear();
    let err = s
        .apply(&[
            AuthWrite::InsertUser(user_identity(1, "ada")),
            AuthWrite::InsertCredential(bad),
        ])
        .await
        .unwrap_err();
    assert!(
        matches!(err, crate::StorageError::Rejected(_)),
        "auth_batch_is_atomic: {err:?}"
    );
    assert!(
        s.get_user(user_id(1)).await.unwrap().is_none(),
        "auth_batch_is_atomic: nothing written"
    );
    assert_eq!(
        s.count_users().await.unwrap(),
        0,
        "auth_batch_is_atomic: count"
    );
}

pub async fn user_round_trip_and_events<S: AuthStore>(s: &S) {
    let ident = user_identity(1, "ada");
    let events = [
        user_event(11, 1, 100, UserChange::Role(Role::Editor)),
        user_event(12, 1, 100, UserChange::Status(UserStatus::Active)),
        user_event(
            13,
            1,
            101,
            UserChange::Profile(Profile {
                display_name: Some("Ada Lovelace".into()),
                email: Some("ada@example.com".into()),
            }),
        ),
        user_event(
            14,
            1,
            102,
            UserChange::CredentialsRevokedBefore(TimestampMs(5_000)),
        ),
        user_event(15, 2, 100, UserChange::Role(Role::Admin)),
    ];
    let mut batch = vec![AuthWrite::InsertUser(ident.clone())];
    batch.extend(events.iter().cloned().map(AuthWrite::InsertUserEvent));
    let receipt = s.apply(&batch).await.unwrap();
    assert!(receipt.applied, "user_round_trip_and_events: applied");
    let got = s.get_user(user_id(1)).await.unwrap().unwrap().unwrap();
    assert_eq!(got, ident, "user_round_trip_and_events: identity");
    let mine = ok(
        s.user_events(&[user_id(1)]).await.unwrap(),
        "user_round_trip_and_events",
    );
    assert_eq!(
        mine,
        events[..4].to_vec(),
        "user_round_trip_and_events: events in clock order"
    );
    let both = ok(
        s.user_events(&[user_id(1), user_id(2)]).await.unwrap(),
        "user_round_trip_and_events",
    );
    assert_eq!(both.len(), 5, "user_round_trip_and_events: batched read");
    assert_eq!(
        s.count_users().await.unwrap(),
        1,
        "user_round_trip_and_events: count"
    );
    assert!(s.get_user(user_id(9)).await.unwrap().is_none());
}

pub async fn users_by_username_finds_all_matches<S: AuthStore>(s: &S) {
    s.apply(&[
        AuthWrite::InsertUser(user_identity(1, "ada")),
        AuthWrite::InsertUser(user_identity(2, "ada")),
        AuthWrite::InsertUser(user_identity(3, "bob")),
    ])
    .await
    .unwrap();
    let ada = Username::parse("ada").unwrap();
    let mut ids: Vec<UserId> = ok(
        s.users_by_username(&ada).await.unwrap(),
        "users_by_username",
    )
    .into_iter()
    .map(|u| u.user_id)
    .collect();
    ids.sort();
    assert_eq!(
        ids,
        vec![user_id(1), user_id(2)],
        "users_by_username_finds_all_matches"
    );
    let nobody = Username::parse("carol").unwrap();
    assert!(s.users_by_username(&nobody).await.unwrap().is_empty());
}

pub async fn list_users_keyset<S: AuthStore>(s: &S) {
    let batch: Vec<AuthWrite> = (1..=5u128)
        .map(|n| AuthWrite::InsertUser(user_identity(n, &format!("user{n}"))))
        .collect();
    s.apply(&batch).await.unwrap();
    let mut seen = Vec::new();
    let mut after = None;
    loop {
        let page = s.list_users(after.clone(), 2).await.unwrap();
        let n = page.rows.len();
        seen.extend(
            ok(page.rows, "list_users_keyset")
                .into_iter()
                .map(|u| u.user_id),
        );
        after = page.last_key;
        if n < 2 {
            break;
        }
    }
    assert_eq!(
        seen,
        (1..=5u128).map(user_id).collect::<Vec<_>>(),
        "list_users_keyset"
    );
}

pub async fn credential_round_trip_and_delete_is_idempotent<S: AuthStore>(s: &S) {
    let c = credential(10, 1, CredentialKind::Session, Some(9_000));
    s.apply(&[AuthWrite::InsertCredential(c.clone())])
        .await
        .unwrap();
    assert_eq!(
        s.get_credential(credential_id(10))
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        c,
        "credential_round_trip: read back"
    );
    let first = s
        .apply(&[AuthWrite::DeleteCredential(credential_id(10))])
        .await
        .unwrap();
    assert!(first.applied, "credential delete: applied");
    let second = s
        .apply(&[AuthWrite::DeleteCredential(credential_id(10))])
        .await
        .unwrap();
    assert!(
        !second.applied,
        "credential delete twice: second is a no-op"
    );
    assert!(s.get_credential(credential_id(10)).await.unwrap().is_none());
}

pub async fn credentials_for_user_filters_kind<S: AuthStore>(s: &S) {
    s.apply(&[
        AuthWrite::InsertCredential(credential(10, 1, CredentialKind::Session, Some(9_000))),
        AuthWrite::InsertCredential(credential(11, 1, CredentialKind::ApiToken, None)),
        AuthWrite::InsertCredential(credential(12, 1, CredentialKind::ApiToken, Some(9_000))),
        AuthWrite::InsertCredential(credential(13, 2, CredentialKind::ApiToken, None)),
    ])
    .await
    .unwrap();
    let ids: Vec<CredentialId> = ok(
        s.credentials_for_user(user_id(1), CredentialKind::ApiToken)
            .await
            .unwrap(),
        "credentials_for_user",
    )
    .into_iter()
    .map(|c| c.credential_id)
    .collect();
    assert_eq!(
        ids,
        vec![credential_id(11), credential_id(12)],
        "credentials_for_user_filters_kind"
    );
}

pub async fn cluster_token_round_trips<S: AuthStore>(s: &S) {
    let mut c = credential(20, 1, CredentialKind::ApiToken, None);
    c.kind = CredentialKind::ClusterToken;
    c.user_id = None;
    s.apply(&[AuthWrite::InsertCredential(c.clone())])
        .await
        .unwrap();
    let back = s.get_credential(credential_id(20)).await.unwrap().unwrap();
    assert_eq!(
        back.unwrap(),
        c,
        "cluster_token_round_trips: read back with no owner"
    );
    let listed: Vec<CredentialId> = ok(
        s.list_credentials(CredentialKind::ClusterToken, None, 10)
            .await
            .unwrap()
            .rows,
        "cluster_token_round_trips: list",
    )
    .into_iter()
    .map(|c| c.credential_id)
    .collect();
    assert_eq!(listed, vec![credential_id(20)], "cluster_token_round_trips");
    let owned = ok(
        s.credentials_for_user(user_id(1), CredentialKind::ApiToken)
            .await
            .unwrap(),
        "cluster_token_round_trips: for_user",
    );
    assert!(owned.is_empty(), "cluster_token_round_trips: not a user's");
}

pub async fn expired_credentials_before<S: AuthStore>(s: &S) {
    s.apply(&[
        AuthWrite::InsertCredential(credential(10, 1, CredentialKind::Session, Some(2_000))),
        AuthWrite::InsertCredential(credential(11, 1, CredentialKind::Enrollment, Some(3_000))),
        AuthWrite::InsertCredential(credential(12, 1, CredentialKind::Session, Some(9_000))),
        AuthWrite::InsertCredential(credential(13, 1, CredentialKind::ApiToken, None)),
    ])
    .await
    .unwrap();
    let mut ids = s.expired_credentials(TimestampMs(5_000), 10).await.unwrap();
    ids.sort();
    assert_eq!(
        ids,
        vec![credential_id(10), credential_id(11)],
        "expired_credentials_before: tokens without expiry never listed"
    );
    assert_eq!(
        s.expired_credentials(TimestampMs(5_000), 1)
            .await
            .unwrap()
            .len(),
        1
    );
}

pub async fn bootstrap_rows_have_no_owner_and_round_trip<S: AuthStore>(s: &S) {
    let c = bootstrap_credential(30);
    let receipt = s
        .apply(&[AuthWrite::InsertCredential(c.clone())])
        .await
        .unwrap();
    assert!(receipt.applied, "bootstrap_rows_round_trip: applied");
    let back = s.get_credential(credential_id(30)).await.unwrap().unwrap();
    assert_eq!(
        back.unwrap(),
        c,
        "bootstrap_rows_round_trip: read back with no owner"
    );
    let listed: Vec<CredentialId> = ok(
        s.list_credentials(CredentialKind::Bootstrap, None, 10)
            .await
            .unwrap()
            .rows,
        "bootstrap_rows_round_trip: list",
    )
    .into_iter()
    .map(|c| c.credential_id)
    .collect();
    assert_eq!(listed, vec![credential_id(30)], "bootstrap_rows_round_trip");
    let by_id = ok(
        s.credentials_by_ids(&[credential_id(30)]).await.unwrap(),
        "bootstrap_rows_round_trip: by ids",
    );
    assert_eq!(by_id, vec![c], "bootstrap_rows_round_trip: by ids");
}

pub async fn an_enrollment_carries_the_credential_it_retires<S: AuthStore>(s: &S) {
    let mut e = credential(31, 1, CredentialKind::Enrollment, Some(9_000));
    e.retires = Some(credential_id(30));
    s.apply(&[
        AuthWrite::InsertCredential(bootstrap_credential(30)),
        AuthWrite::InsertCredential(e.clone()),
    ])
    .await
    .unwrap();
    let back = s.get_credential(credential_id(31)).await.unwrap().unwrap();
    assert_eq!(back.unwrap(), e, "an_enrollment_carries_retires: read back");
    let plain = credential(32, 1, CredentialKind::Enrollment, Some(9_000));
    s.apply(&[AuthWrite::InsertCredential(plain.clone())])
        .await
        .unwrap();
    let back = s
        .get_credential(credential_id(32))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(back.retires, None, "an_enrollment_carries_retires: none");
    // Every read path carries the mark.
    let mut by_ids = ok(
        s.credentials_by_ids(&[credential_id(31), credential_id(32)])
            .await
            .unwrap(),
        "an_enrollment_carries_retires: by ids",
    );
    by_ids.sort_by_key(|c| c.credential_id);
    assert_eq!(by_ids, vec![e.clone(), plain.clone()], "by ids");
    let for_user = ok(
        s.credentials_for_user(user_id(1), CredentialKind::Enrollment)
            .await
            .unwrap(),
        "an_enrollment_carries_retires: for user",
    );
    assert_eq!(for_user, vec![e.clone(), plain.clone()], "for user");
    let listed = ok(
        s.list_credentials(CredentialKind::Enrollment, None, 10)
            .await
            .unwrap()
            .rows,
        "an_enrollment_carries_retires: list",
    );
    assert_eq!(listed, vec![e, plain], "list");
    // Consuming the enrollment takes its mark along; the bootstrap row is untouched.
    let consumed = s
        .apply(&[AuthWrite::DeleteCredential(credential_id(31))])
        .await
        .unwrap();
    assert!(consumed.applied, "an_enrollment_carries_retires: consumed");
    assert!(s.get_credential(credential_id(31)).await.unwrap().is_none());
    assert_eq!(
        s.get_credential(credential_id(30))
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        bootstrap_credential(30),
        "an_enrollment_carries_retires: the retired credential is untouched"
    );
}

pub async fn revoke_marks_and_never_deletes<S: AuthStore>(s: &S) {
    let c = bootstrap_credential(30);
    s.apply(&[AuthWrite::InsertCredential(c.clone())])
        .await
        .unwrap();
    let first = s
        .apply(&[AuthWrite::RevokeCredential {
            id: credential_id(30),
            at: TimestampMs(5_000),
        }])
        .await
        .unwrap();
    assert!(first.applied, "revoke_marks: applied");
    let read = || async {
        s.get_credential(credential_id(30))
            .await
            .unwrap()
            .expect("revoke_marks: the row is still there")
            .unwrap()
    };
    let revoked = read().await;
    assert!(revoked.is_revoked(), "revoke_marks: revoked");
    assert_eq!(
        revoked,
        CredentialRecord {
            revoked_at: Some(TimestampMs(5_000)),
            ..c.clone()
        },
        "revoke_marks: only revoked_at changed"
    );
    let second = s
        .apply(&[AuthWrite::RevokeCredential {
            id: credential_id(30),
            at: TimestampMs(6_000),
        }])
        .await
        .unwrap();
    assert!(!second.applied, "revoke_marks: a second revoke is a no-op");
    assert_eq!(
        read().await.revoked_at,
        Some(TimestampMs(5_000)),
        "revoke_marks: the first timestamp is kept"
    );
    let want = CredentialRecord {
        revoked_at: Some(TimestampMs(5_000)),
        ..c
    };
    let listed = ok(
        s.list_credentials(CredentialKind::Bootstrap, None, 10)
            .await
            .unwrap()
            .rows,
        "revoke_marks: list",
    );
    assert_eq!(
        listed,
        vec![want.clone()],
        "revoke_marks: still listed, revoked"
    );
    let by_ids = ok(
        s.credentials_by_ids(&[credential_id(30)]).await.unwrap(),
        "revoke_marks: by ids",
    );
    assert_eq!(by_ids, vec![want], "revoke_marks: by ids, revoked");
}

/// A revoke that reaches a node before the credential it names still applies once the
/// credential arrives, and nothing deletes it on the way.
pub async fn a_revocation_that_arrives_before_its_credential_still_applies<S: AuthStore>(s: &S) {
    let early = s
        .apply(&[AuthWrite::RevokeCredential {
            id: credential_id(30),
            at: TimestampMs(5_000),
        }])
        .await
        .unwrap();
    assert!(early.applied, "revocation_first: the mark is written");
    assert!(
        s.get_credential(credential_id(30)).await.unwrap().is_none(),
        "revocation_first: revoking never creates a credential"
    );
    s.apply(&[AuthWrite::DeleteCredential(credential_id(30))])
        .await
        .unwrap();
    s.apply(&[AuthWrite::InsertCredential(bootstrap_credential(30))])
        .await
        .unwrap();
    let back = s
        .get_credential(credential_id(30))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        back.revoked_at,
        Some(TimestampMs(5_000)),
        "revocation_first: the credential arrives revoked"
    );
}

pub async fn insert_if_absent_keeps_a_revoked_row_revoked<S: AuthStore>(s: &S) {
    let c = bootstrap_credential(30);
    s.apply(&[AuthWrite::InsertCredential(c.clone())])
        .await
        .unwrap();
    s.apply(&[AuthWrite::RevokeCredential {
        id: credential_id(30),
        at: TimestampMs(5_000),
    }])
    .await
    .unwrap();
    let again = s
        .apply(&[AuthWrite::InsertCredential(c.clone())])
        .await
        .unwrap();
    assert!(
        !again.applied,
        "insert_if_absent_keeps_revoked: the insert is a no-op"
    );
    let back = s
        .get_credential(credential_id(30))
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        back.revoked_at,
        Some(TimestampMs(5_000)),
        "insert_if_absent_keeps_revoked: still revoked"
    );
}

pub async fn delete_of_a_bootstrap_row_is_rejected<S: AuthStore>(s: &S) {
    s.apply(&[AuthWrite::InsertCredential(bootstrap_credential(30))])
        .await
        .unwrap();
    let rejected = |r: Result<crate::WriteReceipt, crate::StorageError>, what: &str| {
        assert!(
            matches!(r, Err(crate::StorageError::Rejected(_))),
            "delete_of_a_bootstrap_row_is_rejected: {what}: {r:?}"
        );
    };
    rejected(
        s.apply(&[AuthWrite::DeleteCredential(credential_id(30))])
            .await,
        "alone",
    );
    rejected(
        s.apply(&[
            AuthWrite::InsertUser(user_identity(1, "ada")),
            AuthWrite::DeleteCredential(credential_id(30)),
        ])
        .await,
        "in a batch",
    );
    assert!(
        s.get_user(user_id(1)).await.unwrap().is_none(),
        "delete_of_a_bootstrap_row_is_rejected: nothing of the batch written"
    );
    rejected(
        s.apply(&[
            AuthWrite::InsertCredential(bootstrap_credential(31)),
            AuthWrite::DeleteCredential(credential_id(31)),
        ])
        .await,
        "inserted by the same batch",
    );
    assert!(
        s.get_credential(credential_id(30)).await.unwrap().is_some(),
        "delete_of_a_bootstrap_row_is_rejected: the row is still there"
    );
    assert!(
        s.get_credential(credential_id(31)).await.unwrap().is_none(),
        "delete_of_a_bootstrap_row_is_rejected: nothing of the batch written"
    );
    s.apply(&[AuthWrite::InsertCredential(credential(
        32,
        1,
        CredentialKind::Session,
        Some(9_000),
    ))])
    .await
    .unwrap();
    let other = s
        .apply(&[AuthWrite::DeleteCredential(credential_id(32))])
        .await
        .unwrap();
    assert!(
        other.applied,
        "delete_of_a_bootstrap_row_is_rejected: other kinds still delete"
    );
}

pub async fn revoke_is_only_for_bootstrap_credentials<S: AuthStore>(s: &S) {
    s.apply(&[
        AuthWrite::InsertCredential(credential(40, 1, CredentialKind::ApiToken, None)),
        AuthWrite::InsertCredential(credential(41, 1, CredentialKind::Session, Some(9_000))),
    ])
    .await
    .unwrap();
    let rejected = |r: Result<crate::WriteReceipt, crate::StorageError>, what: &str| {
        assert!(
            matches!(r, Err(crate::StorageError::Rejected(_))),
            "revoke_is_only_for_bootstrap_credentials: {what}: {r:?}"
        );
    };
    for id in [40, 41] {
        rejected(
            s.apply(&[AuthWrite::RevokeCredential {
                id: credential_id(id),
                at: TimestampMs(5_000),
            }])
            .await,
            "a stored token",
        );
    }
    let mut cluster = credential(42, 1, CredentialKind::ApiToken, None);
    cluster.kind = CredentialKind::ClusterToken;
    cluster.user_id = None;
    rejected(
        s.apply(&[
            AuthWrite::InsertCredential(cluster),
            AuthWrite::RevokeCredential {
                id: credential_id(42),
                at: TimestampMs(5_000),
            },
        ])
        .await,
        "inserted by the same batch",
    );
    assert!(
        s.get_credential(credential_id(42)).await.unwrap().is_none(),
        "revoke_is_only_for_bootstrap_credentials: nothing of the batch written"
    );
    let pre_revoked = CredentialRecord {
        revoked_at: Some(TimestampMs(5_000)),
        ..bootstrap_credential(43)
    };
    rejected(
        s.apply(&[AuthWrite::InsertCredential(pre_revoked)]).await,
        "inserted revoked",
    );
    for id in [40, 41] {
        let c = s
            .get_credential(credential_id(id))
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(
            !c.is_revoked(),
            "revoke_is_only_for_bootstrap_credentials: {id} untouched"
        );
    }
}

pub async fn compaction_never_selects_bootstrap_rows<S: AuthStore>(s: &S) {
    s.apply(&[
        AuthWrite::InsertCredential(bootstrap_credential(30)),
        AuthWrite::InsertCredential(credential(31, 1, CredentialKind::Session, Some(2_000))),
    ])
    .await
    .unwrap();
    s.apply(&[AuthWrite::RevokeCredential {
        id: credential_id(30),
        at: TimestampMs(3_000),
    }])
    .await
    .unwrap();
    let ids = s
        .expired_credentials(TimestampMs(i64::MAX), 10)
        .await
        .unwrap();
    assert_eq!(
        ids,
        vec![credential_id(31)],
        "compaction_never_selects_bootstrap_rows"
    );
}

pub async fn list_credentials_keyset_by_kind<S: AuthStore>(s: &S) {
    s.apply(&[
        AuthWrite::InsertCredential(credential(10, 1, CredentialKind::ApiToken, None)),
        AuthWrite::InsertCredential(credential(11, 2, CredentialKind::Session, Some(9_000))),
        AuthWrite::InsertCredential(credential(12, 2, CredentialKind::ApiToken, None)),
        AuthWrite::InsertCredential(credential(13, 3, CredentialKind::ApiToken, None)),
    ])
    .await
    .unwrap();
    let p1 = s
        .list_credentials(CredentialKind::ApiToken, None, 2)
        .await
        .unwrap();
    let p2 = s
        .list_credentials(CredentialKind::ApiToken, p1.last_key.clone(), 2)
        .await
        .unwrap();
    let ids: Vec<CredentialId> = ok(p1.rows, "list_credentials")
        .into_iter()
        .chain(ok(p2.rows, "list_credentials"))
        .map(|c| c.credential_id)
        .collect();
    assert_eq!(
        ids,
        vec![credential_id(10), credential_id(12), credential_id(13)],
        "list_credentials_keyset_by_kind"
    );
}

pub async fn passkeys_by_credential_and_user<S: AuthStore>(s: &S) {
    s.apply(&[
        AuthWrite::InsertPasskey(passkey(20, 1, "cred-a")),
        AuthWrite::InsertPasskey(passkey(21, 1, "cred-b")),
        AuthWrite::InsertPasskey(passkey(22, 2, "cred-c")),
    ])
    .await
    .unwrap();
    let mine: Vec<PasskeyId> = ok(s.passkeys_for_user(user_id(1)).await.unwrap(), "passkeys")
        .into_iter()
        .map(|p| p.passkey_id)
        .collect();
    assert_eq!(
        mine,
        vec![passkey_id(20), passkey_id(21)],
        "passkeys_for_user"
    );
    let found = ok(
        s.passkeys_by_credential("cred-c").await.unwrap(),
        "passkeys",
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].user_id, user_id(2), "passkeys_by_credential");
    assert_eq!(
        s.get_passkey(passkey_id(21))
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        passkey(21, 1, "cred-b")
    );
    s.apply(&[AuthWrite::DeletePasskey(passkey_id(21))])
        .await
        .unwrap();
    assert!(s.get_passkey(passkey_id(21)).await.unwrap().is_none());
    assert!(s.passkeys_by_credential("cred-b").await.unwrap().is_empty());
}

pub async fn any_passkey_follows_the_rows<S: AuthStore>(s: &S) {
    assert!(!s.any_passkey().await.unwrap(), "any_passkey: none yet");
    // Users and credentials without a passkey do not count.
    s.apply(&[
        AuthWrite::InsertUser(user_identity(1, "ada")),
        AuthWrite::InsertCredential(credential(10, 1, CredentialKind::Enrollment, Some(5_000))),
    ])
    .await
    .unwrap();
    assert!(!s.any_passkey().await.unwrap(), "any_passkey: users only");
    s.apply(&[
        AuthWrite::InsertPasskey(passkey(20, 1, "cred-a")),
        AuthWrite::InsertPasskey(passkey(21, 2, "cred-b")),
    ])
    .await
    .unwrap();
    assert!(s.any_passkey().await.unwrap(), "any_passkey: two");
    s.apply(&[AuthWrite::DeletePasskey(passkey_id(20))])
        .await
        .unwrap();
    assert!(s.any_passkey().await.unwrap(), "any_passkey: one left");
    s.apply(&[AuthWrite::DeletePasskey(passkey_id(21))])
        .await
        .unwrap();
    assert!(!s.any_passkey().await.unwrap(), "any_passkey: all deleted");
}

pub async fn audit_pages_newest_first<S: AuthStore>(s: &S) {
    let batch: Vec<AuthWrite> = [(1u128, 100i64), (2, 300), (3, 300), (4, 200), (5, 400)]
        .into_iter()
        .map(|(id, at)| AuthWrite::InsertAudit(audit_event(id, at)))
        .collect();
    s.apply(&batch).await.unwrap();
    let mut seen = Vec::new();
    let mut before = None;
    loop {
        let page = s.list_audit(before.clone(), 2).await.unwrap();
        let n = page.rows.len();
        seen.extend(ok(page.rows, "audit_pages").into_iter().map(|e| e.event_id));
        before = page.last_key;
        if n < 2 {
            break;
        }
    }
    assert_eq!(
        seen,
        vec![
            audit_id(5),
            audit_id(3),
            audit_id(2),
            audit_id(4),
            audit_id(1)
        ],
        "audit_pages_newest_first (ties broken by id desc)"
    );
    let first = s.list_audit(None, 1).await.unwrap();
    assert_eq!(
        ok(first.rows, "audit")[0],
        audit_event(5, 400),
        "audit round trip"
    );
}

pub async fn audit_before_cutoff<S: AuthStore>(s: &S) {
    let batch: Vec<AuthWrite> = [(1u128, 100i64), (2, 200), (3, 300)]
        .into_iter()
        .map(|(id, at)| AuthWrite::InsertAudit(audit_event(id, at)))
        .collect();
    s.apply(&batch).await.unwrap();
    let mut old = s.audit_before(TimestampMs(300), 10).await.unwrap();
    old.sort();
    assert_eq!(old, vec![audit_id(1), audit_id(2)], "audit_before_cutoff");
    s.apply(&[AuthWrite::DeleteAudit(audit_id(1))])
        .await
        .unwrap();
    assert_eq!(
        s.audit_before(TimestampMs(300), 10).await.unwrap(),
        vec![audit_id(2)]
    );
}

pub async fn inserts_are_idempotent<S: AuthStore>(s: &S) {
    let batch = vec![
        AuthWrite::InsertUser(user_identity(1, "ada")),
        AuthWrite::InsertUserEvent(user_event(11, 1, 100, UserChange::Role(Role::Viewer))),
        AuthWrite::InsertCredential(credential(10, 1, CredentialKind::ApiToken, None)),
        AuthWrite::InsertPasskey(passkey(20, 1, "cred-a")),
        AuthWrite::InsertAudit(audit_event(30, 100)),
    ];
    assert!(s.apply(&batch).await.unwrap().applied);
    let again = s.apply(&batch).await.unwrap();
    assert!(
        !again.applied,
        "inserts_are_idempotent: replay changes nothing"
    );
    assert_eq!(s.count_users().await.unwrap(), 1);
    assert_eq!(s.user_events(&[user_id(1)]).await.unwrap().len(), 1);
    assert_eq!(s.passkeys_for_user(user_id(1)).await.unwrap().len(), 1);
    assert_eq!(s.list_audit(None, 10).await.unwrap().rows.len(), 1);
}

pub async fn scrub_user_clears_username_and_is_idempotent<S: AuthStore>(s: &S) {
    s.apply(&[AuthWrite::InsertUser(user_identity(1, "ada@example.com"))])
        .await
        .unwrap();
    s.apply(&[AuthWrite::ScrubUser(user_id(1))]).await.unwrap();
    let got = s.get_user(user_id(1)).await.unwrap().unwrap().unwrap();
    assert_eq!(got.username, None, "scrub clears the username");
    assert_eq!(
        got.created_at,
        TimestampMs(1_000),
        "the rest of the identity stays"
    );
    let old = Username::parse("ada@example.com").unwrap();
    assert!(s.users_by_username(&old).await.unwrap().is_empty());
    s.apply(&[AuthWrite::ScrubUser(user_id(1))]).await.unwrap();
    assert_eq!(
        s.count_users().await.unwrap(),
        1,
        "scrubbed users still count"
    );
}

/// The audit log's label lookups: one read per kind, missing ids are simply absent, and a
/// scrubbed user is still returned (with no username).
pub async fn batched_reads_return_only_the_requested_rows<S: AuthStore>(s: &S) {
    s.apply(&[
        AuthWrite::InsertUser(user_identity(1, "ada")),
        AuthWrite::InsertUser(user_identity(2, "bob")),
        AuthWrite::InsertUser(user_identity(3, "cyd")),
        AuthWrite::InsertCredential(credential(10, 1, CredentialKind::ApiToken, None)),
        AuthWrite::InsertCredential(credential(11, 2, CredentialKind::Session, Some(9_000))),
        AuthWrite::InsertCredential(credential(12, 3, CredentialKind::ApiToken, None)),
        AuthWrite::InsertPasskey(passkey(20, 1, "cred-a")),
        AuthWrite::InsertPasskey(passkey(21, 2, "cred-b")),
        AuthWrite::ScrubUser(user_id(2)),
    ])
    .await
    .unwrap();

    let users = ok(
        s.users_by_ids(&[user_id(1), user_id(2), user_id(9), user_id(1)])
            .await
            .unwrap(),
        "users_by_ids",
    );
    let mut got: Vec<(UserId, Option<String>)> = users
        .iter()
        .map(|u| {
            (
                u.user_id,
                u.username.as_ref().map(|n| n.as_str().to_string()),
            )
        })
        .collect();
    got.sort_by_key(|(id, _)| id.to_string());
    assert_eq!(
        got,
        vec![(user_id(1), Some("ada".into())), (user_id(2), None)],
        "users_by_ids: requested rows only, scrubbed user has no name"
    );

    let creds = ok(
        s.credentials_by_ids(&[credential_id(10), credential_id(11), credential_id(99)])
            .await
            .unwrap(),
        "credentials_by_ids",
    );
    let mut ids: Vec<String> = creds.iter().map(|c| c.credential_id.to_string()).collect();
    ids.sort();
    assert_eq!(
        ids,
        vec![credential_id(10).to_string(), credential_id(11).to_string()],
        "credentials_by_ids"
    );

    let keys = ok(
        s.passkeys_by_ids(&[passkey_id(21), passkey_id(98)])
            .await
            .unwrap(),
        "passkeys_by_ids",
    );
    assert_eq!(keys.len(), 1, "passkeys_by_ids");
    assert_eq!(keys[0].passkey_id, passkey_id(21));

    assert!(s.users_by_ids(&[]).await.unwrap().is_empty());
    assert!(s.credentials_by_ids(&[]).await.unwrap().is_empty());
    assert!(s.passkeys_by_ids(&[]).await.unwrap().is_empty());
}

pub async fn delete_user_event_removes_only_that_event<S: AuthStore>(s: &S) {
    s.apply(&[
        AuthWrite::InsertUser(user_identity(1, "ada")),
        AuthWrite::InsertUserEvent(user_event(11, 1, 100, UserChange::Role(Role::Viewer))),
        AuthWrite::InsertUserEvent(user_event(
            12,
            1,
            101,
            UserChange::Profile(Profile {
                display_name: Some("Ada".into()),
                email: None,
            }),
        )),
    ])
    .await
    .unwrap();
    s.apply(&[AuthWrite::DeleteUserEvent(user_event_id(12))])
        .await
        .unwrap();
    let left = ok(
        s.user_events(&[user_id(1)]).await.unwrap(),
        "delete_user_event",
    );
    assert_eq!(
        left,
        vec![user_event(11, 1, 100, UserChange::Role(Role::Viewer))]
    );
}

// ---------------------------------------------------------------------------------------
// The mesh registry (ADR-0017).

use crate::{MeshRegistry, MeshWrite};
use meshuptime_domain::membership::{
    CertificateRecord, CrlRecord, EndpointRecord, EnrollmentRecord, EnrollmentUse, MemberRecord,
    MeshRole, RevocationRecord,
};

pub fn mesh_member(n: u128) -> MemberRecord {
    MemberRecord {
        node_id: node_id(n),
        cluster_id: Uuid::from_u128(0xc1),
        name: format!("node-{n}"),
        role: MeshRole::Full,
        enrollment_id: Uuid::from_u128(0xe000 + n),
        enrolled_at: TimestampMs(1_765_000_000_000),
        enrolled_by: node_id(1),
    }
}

pub fn mesh_certificate(serial: &str, node: u128, generation: u64) -> CertificateRecord {
    CertificateRecord {
        serial: serial.to_string(),
        node_id: node_id(node),
        generation,
        not_before: TimestampMs(1_765_000_000_000),
        not_after: TimestampMs(1_767_000_000_000),
        issued_by: node_id(1),
    }
}

pub fn mesh_revocation(node: u128) -> RevocationRecord {
    RevocationRecord {
        node_id: node_id(node),
        revoked_at: TimestampMs(1_765_000_100_000),
        revoked_by: node_id(1),
        reason: "decommissioned".into(),
    }
}

pub fn mesh_crl(authority: u128, number: u64) -> CrlRecord {
    CrlRecord {
        authority_id: node_id(authority),
        number,
        crl_pem: format!("-----BEGIN X509 CRL-----\nNUMBER{number}\n-----END X509 CRL-----\n"),
        revoked_count: u32::try_from(number).unwrap_or(0),
        issued_at: TimestampMs(1_765_000_000_000 + i64::try_from(number).unwrap_or(0)),
    }
}

pub fn mesh_enrollment(n: u128) -> EnrollmentRecord {
    EnrollmentRecord {
        enrollment_id: Uuid::from_u128(0xe000 + n),
        token_hash: format!("{n:064x}"),
        name: format!("node-{n}"),
        role: MeshRole::Full,
        node_id: None,
        expires_at: TimestampMs(1_765_003_600_000),
        created_at: TimestampMs(1_765_000_000_000),
        created_by: node_id(1),
    }
}

pub fn mesh_endpoints(node: u128, updated_at: i64, peer: &str) -> EndpointRecord {
    EndpointRecord {
        node_id: node_id(node),
        endpoints_json: format!("{{\"peer\":\"{peer}\"}}"),
        region: "eu".into(),
        zone: "a".into(),
        updated_at: TimestampMs(updated_at),
    }
}

fn rows<T>(loaded: Vec<crate::Loaded<T>>) -> Vec<T> {
    loaded.into_iter().map(Result::unwrap).collect()
}

pub async fn run_mesh_all<S, F, Fut>(make: F)
where
    S: MeshRegistry,
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
{
    mesh_rows_round_trip_and_inserts_are_idempotent(&make().await).await;
    mesh_crl_rows_are_their_owners_latest_and_endpoints_move_forward(&make().await).await;
    revoked_certificates_are_those_of_revoked_members(&make().await).await;
    mesh_batch_is_validated_and_atomic(&make().await).await;
    enrollment_use_is_a_separate_row(&make().await).await;
}

pub async fn mesh_rows_round_trip_and_inserts_are_idempotent<S: MeshRegistry>(s: &S) {
    let batch = vec![
        MeshWrite::InsertMember(mesh_member(2)),
        MeshWrite::InsertCertificate(mesh_certificate("4f02", 2, 1)),
        MeshWrite::InsertEnrollment(mesh_enrollment(2)),
        MeshWrite::PutEndpoints(mesh_endpoints(2, 10, "10.0.0.2:8790")),
    ];
    let receipt = s.apply_mesh(&batch).await.unwrap();
    assert!(
        receipt.applied,
        "mesh_rows_round_trip: first apply changed nothing"
    );
    let again = s.apply_mesh(&batch).await.unwrap();
    assert!(
        !again.applied,
        "mesh_rows_round_trip: a retried batch changed rows"
    );
    assert_eq!(rows(s.mesh_members().await.unwrap()), vec![mesh_member(2)]);
    assert_eq!(
        rows(s.mesh_certificates(node_id(2)).await.unwrap()),
        vec![mesh_certificate("4f02", 2, 1)]
    );
    assert!(s.mesh_certificates(node_id(3)).await.unwrap().is_empty());
    assert_eq!(
        s.mesh_enrollment(Uuid::from_u128(0xe002)).await.unwrap(),
        Some(Ok(mesh_enrollment(2)))
    );
    assert_eq!(
        s.mesh_enrollment(Uuid::from_u128(0xe009)).await.unwrap(),
        None
    );
    assert_eq!(
        rows(s.mesh_endpoints().await.unwrap()),
        vec![mesh_endpoints(2, 10, "10.0.0.2:8790")]
    );
    // A second generation for the same node is listed after the first.
    s.apply_mesh(&[MeshWrite::InsertCertificate(mesh_certificate("4f03", 2, 2))])
        .await
        .unwrap();
    let generations: Vec<u64> = rows(s.mesh_certificates(node_id(2)).await.unwrap())
        .iter()
        .map(|c| c.generation)
        .collect();
    assert_eq!(
        generations,
        vec![1, 2],
        "mesh_certificates: generation order"
    );
}

pub async fn mesh_crl_rows_are_their_owners_latest_and_endpoints_move_forward<S: MeshRegistry>(
    s: &S,
) {
    // A CRL row is its authority's latest write: readers order lists by the number signed
    // inside them, so the stored number guards nothing.
    s.apply_mesh(&[MeshWrite::PutCrl(mesh_crl(1, 2))])
        .await
        .unwrap();
    let rewritten = s
        .apply_mesh(&[MeshWrite::PutCrl(mesh_crl(1, 1))])
        .await
        .unwrap();
    assert!(
        rewritten.applied,
        "mesh_upserts: the owner's write was ignored"
    );
    assert_eq!(rows(s.mesh_crls().await.unwrap()), vec![mesh_crl(1, 1)]);
    let newer = s
        .apply_mesh(&[MeshWrite::PutCrl(mesh_crl(1, 3))])
        .await
        .unwrap();
    assert!(newer.applied);
    s.apply_mesh(&[MeshWrite::PutCrl(mesh_crl(5, 1))])
        .await
        .unwrap();
    assert_eq!(
        rows(s.mesh_crls().await.unwrap()),
        vec![mesh_crl(1, 3), mesh_crl(5, 1)],
        "mesh_upserts: one row per authority"
    );

    s.apply_mesh(&[MeshWrite::PutEndpoints(mesh_endpoints(2, 20, "new:1"))])
        .await
        .unwrap();
    let stale = s
        .apply_mesh(&[MeshWrite::PutEndpoints(mesh_endpoints(2, 10, "old:1"))])
        .await
        .unwrap();
    assert!(
        !stale.applied,
        "mesh_upserts: stale endpoints replaced newer ones"
    );
    assert_eq!(
        rows(s.mesh_endpoints().await.unwrap()),
        vec![mesh_endpoints(2, 20, "new:1")]
    );
}

pub async fn revoked_certificates_are_those_of_revoked_members<S: MeshRegistry>(s: &S) {
    s.apply_mesh(&[
        MeshWrite::InsertMember(mesh_member(2)),
        MeshWrite::InsertMember(mesh_member(3)),
        MeshWrite::InsertCertificate(mesh_certificate("4f02", 2, 1)),
        MeshWrite::InsertCertificate(mesh_certificate("4f22", 2, 2)),
        MeshWrite::InsertCertificate(mesh_certificate("4f03", 3, 1)),
    ])
    .await
    .unwrap();
    assert!(s.mesh_revoked_certificates().await.unwrap().is_empty());
    s.apply_mesh(&[MeshWrite::InsertRevocation(mesh_revocation(2))])
        .await
        .unwrap();
    // A second revocation of the same node (another admin, later) changes nothing.
    let mut again = mesh_revocation(2);
    again.revoked_by = node_id(3);
    again.revoked_at = TimestampMs(1_765_000_200_000);
    assert!(
        !s.apply_mesh(&[MeshWrite::InsertRevocation(again)])
            .await
            .unwrap()
            .applied
    );
    assert_eq!(
        rows(s.mesh_revocations().await.unwrap()),
        vec![mesh_revocation(2)]
    );
    let serials: Vec<String> = rows(s.mesh_revoked_certificates().await.unwrap())
        .into_iter()
        .map(|c| c.serial)
        .collect();
    assert_eq!(serials, vec!["4f02".to_string(), "4f22".to_string()]);
}

pub async fn mesh_batch_is_validated_and_atomic<S: MeshRegistry>(s: &S) {
    let mut bad = mesh_enrollment(4);
    bad.token_hash = "not hex".into();
    let err = s
        .apply_mesh(&[
            MeshWrite::InsertMember(mesh_member(4)),
            MeshWrite::InsertEnrollment(bad),
        ])
        .await
        .unwrap_err();
    assert!(
        matches!(err, crate::StorageError::Rejected(_)),
        "mesh_batch: {err:?}"
    );
    assert!(
        s.mesh_members().await.unwrap().is_empty(),
        "mesh_batch: a rejected batch wrote its valid rows"
    );
    let too_many: Vec<MeshWrite> = (0..=crate::MAX_MESH_BATCH as u128)
        .map(|n| MeshWrite::InsertMember(mesh_member(100 + n)))
        .collect();
    assert!(s.apply_mesh(&too_many).await.is_err());
}

pub async fn enrollment_use_is_a_separate_row<S: MeshRegistry>(s: &S) {
    let enrollment = mesh_enrollment(6);
    s.apply_mesh(&[MeshWrite::InsertEnrollment(enrollment.clone())])
        .await
        .unwrap();
    let id = enrollment.enrollment_id;
    assert_eq!(s.mesh_enrollment_use(id).await.unwrap(), None);
    let used = EnrollmentUse {
        enrollment_id: id,
        node_id: node_id(6),
        used_at: TimestampMs(1_765_000_050_000),
        used_by: node_id(1),
    };
    s.apply_mesh(&[MeshWrite::InsertEnrollmentUse(used.clone())])
        .await
        .unwrap();
    // A second consumption (another authority inside the replication window) is ignored.
    let mut second = used.clone();
    second.used_by = node_id(9);
    assert!(
        !s.apply_mesh(&[MeshWrite::InsertEnrollmentUse(second)])
            .await
            .unwrap()
            .applied
    );
    assert_eq!(s.mesh_enrollment_use(id).await.unwrap(), Some(Ok(used)));
    assert_eq!(s.mesh_enrollment(id).await.unwrap(), Some(Ok(enrollment)));
}

// ---------------------------------------------------------------------------------------
// Monitoring state (probe verdicts, heartbeat tokens and pings)

fn probe_state(
    monitor: u128,
    node: u128,
    verdict: meshuptime_domain::monitor::ProbeVerdict,
) -> meshuptime_domain::monitor::ProbeState {
    meshuptime_domain::monitor::ProbeState {
        monitor_id: monitor_id(monitor),
        node_id: NodeId::from_uuid(Uuid::from_u128(node)),
        region: "eu-west".into(),
        revision_id: revision_id(monitor * 100),
        verdict,
        observed_at_ms: 1_800_000_000_000,
        consecutive: 2,
        latency_ms: Some(42),
        message: "status 503 «unavailable»".into(),
        fingerprint: "0123456789abcdef".into(),
        window_start_ms: 0,
        failures: 0,
        successes: 0,
        errors: 0,
        target: None,
    }
}

fn token(monitor: u128, n: u8, at: i64) -> meshuptime_domain::monitor::HeartbeatToken {
    meshuptime_domain::monitor::HeartbeatToken {
        token_hash: format!("{:0>64}", format!("{n:x}")),
        monitor_id: monitor_id(monitor),
        issued_by: NodeId::from_uuid(Uuid::from_u128(9)),
        issued_at: TimestampMs(at),
    }
}

fn ping(monitor: u128, node: u128, at: i64) -> meshuptime_domain::monitor::HeartbeatPing {
    meshuptime_domain::monitor::HeartbeatPing {
        monitor_id: monitor_id(monitor),
        node_id: NodeId::from_uuid(Uuid::from_u128(node)),
        last_ping_at_ms: at,
    }
}

fn ok_rows<T>(rows: Vec<crate::Loaded<T>>) -> Vec<T> {
    rows.into_iter().map(|r| r.expect("a valid row")).collect()
}

pub async fn probe_states_are_owned_rows<S: crate::MonitoringState>(s: &S) {
    use crate::MonitoringWrite::{PutProbeState, WithdrawProbeState};
    use meshuptime_domain::monitor::ProbeVerdict::{Down, Up};
    let a = probe_state(1, 1, Up);
    let b = probe_state(1, 2, Down);
    let c = probe_state(2, 1, Up);
    s.apply_monitoring(&[
        PutProbeState(b.clone()),
        PutProbeState(a.clone()),
        PutProbeState(c.clone()),
    ])
    .await
    .unwrap();
    assert_eq!(
        ok_rows(s.probe_states(monitor_id(1)).await.unwrap()),
        vec![a.clone(), b.clone()]
    );
    assert_eq!(
        ok_rows(s.all_probe_states().await.unwrap()),
        vec![a.clone(), b.clone(), c.clone()]
    );
    // The owner's next write replaces its row entirely.
    let mut a2 = a.clone();
    a2.verdict = Down;
    a2.latency_ms = None;
    a2.message = String::new();
    s.apply_monitoring(&[PutProbeState(a2.clone())])
        .await
        .unwrap();
    assert_eq!(
        ok_rows(s.probe_states(monitor_id(1)).await.unwrap()),
        vec![a2, b.clone()]
    );
    // Withdrawing is idempotent.
    for _ in 0..2 {
        s.apply_monitoring(&[WithdrawProbeState {
            monitor_id: monitor_id(1),
            node_id: NodeId::from_uuid(Uuid::from_u128(1)),
            at_ms: 1_800_000_001_000,
        }])
        .await
        .unwrap();
    }
    assert_eq!(
        ok_rows(s.probe_states(monitor_id(1)).await.unwrap()),
        vec![b]
    );
}

pub async fn withdraw_then_put_updates_in_place<S: crate::MonitoringState>(s: &S) {
    use crate::MonitoringWrite::{PutProbeState, WithdrawProbeState};
    use meshuptime_domain::monitor::ProbeVerdict::{Down, Up};
    let a = probe_state(1, 1, Up);
    let other = probe_state(1, 2, Up);
    s.apply_monitoring(&[PutProbeState(a.clone()), PutProbeState(other.clone())])
        .await
        .unwrap();
    s.apply_monitoring(&[WithdrawProbeState {
        monitor_id: monitor_id(1),
        node_id: a.node_id,
        at_ms: 1_800_000_001_000,
    }])
    .await
    .unwrap();
    assert_eq!(
        ok_rows(s.probe_states(monitor_id(1)).await.unwrap()),
        vec![other.clone()]
    );
    assert_eq!(
        ok_rows(s.all_probe_states().await.unwrap()),
        vec![other.clone()]
    );
    let mut again = a.clone();
    again.verdict = Down;
    again.observed_at_ms = 1_800_000_002_000;
    again.consecutive = 5;
    s.apply_monitoring(&[PutProbeState(again.clone())])
        .await
        .unwrap();
    assert_eq!(
        ok_rows(s.probe_states(monitor_id(1)).await.unwrap()),
        vec![again, other]
    );
}

pub async fn streak_columns_round_trip<S: crate::MonitoringState>(s: &S) {
    use crate::MonitoringWrite::PutProbeState;
    use meshuptime_domain::monitor::ProbeVerdict::{Down, ProbeError, Up};
    let mut a = probe_state(1, 1, ProbeError);
    a.window_start_ms = 1_800_000_060_000;
    a.failures = 3;
    a.successes = 1;
    a.errors = 2;
    a.target = Some(Down);
    let mut b = probe_state(1, 2, Up);
    b.target = Some(Up);
    s.apply_monitoring(&[PutProbeState(a.clone()), PutProbeState(b.clone())])
        .await
        .unwrap();
    assert_eq!(
        ok_rows(s.probe_states(monitor_id(1)).await.unwrap()),
        vec![a, b]
    );
}

/// A verdict put (multi-runner rows, readable on schema 5) writes neither the window nor the
/// streak, whatever it carries: a new row gets their defaults, and an existing row keeps them,
/// a withdrawn one included.
pub async fn verdict_puts_leave_the_streak_columns<S: crate::MonitoringState>(s: &S) {
    use crate::MonitoringWrite::{PutProbeState, PutProbeVerdict, WithdrawProbeState};
    use meshuptime_domain::monitor::ProbeVerdict::{Down, Up};
    let with_streak = |mut r: meshuptime_domain::monitor::ProbeState| {
        r.window_start_ms = 1_800_000_060_000;
        r.failures = 1;
        r.successes = 4;
        r.errors = 2;
        r.target = Some(Up);
        r
    };
    let without_streak = |mut r: meshuptime_domain::monitor::ProbeState| {
        r.window_start_ms = 0;
        r.failures = 0;
        r.successes = 0;
        r.errors = 0;
        r.target = None;
        r
    };
    // New: the streak columns take their defaults.
    let fresh = with_streak(probe_state(1, 2, Down));
    s.apply_monitoring(&[PutProbeVerdict(fresh.clone())])
        .await
        .unwrap();
    assert_eq!(
        ok_rows(s.probe_states(monitor_id(1)).await.unwrap()),
        vec![without_streak(fresh.clone())]
    );
    // Existing: every other column is replaced, the streak columns stay.
    let full = with_streak(probe_state(1, 1, Up));
    s.apply_monitoring(&[PutProbeState(full.clone())])
        .await
        .unwrap();
    let mut next = without_streak(probe_state(1, 1, Down));
    next.observed_at_ms = full.observed_at_ms + 60_000;
    next.consecutive = 3;
    next.latency_ms = None;
    next.message = "timeout".into();
    next.region = "us-east".into();
    s.apply_monitoring(&[PutProbeVerdict(next.clone())])
        .await
        .unwrap();
    let kept = meshuptime_domain::monitor::ProbeState {
        window_start_ms: full.window_start_ms,
        failures: full.failures,
        successes: full.successes,
        errors: full.errors,
        target: full.target,
        ..next.clone()
    };
    assert_eq!(
        ok_rows(s.probe_states(monitor_id(1)).await.unwrap()),
        vec![kept.clone(), without_streak(fresh.clone())]
    );
    // Withdrawn, then put again: revived, and the streak columns still stay.
    s.apply_monitoring(&[WithdrawProbeState {
        monitor_id: monitor_id(1),
        node_id: next.node_id,
        at_ms: next.observed_at_ms + 1_000,
    }])
    .await
    .unwrap();
    let mut again = next.clone();
    again.verdict = Up;
    again.observed_at_ms += 120_000;
    s.apply_monitoring(&[PutProbeVerdict(again.clone())])
        .await
        .unwrap();
    assert_eq!(
        ok_rows(s.probe_states(monitor_id(1)).await.unwrap()),
        vec![
            meshuptime_domain::monitor::ProbeState {
                verdict: Up,
                observed_at_ms: again.observed_at_ms,
                ..kept
            },
            without_streak(fresh)
        ]
    );
}

/// A row without streak data (window 0, zero counters, no target) keeps its verdict.
pub async fn pre_chain_row_loads<S: crate::MonitoringState>(s: &S) {
    use crate::MonitoringWrite::PutProbeState;
    use meshuptime_domain::monitor::ProbeVerdict::Up;
    let old = probe_state(1, 1, Up);
    assert_eq!(
        (old.window_start_ms, old.failures, old.target),
        (0, 0, None)
    );
    s.apply_monitoring(&[PutProbeState(old.clone())])
        .await
        .unwrap();
    let rows = ok_rows(s.probe_states(monitor_id(1)).await.unwrap());
    assert_eq!(rows, vec![old]);
    assert_eq!(rows[0].verdict, Up);
}

pub async fn monitoring_batches_are_validated_atomic_and_bounded<S: crate::MonitoringState>(s: &S) {
    use crate::MonitoringWrite::PutProbeState;
    use meshuptime_domain::monitor::ProbeVerdict::Up;
    let mut bad = probe_state(3, 1, Up);
    bad.message = "x".repeat(300);
    let result = s
        .apply_monitoring(&[PutProbeState(probe_state(3, 2, Up)), PutProbeState(bad)])
        .await;
    assert!(
        matches!(result, Err(crate::StorageError::Rejected(_))),
        "{result:?}"
    );
    assert!(
        s.probe_states(monitor_id(3)).await.unwrap().is_empty(),
        "a rejected batch wrote rows"
    );
    let too_many: Vec<_> = (0..17)
        .map(|n| PutProbeState(probe_state(4, n, Up)))
        .collect();
    assert!(matches!(
        s.apply_monitoring(&too_many).await,
        Err(crate::StorageError::Rejected(_))
    ));
}

pub async fn heartbeat_tokens_are_insert_only_and_pings_move_forward<S: crate::MonitoringState>(
    s: &S,
) {
    use crate::MonitoringWrite::{InsertHeartbeatToken, PutHeartbeatPing};
    let t1 = token(1, 1, 100);
    let t2 = token(1, 2, 200);
    s.apply_monitoring(&[
        InsertHeartbeatToken(t1.clone()),
        InsertHeartbeatToken(t2.clone()),
    ])
    .await
    .unwrap();
    // A retry of the same insert is harmless.
    s.apply_monitoring(&[InsertHeartbeatToken(t1.clone())])
        .await
        .unwrap();
    assert_eq!(
        s.heartbeat_token(&t1.token_hash)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        t1
    );
    assert!(s.heartbeat_token(&"f".repeat(64)).await.unwrap().is_none());
    let tokens = ok_rows(s.heartbeat_tokens(monitor_id(1)).await.unwrap());
    assert_eq!(
        meshuptime_domain::monitor::current_token(&tokens),
        Some(&t2)
    );

    s.apply_monitoring(&[PutHeartbeatPing(ping(1, 1, 1_000))])
        .await
        .unwrap();
    s.apply_monitoring(&[PutHeartbeatPing(ping(1, 1, 500))])
        .await
        .unwrap();
    s.apply_monitoring(&[
        PutHeartbeatPing(ping(1, 2, 800)),
        PutHeartbeatPing(ping(2, 1, 50)),
    ])
    .await
    .unwrap();
    assert_eq!(
        ok_rows(s.heartbeat_pings(monitor_id(1)).await.unwrap()),
        vec![ping(1, 1, 1_000), ping(1, 2, 800)]
    );
    assert_eq!(ok_rows(s.all_heartbeat_pings().await.unwrap()).len(), 3);
}

pub async fn run_monitoring_all<S, F, Fut>(make: F)
where
    S: crate::MonitoringState,
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
{
    probe_states_are_owned_rows(&make().await).await;
    withdraw_then_put_updates_in_place(&make().await).await;
    streak_columns_round_trip(&make().await).await;
    verdict_puts_leave_the_streak_columns(&make().await).await;
    pre_chain_row_loads(&make().await).await;
    monitoring_batches_are_validated_atomic_and_bounded(&make().await).await;
    heartbeat_tokens_are_insert_only_and_pings_move_forward(&make().await).await;
}

// ---------------------------------------------------------------------------------------
// Incidents, config documents, notifications (schema 5)

pub fn incident_id(n: u128) -> IncidentId {
    IncidentId::from_uuid(Uuid::from_u128(n))
}

pub fn incident_identity(n: u128, monitor: Option<u128>) -> IncidentIdentity {
    IncidentIdentity {
        incident_id: incident_id(n),
        kind: if monitor.is_some() {
            IncidentKind::Auto
        } else {
            IncidentKind::Manual
        },
        monitor_id: monitor.map(monitor_id),
        opened_at: TimestampMs(1_000 + i64::try_from(n).unwrap()),
        created_by_node: node_id(900),
        created_by: PrincipalId::new("bootstrap-admin").unwrap(),
        created_op: None,
    }
}

pub fn opened_change(title: &str) -> IncidentChange {
    IncidentChange::Opened(Opened {
        title: title.to_string(),
        impact: Impact::Major,
        monitors: vec![monitor_id(1), monitor_id(2)],
        message: Some("Looking into it.\nSecond line".to_string()),
    })
}

pub fn incident_event(
    n: u128,
    incident: u128,
    clock: i64,
    change: IncidentChange,
) -> IncidentEvent {
    IncidentEvent {
        event_id: IncidentEventId::from_uuid(Uuid::from_u128(n)),
        incident_id: incident_id(incident),
        clock: RevisionClock(clock),
        change,
        author: Author {
            node_id: node_id(900),
            principal: PrincipalId::new("bootstrap-admin").unwrap(),
        },
        created_at: TimestampMs(clock),
    }
}

pub fn doc_id(n: u128) -> ConfigDocId {
    ConfigDocId::from_uuid(Uuid::from_u128(n))
}

pub fn doc_identity(n: u128, doc_type: DocType) -> ConfigDocIdentity {
    ConfigDocIdentity {
        doc_id: doc_id(n),
        doc_type,
        created_at: TimestampMs(2_000 + i64::try_from(n).unwrap()),
        created_by_node: node_id(900),
        created_by: PrincipalId::new("bootstrap-admin").unwrap(),
        created_op: Some(op('d')),
    }
}

pub fn doc_event(n: u128, doc: u128, clock: i64, change: DocChange) -> ConfigDocEvent {
    ConfigDocEvent {
        event_id: ConfigDocEventId::from_uuid(Uuid::from_u128(n)),
        doc_id: doc_id(doc),
        clock: RevisionClock(clock),
        change,
        author: Author {
            node_id: node_id(900),
            principal: PrincipalId::new("bootstrap-admin").unwrap(),
        },
        created_at: TimestampMs(clock),
    }
}

/// An outbox row for incident event `event` (of incident 1) and channel `channel`, created
/// at `at`.
pub fn notification(event: u128, channel: u128, at: i64) -> Notification {
    let identity = incident_identity(1, Some(1));
    let ev = incident_event(event, 1, at, IncidentChange::Confirmed);
    Notification::for_incident(
        doc_id(channel),
        &identity,
        &ev,
        NotifyOn::Opened,
        vec![monitor_id(1)],
        Payload {
            title: "Checkout is down".to_string(),
            text: "Checkout failed from 3 regions.".to_string(),
            status: NotifyOn::Opened,
            incident_id: Some(identity.incident_id),
            occurred_at: TimestampMs(at),
        },
    )
}

/// An outbox row for the publication of announcement `doc` (its `set` event `event`, clock
/// `at`) to channel `channel`.
pub fn announcement_notification(event: u128, doc: u128, channel: u128, at: i64) -> Notification {
    let spec = meshuptime_domain::status::AnnouncementSpec {
        title: "Planned database upgrade".to_string(),
        body: "Expect brief errors.\nWe post updates here.".to_string(),
        severity: meshuptime_domain::status::Severity::Warning,
        pages: meshuptime_domain::status::PageSelector::All,
        published: true,
        starts_at_ms: Some(at + 60_000),
        ends_at_ms: Some(at + 3_600_000),
        notify: true,
    };
    let identity = doc_identity(doc, DocType::Announcement);
    let ev = doc_event(
        event,
        doc,
        at,
        DocChange::Set(spec.canonical_json().unwrap()),
    );
    Notification::for_announcement(
        doc_id(channel),
        &identity,
        &ev,
        meshuptime_domain::notify::render_announcement(&spec, TimestampMs(at)),
    )
}

pub fn attempt(n: u128, notification: &NotificationId, at: i64, outcome: Outcome) -> Attempt {
    Attempt {
        attempt_id: AttemptId::from_uuid(Uuid::from_u128(n)),
        notification_id: notification.clone(),
        node_id: node_id(1),
        at: TimestampMs(at),
        outcome,
        detail: "status 503".to_string(),
        retry_after_ms: (outcome == Outcome::Retry).then_some(30_000),
    }
}

pub fn node_notifiers(n: u128, refs: &[&str], email: bool, at: i64) -> NodeNotifiers {
    NodeNotifiers {
        node_id: node_id(n),
        refs: refs.iter().map(ToString::to_string).collect(),
        email,
        updated_at: TimestampMs(at),
    }
}

fn applied(r: Result<crate::WriteReceipt, crate::StorageError>) -> bool {
    r.unwrap().applied
}

/// A cursor that admits every event created at or after `at_ms` (no id sorts below it).
pub fn event_cursor(at_ms: i64) -> Option<(i64, IncidentEventId)> {
    Some((at_ms, IncidentEventId::from_uuid(Uuid::nil())))
}

/// A cursor that admits every notification created at or after `at_ms`.
pub fn notification_cursor(at_ms: i64) -> Option<(i64, NotificationId)> {
    Some((at_ms, NotificationId::parse(&"0".repeat(32)).unwrap()))
}

pub async fn incident_rows_are_insert_only_and_ordered<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::{InsertIncident, InsertIncidentEvent};
    let a = incident_identity(1, Some(1));
    let b = incident_identity(2, None);
    let c = incident_identity(3, Some(1));
    let e1 = incident_event(
        11,
        1,
        5_000,
        IncidentChange::Detected(Detected {
            state: "down".into(),
            reason: "rule_met".into(),
        }),
    );
    let e2 = incident_event(12, 1, 6_000, IncidentChange::Confirmed);
    let e3 = incident_event(13, 2, 5_500, opened_change("Planned work"));
    let batch = [
        InsertIncident(b.clone()),
        InsertIncident(a.clone()),
        InsertIncidentEvent(e2.clone()),
        InsertIncidentEvent(e1.clone()),
        InsertIncident(c.clone()),
        InsertIncidentEvent(e3.clone()),
    ];
    assert!(applied(s.apply_alerting(&batch).await));
    // The same rows again are the same rows.
    assert!(!applied(s.apply_alerting(&batch).await));
    assert_eq!(
        s.incident(incident_id(1)).await.unwrap().unwrap().unwrap(),
        a
    );
    assert!(s.incident(incident_id(99)).await.unwrap().is_none());
    // Identity rows are never replaced: a second writer's differing row loses.
    let mut other = a.clone();
    other.opened_at = TimestampMs(9);
    assert!(!applied(s.apply_alerting(&[InsertIncident(other)]).await));
    assert_eq!(
        s.incident(incident_id(1)).await.unwrap().unwrap().unwrap(),
        a
    );
    // Keyset pages by id.
    let page = s.incidents(None, 2).await.unwrap();
    assert_eq!(ok_rows(page.rows), vec![a.clone(), b.clone()]);
    let last = page.last_key.unwrap();
    assert_eq!(last, incident_id(2).to_string());
    let rest = s.incidents(Some(last), 2).await.unwrap();
    assert_eq!(ok_rows(rest.rows), vec![c.clone()]);
    // Events per incident by (incident, clock, id); unknown and repeated ids are fine.
    assert_eq!(
        ok_rows(
            s.incident_events(&[
                incident_id(2),
                incident_id(1),
                incident_id(1),
                incident_id(77)
            ])
            .await
            .unwrap()
        ),
        vec![e1.clone(), e2.clone(), e3.clone()]
    );
    assert!(s.incident_events(&[]).await.unwrap().is_empty());
    // The tail read: created_at >= the argument, oldest first, limited.
    assert_eq!(
        ok_rows(
            s.incident_events_since(event_cursor(5_500), 10)
                .await
                .unwrap()
        ),
        vec![e3.clone(), e2.clone()]
    );
    assert_eq!(
        ok_rows(s.incident_events_since(None, 2).await.unwrap()),
        vec![e1, e3]
    );
    assert!(
        s.incident_events_since(event_cursor(6_001), 10)
            .await
            .unwrap()
            .is_empty()
    );
}

pub async fn config_docs_are_typed_insert_only_rows<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::{InsertDoc, InsertDocEvent};
    let ch1 = doc_identity(1, DocType::Channel);
    let sp = doc_identity(2, DocType::StatusPage);
    let ch2 = doc_identity(3, DocType::Channel);
    let set1 = doc_event(11, 1, 100, DocChange::Set("{\"name\":\"ops\"}".into()));
    let set2 = doc_event(12, 1, 200, DocChange::Set("{\"name\":\"ops2\"}".into()));
    let del = doc_event(13, 3, 300, DocChange::Deleted);
    let batch = [
        InsertDoc(ch2.clone()),
        InsertDoc(sp.clone()),
        InsertDoc(ch1.clone()),
        InsertDocEvent(set2.clone()),
        InsertDocEvent(set1.clone()),
        InsertDocEvent(del.clone()),
    ];
    assert!(applied(s.apply_alerting(&batch).await));
    assert!(!applied(s.apply_alerting(&batch).await));
    assert_eq!(
        ok_rows(s.config_docs(DocType::Channel).await.unwrap()),
        vec![ch1, ch2]
    );
    assert_eq!(
        ok_rows(s.config_docs(DocType::StatusPage).await.unwrap()),
        vec![sp]
    );
    assert_eq!(
        ok_rows(
            s.config_doc_events(&[doc_id(3), doc_id(1), doc_id(1)])
                .await
                .unwrap()
        ),
        vec![set1, set2, del]
    );
    assert!(s.config_doc_events(&[doc_id(9)]).await.unwrap().is_empty());
}

pub async fn notifications_and_attempts_are_insert_only_rows<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::{InsertAttempt, InsertNotification};
    let n1 = notification(21, 5, 1_000);
    let n2 = notification(22, 5, 2_000);
    let n3 = notification(23, 6, 3_000);
    let test = Notification::for_test(
        doc_id(5),
        Uuid::from_u128(77),
        node_id(1),
        TimestampMs(2_500),
        render_test(TimestampMs(2_500)),
    );
    let a1 = attempt(31, &n1.notification_id, 1_100, Outcome::Retry);
    let a2 = attempt(32, &n1.notification_id, 1_900, Outcome::Delivered);
    let a3 = attempt(33, &n2.notification_id, 2_100, Outcome::Failed);
    let batch = [
        InsertNotification(n3.clone()),
        InsertNotification(n1.clone()),
        InsertNotification(test.clone()),
        InsertNotification(n2.clone()),
        InsertAttempt(a2.clone()),
        InsertAttempt(a1.clone()),
        InsertAttempt(a3.clone()),
    ];
    assert!(applied(s.apply_alerting(&batch).await));
    assert!(!applied(s.apply_alerting(&batch).await));
    assert_eq!(
        s.notification(&n1.notification_id)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        n1
    );
    assert_eq!(
        s.notification(&test.notification_id)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        test
    );
    let unknown = NotificationId::parse(&"0".repeat(32)).unwrap();
    assert!(s.notification(&unknown).await.unwrap().is_none());
    assert_eq!(
        ok_rows(
            s.notifications_since(notification_cursor(2_000), 10)
                .await
                .unwrap()
        ),
        vec![n2.clone(), test.clone(), n3.clone()]
    );
    assert_eq!(
        ok_rows(s.notifications_since(None, 2).await.unwrap()),
        vec![n1.clone(), n2.clone()]
    );
    let mut ids = vec![n2.notification_id.clone(), n1.notification_id.clone()];
    ids.push(n1.notification_id.clone());
    ids.push(unknown);
    let got = ok_rows(s.attempts(&ids).await.unwrap());
    let mut expect = vec![a1, a2, a3];
    expect.sort_by_key(|a| (a.notification_id.clone(), a.at, a.attempt_id));
    assert_eq!(got, expect);
    assert!(s.attempts(&[]).await.unwrap().is_empty());
}

pub async fn announcement_notifications_round_trip<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::InsertNotification;
    use meshuptime_domain::notify::NotificationSource;
    let a1 = announcement_notification(41, 3, 5, 1_000);
    let a2 = announcement_notification(41, 3, 6, 1_000);
    let incident = notification(21, 5, 2_000);
    let test = Notification::for_test(
        doc_id(5),
        Uuid::from_u128(77),
        node_id(1),
        TimestampMs(3_000),
        render_test(TimestampMs(3_000)),
    );
    let batch = [
        InsertNotification(test.clone()),
        InsertNotification(a2.clone()),
        InsertNotification(incident.clone()),
        InsertNotification(a1.clone()),
    ];
    assert!(applied(s.apply_alerting(&batch).await));
    assert!(!applied(s.apply_alerting(&batch).await), "insert-only");
    let read = s.notification(&a1.notification_id).await.unwrap().unwrap();
    assert_eq!(read.unwrap(), a1);
    assert_eq!(
        a1.source,
        NotificationSource::Announcement {
            announcement_id: doc_id(3),
            event_id: ConfigDocEventId::from_uuid(Uuid::from_u128(41)),
        }
    );
    let mut first = [a1.clone(), a2.clone()];
    first.sort_by_key(|n| n.notification_id.clone());
    let since = ok_rows(s.notifications_since(None, 10).await.unwrap());
    assert_eq!(since[..2], first[..]);
    assert_eq!(since[2..], [incident.clone(), test.clone()]);
    let before = ok_rows(s.notifications_before(None, 10).await.unwrap());
    let mut newest_first = since.clone();
    newest_first.reverse();
    assert_eq!(before, newest_first);
    // Every row is told apart by its source: the incident and test rows are unchanged.
    assert_eq!(
        s.notification(&incident.notification_id)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        incident
    );
    assert_eq!(
        s.notification(&test.notification_id)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        test
    );
}

pub async fn an_announcement_row_without_its_ids_is_invalid<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::InsertNotification;
    use meshuptime_domain::notify::{NotificationSource, notification_id};
    let good = announcement_notification(41, 3, 5, 1_000);
    let rejected = |n: Notification| async move {
        let result = s.apply_alerting(&[InsertNotification(n)]).await;
        assert!(
            matches!(result, Err(crate::StorageError::Rejected(_))),
            "{result:?}"
        );
    };
    // An announcement carrying an incident's ids instead of its own.
    let mut as_incident = good.clone();
    as_incident.source = NotificationSource::Incident {
        incident_id: incident_id(3),
        event_id: IncidentEventId::from_uuid(Uuid::from_u128(41)),
    };
    as_incident.notification_id = notification_id(&as_incident.source, as_incident.channel_id);
    rejected(as_incident).await;
    // Or a test request's.
    let mut as_test = good.clone();
    as_test.source = NotificationSource::Test {
        request_id: Uuid::from_u128(41),
    };
    as_test.notification_id = notification_id(&as_test.source, as_test.channel_id);
    rejected(as_test).await;
    // An announcement's ids with another event, monitors, or an incident in its payload.
    let mut opened = good.clone();
    opened.on = NotifyOn::Opened;
    rejected(opened).await;
    let mut monitors = good.clone();
    monitors.monitor_ids = vec![monitor_id(1)];
    rejected(monitors).await;
    let mut linked = good.clone();
    linked.payload.incident_id = Some(incident_id(1));
    rejected(linked).await;
    let mut status = good.clone();
    status.payload.status = NotifyOn::Opened;
    rejected(status).await;
    assert!(s.notifications_since(None, 10).await.unwrap().is_empty());
    // The row itself is accepted.
    assert!(applied(s.apply_alerting(&[InsertNotification(good)]).await));
}

pub async fn node_notifiers_are_replaced_by_their_node<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::PutNodeNotifiers;
    assert!(s.node_notifiers().await.unwrap().is_empty());
    let a = node_notifiers(1, &["slack-ops", "pager"], true, 100);
    let b = node_notifiers(2, &[], false, 150);
    s.apply_alerting(&[PutNodeNotifiers(b.clone()), PutNodeNotifiers(a.clone())])
        .await
        .unwrap();
    assert_eq!(
        ok_rows(s.node_notifiers().await.unwrap()),
        vec![a.clone(), b.clone()]
    );
    let a2 = node_notifiers(1, &["pager"], false, 200);
    assert!(applied(
        s.apply_alerting(&[PutNodeNotifiers(a2.clone())]).await
    ));
    assert_eq!(ok_rows(s.node_notifiers().await.unwrap()), vec![a2, b]);
}

pub async fn alerting_batches_are_validated_atomic_and_bounded<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::{InsertAttempt, InsertDocEvent, InsertIncident, InsertNotification};
    let n = notification(21, 5, 1_000);
    // An invalid row rejects the whole batch.
    let mut long = attempt(31, &n.notification_id, 1, Outcome::Retry);
    long.detail = "x".repeat(300);
    let result = s
        .apply_alerting(&[
            InsertIncident(incident_identity(1, None)),
            InsertAttempt(long),
        ])
        .await;
    assert!(
        matches!(result, Err(crate::StorageError::Rejected(_))),
        "{result:?}"
    );
    assert!(s.incident(incident_id(1)).await.unwrap().is_none());
    // So does a notification whose id is not the one its source and channel derive.
    let mut forged = n.clone();
    forged.notification_id = NotificationId::parse(&"a".repeat(32)).unwrap();
    assert!(matches!(
        s.apply_alerting(&[InsertNotification(forged)]).await,
        Err(crate::StorageError::Rejected(_))
    ));
    // More than 16 writes.
    let too_many: Vec<_> = (0..17)
        .map(|i| InsertIncident(incident_identity(i, None)))
        .collect();
    assert!(matches!(
        s.apply_alerting(&too_many).await,
        Err(crate::StorageError::Rejected(_))
    ));
    // Few writes, but more bytes than one broadcast chunk allows.
    let big = "x".repeat(meshuptime_domain::config_doc::MAX_DOC_BYTES);
    let heavy: Vec<_> = (0..4)
        .map(|i| InsertDocEvent(doc_event(40 + i, 1, 100, DocChange::Set(big.clone()))))
        .collect();
    assert!(heavy.len() <= crate::MAX_ALERTING_BATCH);
    assert!(matches!(
        s.apply_alerting(&heavy).await,
        Err(crate::StorageError::Rejected(_))
    ));
    assert!(s.config_doc_events(&[doc_id(1)]).await.unwrap().is_empty());
    // Packing splits the same writes into batches the store accepts.
    let batches = crate::pack_alerting(heavy).unwrap();
    assert!(batches.len() > 1);
    for b in &batches {
        s.apply_alerting(b).await.unwrap();
    }
    assert_eq!(s.config_doc_events(&[doc_id(1)]).await.unwrap().len(), 4);
}

pub async fn since_reads_page_through_rows_sharing_a_timestamp<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::{InsertIncidentEvent, InsertNotification};
    // Five events and four notifications created in the same millisecond, one earlier and
    // one later, written in scrambled order.
    let at = 7_000;
    let mut events: Vec<IncidentEvent> = [55, 51, 54, 52, 53]
        .iter()
        .map(|n| incident_event(*n, 1, at, IncidentChange::Confirmed))
        .collect();
    events.push(incident_event(50, 1, at - 1, IncidentChange::Acknowledged));
    events.push(incident_event(60, 1, at + 1, IncidentChange::Acknowledged));
    let writes: Vec<_> = events.iter().cloned().map(InsertIncidentEvent).collect();
    s.apply_alerting(&writes).await.unwrap();
    let mut expect = events.clone();
    expect.sort_by_key(|e| (e.created_at, e.event_id));
    let mut cursor = None;
    let mut seen = Vec::new();
    loop {
        let page = ok_rows(s.incident_events_since(cursor, 2).await.unwrap());
        let Some(last) = page.last() else { break };
        cursor = Some((last.created_at.0, last.event_id));
        seen.extend(page);
    }
    assert_eq!(seen, expect);
    // The cursor is exclusive: resuming from the last row returns nothing more.
    assert!(s.incident_events_since(cursor, 2).await.unwrap().is_empty());

    let mut notes: Vec<Notification> = [81, 82, 83, 84]
        .iter()
        .map(|n| notification(*n, 5, at))
        .collect();
    notes.push(notification(80, 5, at - 1));
    notes.push(notification(90, 5, at + 1));
    let writes: Vec<_> = notes.iter().cloned().map(InsertNotification).collect();
    for batch in crate::pack_alerting(writes).unwrap() {
        s.apply_alerting(&batch).await.unwrap();
    }
    let mut expect = notes.clone();
    expect.sort_by_key(|n| (n.created_at, n.notification_id.clone()));
    let mut cursor = None;
    let mut seen = Vec::new();
    loop {
        let page = ok_rows(s.notifications_since(cursor.clone(), 2).await.unwrap());
        let Some(last) = page.last() else { break };
        cursor = Some((last.created_at.0, last.notification_id.clone()));
        seen.extend(page);
    }
    assert_eq!(seen, expect);
    assert!(
        s.notifications_since(cursor.clone(), 2)
            .await
            .unwrap()
            .is_empty()
    );
}

/// Newest first: notifications strictly before a `(created_at_ms, notification_id)` position,
/// both descending, from the newest when there is none; paging goes on through rows sharing a
/// timestamp, and reads nothing it read before.
pub async fn before_reads_page_newest_first_through_rows_sharing_a_timestamp<
    S: crate::AlertingState,
>(
    s: &S,
) {
    use crate::AlertingWrite::InsertNotification;
    let at = 7_000;
    let mut notes: Vec<Notification> = [83, 81, 84, 82]
        .iter()
        .map(|n| notification(*n, 5, at))
        .collect();
    notes.push(notification(80, 5, at - 1));
    notes.push(notification(90, 5, at + 1));
    let writes: Vec<_> = notes.iter().cloned().map(InsertNotification).collect();
    for batch in crate::pack_alerting(writes).unwrap() {
        s.apply_alerting(&batch).await.unwrap();
    }
    let mut expect = notes.clone();
    expect.sort_by_key(|n| (n.created_at, n.notification_id.clone()));
    expect.reverse();
    assert_eq!(
        ok_rows(s.notifications_before(None, 2).await.unwrap()),
        expect[..2].to_vec()
    );
    let mut cursor = None;
    let mut seen = Vec::new();
    loop {
        let page = ok_rows(s.notifications_before(cursor.clone(), 2).await.unwrap());
        let Some(last) = page.last() else { break };
        cursor = Some((last.created_at.0, last.notification_id.clone()));
        seen.extend(page);
    }
    assert_eq!(seen, expect);
    assert!(s.notifications_before(cursor, 2).await.unwrap().is_empty());
    // Strictly before the position: the rows of an earlier millisecond, newest first.
    assert_eq!(
        ok_rows(
            s.notifications_before(notification_cursor(at), 10)
                .await
                .unwrap()
        ),
        vec![expect[5].clone()]
    );
}

/// Writes `writes` in as many batches as packing makes.
async fn put_alerting<S: crate::AlertingState>(s: &S, writes: Vec<crate::AlertingWrite>) {
    for batch in crate::pack_alerting(writes).unwrap() {
        s.apply_alerting(&batch).await.unwrap();
    }
}

/// What `reduce_doc` makes of a document's events, as a head.
fn reduced_head(identity: &ConfigDocIdentity, events: &[ConfigDocEvent]) -> crate::DocHead {
    use meshuptime_domain::config_doc::{DocState, reduce_doc};
    let state = reduce_doc(events);
    crate::DocHead {
        identity: identity.clone(),
        head: match state {
            DocState::Live { event_id, .. } => {
                events.iter().find(|e| e.event_id == event_id).cloned()
            }
            DocState::Missing | DocState::Deleted => None,
        },
        deleted: state == DocState::Deleted,
    }
}

/// Heads agree with the domain's reduction over random event sets: many `set`s share a clock
/// (the event id decides), some documents are deleted (before or after their sets), some
/// have no event at all. Every row is valid (the SQL head is the only reader of pages, so
/// a row the domain would refuse makes the document unreadable on every node alike).
pub async fn doc_heads_match_reduce_doc<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::{InsertDoc, InsertDocEvent};
    // A small xorshift: the same "random" sets on every store and every run.
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = |below: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % below
    };
    let mut writes = Vec::new();
    let mut expected = Vec::new();
    let mut event = 1_000u128;
    for doc in 1..=14u128 {
        let identity = doc_identity(doc, DocType::StatusPage);
        writes.push(InsertDoc(identity.clone()));
        let mut events = Vec::new();
        for _ in 0..next(6) {
            // Ids are not in clock order: a later id may carry an earlier clock.
            event += 1 + u128::from(next(50));
            let clock = 100 * i64::try_from(1 + next(3)).unwrap();
            let change = if next(9) == 0 {
                DocChange::Deleted
            } else {
                DocChange::Set(format!("{{\"doc\":{doc},\"event\":{event}}}"))
            };
            events.push(doc_event(event, doc, clock, change));
        }
        writes.extend(events.iter().cloned().map(InsertDocEvent));
        expected.push(reduced_head(&identity, &events));
    }
    // A channel among them is never a page's head.
    writes.push(InsertDoc(doc_identity(99, DocType::Channel)));
    writes.push(InsertDocEvent(doc_event(
        9_901,
        99,
        100,
        DocChange::Set("{\"channel\":true}".into()),
    )));
    put_alerting(s, writes).await;
    assert!(
        expected.iter().any(|h| h.deleted)
            && expected.iter().any(|h| h.head.is_none() && !h.deleted),
        "the random sets cover deleted and empty documents"
    );
    let heads = ok_rows(s.config_doc_heads(DocType::StatusPage).await.unwrap());
    assert_eq!(heads, expected, "doc_heads_match_reduce_doc");
    for want in &expected {
        let got = s
            .config_doc_head(DocType::StatusPage, want.identity.doc_id)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(&got, want, "doc_heads_match_reduce_doc: one head");
    }
    // Ties on the clock: the greatest event id wins, whatever order the rows arrived in.
    let tie = doc_identity(50, DocType::StatusPage);
    let low = doc_event(5_002, 50, 700, DocChange::Set("{\"v\":\"low\"}".into()));
    let high = doc_event(5_003, 50, 700, DocChange::Set("{\"v\":\"high\"}".into()));
    let older = doc_event(5_009, 50, 600, DocChange::Set("{\"v\":\"older\"}".into()));
    put_alerting(
        s,
        vec![
            InsertDoc(tie.clone()),
            InsertDocEvent(high.clone()),
            InsertDocEvent(older),
            InsertDocEvent(low),
        ],
    )
    .await;
    let got = s
        .config_doc_head(DocType::StatusPage, tie.doc_id)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(got.head, Some(high), "doc_heads_match_reduce_doc: tie");
}

pub async fn deleted_docs_have_no_head<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::{InsertDoc, InsertDocEvent};
    let a = doc_identity(1, DocType::StatusPage);
    let b = doc_identity(2, DocType::StatusPage);
    let c = doc_identity(3, DocType::StatusPage);
    put_alerting(
        s,
        vec![
            // Deleted by an event with an earlier clock than its sets: deletion still wins.
            InsertDoc(a.clone()),
            InsertDocEvent(doc_event(11, 1, 500, DocChange::Set("{\"a\":1}".into()))),
            InsertDocEvent(doc_event(12, 1, 100, DocChange::Deleted)),
            // Only a deletion.
            InsertDoc(b.clone()),
            InsertDocEvent(doc_event(21, 2, 100, DocChange::Deleted)),
            // No event yet: not deleted, no head.
            InsertDoc(c.clone()),
        ],
    )
    .await;
    let heads = ok_rows(s.config_doc_heads(DocType::StatusPage).await.unwrap());
    assert_eq!(
        heads,
        vec![
            crate::DocHead {
                identity: a,
                head: None,
                deleted: true,
            },
            crate::DocHead {
                identity: b,
                head: None,
                deleted: true,
            },
            crate::DocHead {
                identity: c,
                head: None,
                deleted: false,
            },
        ],
        "deleted_docs_have_no_head"
    );
}

pub async fn heads_are_filtered_by_type<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::{InsertDoc, InsertDocEvent};
    let channel = doc_identity(1, DocType::Channel);
    let page = doc_identity(2, DocType::StatusPage);
    let channel_set = doc_event(11, 1, 100, DocChange::Set("{\"c\":1}".into()));
    let page_set = doc_event(21, 2, 100, DocChange::Set("{\"p\":1}".into()));
    put_alerting(
        s,
        vec![
            InsertDoc(channel.clone()),
            InsertDocEvent(channel_set.clone()),
            InsertDoc(page.clone()),
            InsertDocEvent(page_set.clone()),
        ],
    )
    .await;
    assert_eq!(
        ok_rows(s.config_doc_heads(DocType::StatusPage).await.unwrap()),
        vec![crate::DocHead {
            identity: page.clone(),
            head: Some(page_set),
            deleted: false,
        }],
        "heads_are_filtered_by_type"
    );
    assert_eq!(
        ok_rows(s.config_doc_heads(DocType::Channel).await.unwrap()),
        vec![crate::DocHead {
            identity: channel.clone(),
            head: Some(channel_set),
            deleted: false,
        }],
        "heads_are_filtered_by_type"
    );
    // One document is read through its type only: a channel is not a page.
    assert!(
        s.config_doc_head(DocType::StatusPage, channel.doc_id)
            .await
            .unwrap()
            .is_none(),
        "heads_are_filtered_by_type: another type's id"
    );
    assert!(
        s.config_doc_head(DocType::Channel, page.doc_id)
            .await
            .unwrap()
            .is_none(),
        "heads_are_filtered_by_type: another type's id"
    );
}

pub async fn head_of_one_doc<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::{InsertDoc, InsertDocEvent};
    let page = doc_identity(7, DocType::StatusPage);
    let first = doc_event(71, 7, 100, DocChange::Set("{\"v\":1}".into()));
    let second = doc_event(72, 7, 200, DocChange::Set("{\"v\":2}".into()));
    put_alerting(
        s,
        vec![
            InsertDoc(page.clone()),
            InsertDocEvent(first),
            InsertDoc(doc_identity(8, DocType::StatusPage)),
        ],
    )
    .await;
    put_alerting(s, vec![InsertDocEvent(second.clone())]).await;
    assert_eq!(
        s.config_doc_head(DocType::StatusPage, page.doc_id)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        crate::DocHead {
            identity: page,
            head: Some(second),
            deleted: false,
        },
        "head_of_one_doc"
    );
    assert!(
        s.config_doc_head(DocType::StatusPage, doc_id(77))
            .await
            .unwrap()
            .is_none(),
        "head_of_one_doc: unknown"
    );
}

/// The cheap probe a reloader polls: any new row of the type changes a count.
pub async fn doc_counts_count_documents_and_events_by_type<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::{InsertDoc, InsertDocEvent};
    let none = s.config_doc_counts(DocType::StatusPage).await.unwrap();
    assert_eq!(none, crate::DocCounts { docs: 0, events: 0 });
    put_alerting(
        s,
        vec![
            InsertDoc(doc_identity(1, DocType::StatusPage)),
            InsertDocEvent(doc_event(11, 1, 100, DocChange::Set("{\"v\":1}".into()))),
            InsertDocEvent(doc_event(12, 1, 200, DocChange::Set("{\"v\":2}".into()))),
            InsertDoc(doc_identity(2, DocType::StatusPage)),
            InsertDocEvent(doc_event(21, 2, 100, DocChange::Deleted)),
            InsertDoc(doc_identity(3, DocType::Channel)),
            InsertDocEvent(doc_event(31, 3, 100, DocChange::Set("{\"c\":1}".into()))),
        ],
    )
    .await;
    assert_eq!(
        s.config_doc_counts(DocType::StatusPage).await.unwrap(),
        crate::DocCounts { docs: 2, events: 3 },
        "doc_counts_count_documents_and_events_by_type"
    );
    assert_eq!(
        s.config_doc_counts(DocType::Channel).await.unwrap(),
        crate::DocCounts { docs: 1, events: 1 },
        "doc_counts_count_documents_and_events_by_type"
    );
}

/// The probe a reloader polls moves with every row of the type it inserts, in either table,
/// and with nothing else: a replayed row, or a row of another type, leaves it as it was. An
/// event whose identity has not arrived yet is counted once the identity is there.
pub async fn doc_counts_change_with_every_insert<S: crate::AlertingState>(s: &S) {
    use crate::AlertingWrite::{InsertDoc, InsertDocEvent};
    let counts = || async { s.config_doc_counts(DocType::Announcement).await.unwrap() };
    let at = |docs, events| crate::DocCounts { docs, events };
    let mut seen = vec![counts().await];
    let steps: Vec<(Vec<crate::AlertingWrite>, crate::DocCounts, &str)> = vec![
        (
            vec![InsertDoc(doc_identity(1, DocType::Announcement))],
            at(1, 0),
            "an identity",
        ),
        (
            vec![InsertDocEvent(doc_event(
                11,
                1,
                100,
                DocChange::Set("{\"v\":1}".into()),
            ))],
            at(1, 1),
            "a set",
        ),
        (
            vec![InsertDocEvent(doc_event(
                12,
                1,
                200,
                DocChange::Set("{\"v\":2}".into()),
            ))],
            at(1, 2),
            "a second set",
        ),
        (
            vec![InsertDocEvent(doc_event(
                12,
                1,
                200,
                DocChange::Set("{\"v\":2}".into()),
            ))],
            at(1, 2),
            "the same event again",
        ),
        (
            vec![
                InsertDoc(doc_identity(2, DocType::StatusPage)),
                InsertDocEvent(doc_event(21, 2, 100, DocChange::Set("{\"p\":1}".into()))),
            ],
            at(1, 2),
            "another type's document",
        ),
        (
            vec![InsertDocEvent(doc_event(
                31,
                3,
                100,
                DocChange::Set("{\"v\":3}".into()),
            ))],
            at(1, 2),
            "an event before its identity",
        ),
        (
            vec![InsertDoc(doc_identity(3, DocType::Announcement))],
            at(2, 3),
            "the identity arrives",
        ),
        (
            vec![InsertDocEvent(doc_event(13, 1, 300, DocChange::Deleted))],
            at(2, 4),
            "a deletion",
        ),
    ];
    for (writes, expected, what) in steps {
        put_alerting(s, writes).await;
        let now = counts().await;
        assert_eq!(now, expected, "doc_counts_change_with_every_insert: {what}");
        seen.push(now);
    }
    assert_eq!(seen[0], at(0, 0));
}

pub async fn run_alerting_all<S, F, Fut>(make: F)
where
    S: crate::AlertingState,
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
{
    incident_rows_are_insert_only_and_ordered(&make().await).await;
    config_docs_are_typed_insert_only_rows(&make().await).await;
    notifications_and_attempts_are_insert_only_rows(&make().await).await;
    announcement_notifications_round_trip(&make().await).await;
    an_announcement_row_without_its_ids_is_invalid(&make().await).await;
    node_notifiers_are_replaced_by_their_node(&make().await).await;
    alerting_batches_are_validated_atomic_and_bounded(&make().await).await;
    since_reads_page_through_rows_sharing_a_timestamp(&make().await).await;
    before_reads_page_newest_first_through_rows_sharing_a_timestamp(&make().await).await;
    doc_heads_match_reduce_doc(&make().await).await;
    deleted_docs_have_no_head(&make().await).await;
    heads_are_filtered_by_type(&make().await).await;
    head_of_one_doc(&make().await).await;
    doc_counts_count_documents_and_events_by_type(&make().await).await;
    doc_counts_change_with_every_insert(&make().await).await;
}
