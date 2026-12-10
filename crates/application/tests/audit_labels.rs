#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Audit target labels: resolved when the log is read, from current state, never stored.

use async_trait::async_trait;
use meshuptime_application::{
    AuditLabels, AuthCore, AuthDeps, AuthService, AuthSettings, AuthVia, Clock, Principal,
    UserPrincipal, UserService,
};
use meshuptime_auth::token;
use meshuptime_domain::auth::{
    AuditAction, AuditEvent, AuditTargetKind, CredentialKind, CredentialRecord, PasskeyRecord,
    PermissionSet, Role, Scope, UserEvent, UserIdentity, Username,
};
use meshuptime_domain::ids::{AuditEventId, CredentialId, NodeId, PasskeyId, PrincipalId, UserId};
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{
    AuditRepository, AuthWrite, KeysetPage, Loaded, StorageError, UserRepository, WriteReceipt,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use uuid::Uuid;

struct FixedClock;

impl Clock for FixedClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(1_800_000_000_000)
    }
}

/// Counts the batched label reads and every other read, delegating to the memory store.
struct Counting {
    inner: Arc<MemoryStore>,
    users: AtomicUsize,
    credentials: AtomicUsize,
    passkeys: AtomicUsize,
    other: AtomicUsize,
    /// Makes the batched label reads fail.
    failing: AtomicBool,
}

impl Counting {
    fn label_read(&self, counter: &AtomicUsize) -> Result<(), StorageError> {
        counter.fetch_add(1, Ordering::SeqCst);
        if self.failing.load(Ordering::SeqCst) {
            return Err(StorageError::Unavailable("injected".into()));
        }
        Ok(())
    }

    fn other(&self) {
        self.other.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait]
impl UserRepository for Counting {
    async fn apply(&self, w: &[AuthWrite]) -> Result<WriteReceipt, StorageError> {
        self.inner.apply(w).await
    }
    async fn get_user(&self, id: UserId) -> Result<Option<Loaded<UserIdentity>>, StorageError> {
        self.other();
        self.inner.get_user(id).await
    }
    async fn users_by_username(
        &self,
        u: &Username,
    ) -> Result<Vec<Loaded<UserIdentity>>, StorageError> {
        self.other();
        self.inner.users_by_username(u).await
    }
    async fn users_by_ids(
        &self,
        ids: &[UserId],
    ) -> Result<Vec<Loaded<UserIdentity>>, StorageError> {
        self.label_read(&self.users)?;
        self.inner.users_by_ids(ids).await
    }
    async fn list_users(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<UserIdentity, String>, StorageError> {
        self.other();
        self.inner.list_users(after, limit).await
    }
    async fn count_users(&self) -> Result<u64, StorageError> {
        self.other();
        self.inner.count_users().await
    }
    async fn user_events(&self, u: &[UserId]) -> Result<Vec<Loaded<UserEvent>>, StorageError> {
        self.other();
        self.inner.user_events(u).await
    }
    async fn get_credential(
        &self,
        id: CredentialId,
    ) -> Result<Option<Loaded<CredentialRecord>>, StorageError> {
        self.other();
        self.inner.get_credential(id).await
    }
    async fn credentials_by_ids(
        &self,
        ids: &[CredentialId],
    ) -> Result<Vec<Loaded<CredentialRecord>>, StorageError> {
        self.label_read(&self.credentials)?;
        self.inner.credentials_by_ids(ids).await
    }
    async fn credentials_for_user(
        &self,
        u: UserId,
        k: CredentialKind,
    ) -> Result<Vec<Loaded<CredentialRecord>>, StorageError> {
        self.other();
        self.inner.credentials_for_user(u, k).await
    }
    async fn list_credentials(
        &self,
        k: CredentialKind,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<CredentialRecord, String>, StorageError> {
        self.other();
        self.inner.list_credentials(k, after, limit).await
    }
    async fn expired_credentials(
        &self,
        before: TimestampMs,
        limit: u32,
    ) -> Result<Vec<CredentialId>, StorageError> {
        self.other();
        self.inner.expired_credentials(before, limit).await
    }
    async fn get_passkey(
        &self,
        id: PasskeyId,
    ) -> Result<Option<Loaded<PasskeyRecord>>, StorageError> {
        self.other();
        self.inner.get_passkey(id).await
    }
    async fn passkeys_by_ids(
        &self,
        ids: &[PasskeyId],
    ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError> {
        self.label_read(&self.passkeys)?;
        self.inner.passkeys_by_ids(ids).await
    }
    async fn passkeys_for_user(
        &self,
        u: UserId,
    ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError> {
        self.other();
        self.inner.passkeys_for_user(u).await
    }
    async fn passkeys_by_credential(
        &self,
        c: &str,
    ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError> {
        self.other();
        self.inner.passkeys_by_credential(c).await
    }
    async fn any_passkey(&self) -> Result<bool, StorageError> {
        self.other();
        self.inner.any_passkey().await
    }
}

struct Fixture {
    store: Arc<MemoryStore>,
    counting: Arc<Counting>,
    users: UserService,
}

fn fixture() -> Fixture {
    let store = Arc::new(MemoryStore::new());
    let counting = Arc::new(Counting {
        inner: store.clone(),
        users: AtomicUsize::new(0),
        credentials: AtomicUsize::new(0),
        passkeys: AtomicUsize::new(0),
        other: AtomicUsize::new(0),
        failing: AtomicBool::new(false),
    });
    let core = Arc::new(AuthCore::new(AuthDeps {
        users: counting.clone(),
        audit: store.clone(),
        clock: Arc::new(FixedClock),
        node_id: node(),
        settings: AuthSettings::default(),
        passkeys: None,
    }));
    let _ = AuthService::new(core.clone());
    Fixture {
        store,
        counting,
        users: UserService::new(core),
    }
}

fn node() -> NodeId {
    NodeId::from_uuid(Uuid::from_u128(0xA))
}

fn uid(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(n))
}

fn cid(n: u128) -> CredentialId {
    CredentialId::from_uuid(Uuid::from_u128(n))
}

fn pid(n: u128) -> PasskeyId {
    PasskeyId::from_uuid(Uuid::from_u128(n))
}

fn identity(n: u128, name: &str) -> UserIdentity {
    UserIdentity {
        user_id: uid(n),
        username: Some(Username::parse(name).unwrap()),
        created_at: TimestampMs(1_000),
        created_by_node: node(),
        created_by: PrincipalId::bootstrap(),
        created_op: None,
    }
}

fn credential(n: u128, user: u128, kind: CredentialKind, name: &str) -> CredentialRecord {
    let api = kind == CredentialKind::ApiToken;
    CredentialRecord {
        credential_id: cid(n),
        user_id: Some(uid(user)),
        kind,
        name: name.to_string(),
        secret_hash: token::hash(&format!("secret-{n}")),
        scopes: if api {
            vec![Scope::MonitorsRead]
        } else {
            vec![]
        },
        created_at: TimestampMs(1_000),
        expires_at: if api {
            None
        } else {
            Some(TimestampMs(i64::MAX / 2))
        },
        revoked_at: None,
        retires: None,
        created_by_node: node(),
        created_by: PrincipalId::bootstrap(),
    }
}

fn passkey(n: u128, user: u128, name: &str) -> PasskeyRecord {
    PasskeyRecord {
        passkey_id: pid(n),
        user_id: uid(user),
        credential_id: format!("cred-{n}"),
        name: name.to_string(),
        passkey_json: r#"{"cred":{"counter":0}}"#.to_string(),
        created_at: TimestampMs(1_000),
        created_by_node: node(),
    }
}

fn event(n: u128, action: AuditAction, target: (AuditTargetKind, String)) -> AuditEvent {
    event_by(n, PrincipalId::bootstrap(), action, target)
}

fn event_by(
    n: u128,
    actor: PrincipalId,
    action: AuditAction,
    target: (AuditTargetKind, String),
) -> AuditEvent {
    AuditEvent::new(
        AuditEventId::from_uuid(Uuid::from_u128(n)),
        TimestampMs(10_000 + n as i64),
        node(),
        actor,
        action,
        target,
    )
}

fn caller(scopes: &[Scope]) -> Principal {
    Principal::User(UserPrincipal {
        user_id: uid(900),
        username: None,
        role: Role::Admin,
        via: AuthVia::ApiToken {
            credential_id: cid(900),
            scopes: scopes.to_vec(),
        },
        permissions: PermissionSet::of(scopes),
    })
}

/// Users ada (1) and bob (2); a token, a session of ada's and a passkey; events for each.
async fn seed(f: &Fixture) -> Vec<AuditEvent> {
    let events = vec![
        event(
            1,
            AuditAction::UserCreated,
            (AuditTargetKind::User, uid(1).to_string()),
        ),
        event(
            2,
            AuditAction::TokenCreated,
            (AuditTargetKind::Credential, cid(10).to_string()),
        ),
        event(
            3,
            AuditAction::SessionCreated,
            (AuditTargetKind::Credential, cid(11).to_string()),
        ),
        event(
            4,
            AuditAction::PasskeyRegistered,
            (AuditTargetKind::Passkey, pid(20).to_string()),
        ),
        event(
            5,
            AuditAction::UserUpdated,
            (AuditTargetKind::User, uid(2).to_string()),
        ),
        event(
            6,
            AuditAction::UserUpdated,
            (AuditTargetKind::User, uid(1).to_string()),
        ),
        event(
            7,
            AuditAction::TokenRevoked,
            (AuditTargetKind::Credential, cid(10).to_string()),
        ),
    ];
    let mut writes = vec![
        AuthWrite::InsertUser(identity(1, "ada")),
        AuthWrite::InsertUser(identity(2, "bob")),
        AuthWrite::InsertCredential(credential(10, 1, CredentialKind::ApiToken, "ci")),
        AuthWrite::InsertCredential(credential(11, 1, CredentialKind::Session, "")),
        AuthWrite::InsertPasskey(passkey(20, 1, "laptop")),
    ];
    writes.extend(events.iter().cloned().map(AuthWrite::InsertAudit));
    f.store.apply(&writes).await.unwrap();
    events
}

fn label(l: &AuditLabels, kind: AuditTargetKind, id: String) -> Option<&str> {
    l.get(kind.as_str(), &id)
}

#[tokio::test]
async fn every_target_kind_gets_its_current_label() {
    let f = fixture();
    let events = seed(&f).await;
    let reader = caller(&[Scope::AuditRead, Scope::UsersRead, Scope::TokensRead]);
    let l = f.users.audit_labels(&reader, &events).await.unwrap();
    assert_eq!(
        label(&l, AuditTargetKind::User, uid(1).to_string()),
        Some("ada")
    );
    assert_eq!(
        label(&l, AuditTargetKind::User, uid(2).to_string()),
        Some("bob")
    );
    assert_eq!(
        label(&l, AuditTargetKind::Credential, cid(10).to_string()),
        Some("ci"),
        "a token is labelled with its name"
    );
    assert_eq!(
        label(&l, AuditTargetKind::Credential, cid(11).to_string()),
        Some("ada"),
        "a session has no name: its user's"
    );
    assert_eq!(
        label(&l, AuditTargetKind::Passkey, pid(20).to_string()),
        Some("laptop")
    );
}

#[tokio::test]
async fn a_page_costs_one_lookup_per_kind() {
    let f = fixture();
    let events = seed(&f).await;
    let reader = caller(&[Scope::AuditRead, Scope::UsersRead, Scope::TokensRead]);
    f.users.audit_labels(&reader, &events).await.unwrap();
    let c = &f.counting;
    assert_eq!(c.users.load(Ordering::SeqCst), 1, "users");
    assert_eq!(c.credentials.load(Ordering::SeqCst), 1, "credentials");
    assert_eq!(c.passkeys.load(Ordering::SeqCst), 1, "passkeys");
    assert_eq!(c.other.load(Ordering::SeqCst), 0, "no per-row reads");
}

#[tokio::test]
async fn a_renamed_token_shows_its_current_name() {
    let f = fixture();
    let events = seed(&f).await;
    f.store
        .apply(&[
            AuthWrite::DeleteCredential(cid(10)),
            AuthWrite::InsertCredential(credential(10, 1, CredentialKind::ApiToken, "deploy")),
        ])
        .await
        .unwrap();
    let reader = caller(&[Scope::AuditRead, Scope::UsersRead, Scope::TokensRead]);
    let l = f.users.audit_labels(&reader, &events).await.unwrap();
    assert_eq!(
        label(&l, AuditTargetKind::Credential, cid(10).to_string()),
        Some("deploy")
    );
}

#[tokio::test]
async fn a_deleted_or_erased_target_has_no_label_and_nothing_is_written() {
    let f = fixture();
    let events = seed(&f).await;
    // Deleting a user scrubs the username; their token and session go with them.
    f.store
        .apply(&[
            AuthWrite::ScrubUser(uid(1)),
            AuthWrite::DeleteCredential(cid(10)),
            AuthWrite::DeleteCredential(cid(11)),
            AuthWrite::DeletePasskey(pid(20)),
        ])
        .await
        .unwrap();
    let before = f.store.list_audit(None, 50).await.unwrap().rows;
    let reader = caller(&[Scope::AuditRead, Scope::UsersRead, Scope::TokensRead]);
    let l = f.users.audit_labels(&reader, &events).await.unwrap();
    assert_eq!(label(&l, AuditTargetKind::User, uid(1).to_string()), None);
    assert_eq!(
        label(&l, AuditTargetKind::Credential, cid(10).to_string()),
        None
    );
    assert_eq!(
        label(&l, AuditTargetKind::Credential, cid(11).to_string()),
        None
    );
    assert_eq!(
        label(&l, AuditTargetKind::Passkey, pid(20).to_string()),
        None
    );
    assert_eq!(
        label(&l, AuditTargetKind::User, uid(2).to_string()),
        Some("bob"),
        "other users keep theirs"
    );
    let after = f.store.list_audit(None, 50).await.unwrap().rows;
    let all =
        |rows: Vec<Result<AuditEvent, _>>| rows.into_iter().map(Result::unwrap).collect::<Vec<_>>();
    assert_eq!(all(before), all(after), "reading labels writes nothing");
}

#[tokio::test]
async fn audit_read_alone_resolves_nothing() {
    let f = fixture();
    let events = seed(&f).await;
    let reader = caller(&[Scope::AuditRead]);
    let l = f.users.audit_labels(&reader, &events).await.unwrap();
    for e in &events {
        assert_eq!(l.get(&e.target_kind, &e.target_id), None, "{e:?}");
    }
    let c = &f.counting;
    assert_eq!(c.users.load(Ordering::SeqCst), 0, "users are not read");
    assert_eq!(
        c.credentials.load(Ordering::SeqCst),
        0,
        "credentials are not read"
    );
    assert_eq!(
        c.passkeys.load(Ordering::SeqCst),
        0,
        "passkeys are not read"
    );
}

#[tokio::test]
async fn token_names_need_tokens_read() {
    let f = fixture();
    let events = seed(&f).await;
    let reader = caller(&[Scope::AuditRead, Scope::TokensRead]);
    let l = f.users.audit_labels(&reader, &events).await.unwrap();
    assert_eq!(
        label(&l, AuditTargetKind::Credential, cid(10).to_string()),
        Some("ci")
    );
    assert_eq!(
        label(&l, AuditTargetKind::Credential, cid(11).to_string()),
        None
    );
    assert_eq!(
        label(&l, AuditTargetKind::Passkey, pid(20).to_string()),
        None
    );
    assert_eq!(label(&l, AuditTargetKind::User, uid(1).to_string()), None);
}

#[tokio::test]
async fn passkey_and_user_names_need_users_read_but_token_names_do_not_follow() {
    let f = fixture();
    let events = seed(&f).await;
    let reader = caller(&[Scope::AuditRead, Scope::UsersRead]);
    let l = f.users.audit_labels(&reader, &events).await.unwrap();
    assert_eq!(
        label(&l, AuditTargetKind::Passkey, pid(20).to_string()),
        Some("laptop")
    );
    assert_eq!(
        label(&l, AuditTargetKind::User, uid(1).to_string()),
        Some("ada")
    );
    assert_eq!(
        label(&l, AuditTargetKind::Credential, cid(11).to_string()),
        Some("ada")
    );
    assert_eq!(
        label(&l, AuditTargetKind::Credential, cid(10).to_string()),
        None,
        "token names need tokens:read"
    );
}

fn actor_events() -> Vec<AuditEvent> {
    let target = || (AuditTargetKind::User, uid(2).to_string());
    vec![
        event_by(
            20,
            PrincipalId::for_user(uid(1)),
            AuditAction::UserUpdated,
            target(),
        ),
        event_by(
            21,
            PrincipalId::bootstrap(),
            AuditAction::UserUpdated,
            target(),
        ),
        event_by(22, PrincipalId::cli(), AuditAction::UserUpdated, target()),
        event_by(
            23,
            PrincipalId::for_user(uid(3)),
            AuditAction::UserUpdated,
            target(),
        ),
    ]
}

#[tokio::test]
async fn actors_get_their_current_username_with_users_read() {
    let f = fixture();
    let mut events = seed(&f).await;
    f.store
        .apply(&[
            AuthWrite::InsertUser(identity(3, "cyd")),
            AuthWrite::ScrubUser(uid(3)),
        ])
        .await
        .unwrap();
    events.extend(actor_events());
    let reader = caller(&[Scope::AuditRead, Scope::UsersRead, Scope::TokensRead]);
    let l = f.users.audit_labels(&reader, &events).await.unwrap();
    assert_eq!(
        l.actor(&PrincipalId::for_user(uid(1)).to_string()),
        Some("ada")
    );
    assert_eq!(l.actor("bootstrap"), None);
    assert_eq!(l.actor("cli"), None);
    assert_eq!(
        l.actor(&PrincipalId::for_user(uid(3)).to_string()),
        None,
        "an erased user has no label"
    );
    assert_eq!(
        f.counting.users.load(Ordering::SeqCst),
        1,
        "targets, session owners and actors share one users read"
    );
}

#[tokio::test]
async fn actor_names_need_users_read() {
    let f = fixture();
    let mut events = seed(&f).await;
    events.extend(actor_events());
    let reader = caller(&[Scope::AuditRead, Scope::TokensRead]);
    let l = f.users.audit_labels(&reader, &events).await.unwrap();
    assert_eq!(l.actor(&PrincipalId::for_user(uid(1)).to_string()), None);
    assert_eq!(f.counting.users.load(Ordering::SeqCst), 0);
}

/// A cluster token (no owner) named `edge-sync`, and an event it performed.
async fn seed_cluster_actor(f: &Fixture) -> (AuditEvent, String) {
    let record = CredentialRecord {
        user_id: None,
        scopes: vec![Scope::MonitorsRead],
        expires_at: None,
        ..credential(40, 0, CredentialKind::ClusterToken, "edge-sync")
    };
    f.store
        .apply(&[AuthWrite::InsertCredential(record)])
        .await
        .unwrap();
    let actor = PrincipalId::token(cid(40));
    let e = event_by(
        30,
        actor.clone(),
        AuditAction::UserUpdated,
        (AuditTargetKind::User, uid(2).to_string()),
    );
    (e, actor.to_string())
}

#[tokio::test]
async fn a_cluster_token_actor_gets_its_name_with_tokens_read() {
    let f = fixture();
    let mut events = seed(&f).await;
    let (e, actor) = seed_cluster_actor(&f).await;
    events.push(e);
    let reader = caller(&[Scope::AuditRead, Scope::TokensRead]);
    let l = f.users.audit_labels(&reader, &events).await.unwrap();
    assert_eq!(l.actor(&actor), Some("edge-sync"));
    assert_eq!(
        f.counting.credentials.load(Ordering::SeqCst),
        1,
        "target and actor tokens share one credentials read"
    );

    let without = caller(&[Scope::AuditRead, Scope::UsersRead]);
    let l = f.users.audit_labels(&without, &events).await.unwrap();
    assert_eq!(l.actor(&actor), None, "token names need tokens:read");
}

#[tokio::test]
async fn a_revoked_cluster_token_keeps_the_name_its_rows_recorded() {
    let f = fixture();
    let details = |kind: &str, name: &str| {
        serde_json::json!({"kind": kind, "name": name})
            .as_object()
            .unwrap()
            .clone()
    };
    let target = |n: u128| (AuditTargetKind::Credential, cid(n).to_string());
    // Neither token has a row any more: revoking deleted them.
    let events = vec![
        event(40, AuditAction::TokenRevoked, target(41)).with_details(details("cluster", "old-ci")),
        // Written before personal-token names left audit details: never shown from there.
        event(41, AuditAction::TokenRevoked, target(42))
            .with_details(details("personal", "laptop")),
    ];
    let reader = caller(&[Scope::AuditRead, Scope::TokensRead]);
    let l = f.users.audit_labels(&reader, &events).await.unwrap();
    assert_eq!(
        label(&l, AuditTargetKind::Credential, cid(41).to_string()),
        Some("old-ci")
    );
    assert_eq!(
        label(&l, AuditTargetKind::Credential, cid(42).to_string()),
        None
    );

    let without = caller(&[Scope::AuditRead, Scope::UsersRead]);
    let l = f.users.audit_labels(&without, &events).await.unwrap();
    assert_eq!(
        label(&l, AuditTargetKind::Credential, cid(41).to_string()),
        None,
        "token names need tokens:read"
    );
}

#[tokio::test]
async fn a_failed_lookup_degrades_to_no_labels() {
    let f = fixture();
    let events = seed(&f).await;
    f.counting.failing.store(true, Ordering::SeqCst);
    let reader = caller(&[Scope::AuditRead, Scope::UsersRead, Scope::TokensRead]);
    let l = f.users.audit_labels(&reader, &events).await.unwrap();
    for e in &events {
        assert_eq!(l.get(&e.target_kind, &e.target_id), None);
    }
    assert_eq!(l.actor(&PrincipalId::bootstrap().to_string()), None);
}

#[tokio::test]
async fn labels_need_audit_read() {
    let f = fixture();
    let events = seed(&f).await;
    let nobody = caller(&[Scope::UsersRead]);
    assert!(f.users.audit_labels(&nobody, &events).await.is_err());
}

// ---- Owner labels on the admin token list ----

/// Ada (1) owns tokens 30..=34, bob (2) owns 35, 36 is a session that must not be listed.
async fn seed_tokens(f: &Fixture) {
    let mut writes = vec![
        AuthWrite::InsertUser(identity(1, "ada")),
        AuthWrite::InsertUser(identity(2, "bob")),
    ];
    for n in 30..=34 {
        writes.push(AuthWrite::InsertCredential(credential(
            n,
            1,
            CredentialKind::ApiToken,
            "t",
        )));
    }
    writes.push(AuthWrite::InsertCredential(credential(
        35,
        2,
        CredentialKind::ApiToken,
        "t",
    )));
    f.store.apply(&writes).await.unwrap();
}

async fn token_page(f: &Fixture, reader: &Principal) -> Vec<meshuptime_application::TokenView> {
    let (tokens, _) = f
        .users
        .admin_list_tokens(reader, None, None, 50)
        .await
        .unwrap();
    assert_eq!(tokens.len(), 6);
    f.counting.users.store(0, Ordering::SeqCst);
    f.counting.other.store(0, Ordering::SeqCst);
    tokens
}

#[tokio::test]
async fn token_owners_are_labelled_with_users_read() {
    let f = fixture();
    seed_tokens(&f).await;
    let reader = caller(&[Scope::TokensRead, Scope::UsersRead]);
    let tokens = token_page(&f, &reader).await;
    let labels = f.users.token_owner_labels(&reader, &tokens).await.unwrap();
    assert_eq!(labels.get(&uid(1)).map(String::as_str), Some("ada"));
    assert_eq!(labels.get(&uid(2)).map(String::as_str), Some("bob"));
}

#[tokio::test]
async fn token_owners_cost_one_users_read_per_page() {
    let f = fixture();
    seed_tokens(&f).await;
    let reader = caller(&[Scope::TokensRead, Scope::UsersRead]);
    let tokens = token_page(&f, &reader).await;
    f.users.token_owner_labels(&reader, &tokens).await.unwrap();
    assert_eq!(f.counting.users.load(Ordering::SeqCst), 1, "users");
    assert_eq!(
        f.counting.other.load(Ordering::SeqCst),
        0,
        "no per-row reads"
    );
}

#[tokio::test]
async fn token_owners_need_users_read_and_nothing_is_read_without_it() {
    let f = fixture();
    seed_tokens(&f).await;
    let reader = caller(&[Scope::TokensRead]);
    let tokens = token_page(&f, &reader).await;
    let labels = f.users.token_owner_labels(&reader, &tokens).await.unwrap();
    assert!(labels.is_empty());
    assert_eq!(f.counting.users.load(Ordering::SeqCst), 0);
    assert_eq!(f.counting.other.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_erased_owner_has_no_token_label() {
    let f = fixture();
    seed_tokens(&f).await;
    let reader = caller(&[Scope::TokensRead, Scope::UsersRead]);
    let tokens = token_page(&f, &reader).await;
    f.store
        .apply(&[AuthWrite::ScrubUser(uid(1))])
        .await
        .unwrap();
    let labels = f.users.token_owner_labels(&reader, &tokens).await.unwrap();
    assert_eq!(labels.get(&uid(1)), None, "never an empty string");
    assert_eq!(labels.get(&uid(2)).map(String::as_str), Some("bob"));
}

#[tokio::test]
async fn a_failed_token_owner_lookup_degrades_to_no_labels() {
    let f = fixture();
    seed_tokens(&f).await;
    let reader = caller(&[Scope::TokensRead, Scope::UsersRead]);
    let tokens = token_page(&f, &reader).await;
    f.counting.failing.store(true, Ordering::SeqCst);
    let labels = f.users.token_owner_labels(&reader, &tokens).await.unwrap();
    assert!(labels.is_empty());
}
