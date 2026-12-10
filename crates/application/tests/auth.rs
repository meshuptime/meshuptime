#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Authentication of bearer tokens and sessions, API tokens and session revocation, over the
//! in-memory store. Users and credentials are set up by applying rows directly.

use meshuptime_application::{
    AppError, AuditContext, AuthCore, AuthDeps, AuthService, AuthSettings, AuthVia, Clock,
    NewToken, Principal, UserService,
};
use meshuptime_auth::token;
use meshuptime_domain::auth::{
    CredentialKind, CredentialRecord, Role, Scope, UserChange, UserEvent, UserIdentity, UserStatus,
    Username,
};
use meshuptime_domain::ids::{CredentialId, NodeId, PrincipalId, UserEventId, UserId};
use meshuptime_domain::monitor::Author;
use meshuptime_domain::time::{RevisionClock, TimestampMs};
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{AuditRepository, AuthWrite, StorageError, UserRepository};
use secrecy::ExposeSecret;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;
use uuid::Uuid;

const T0: i64 = 1_800_000_000_000;
/// A user-defined bootstrap secret, as `openssl rand -hex 32` writes it.
const FILE_SECRET: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

struct TestClock(AtomicI64);

impl TestClock {
    fn advance(&self, d: Duration) {
        self.0
            .fetch_add(i64::try_from(d.as_millis()).unwrap(), Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.0.load(Ordering::SeqCst))
    }
}

struct Fixture {
    store: Arc<MemoryStore>,
    clock: Arc<TestClock>,
    auth: AuthService,
    users: UserService,
}

fn node() -> NodeId {
    NodeId::from_uuid(Uuid::from_u128(0xA))
}

fn fixture() -> Fixture {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(TestClock(AtomicI64::new(T0)));
    let core = Arc::new(AuthCore::new(AuthDeps {
        users: store.clone(),
        audit: store.clone(),
        clock: clock.clone(),
        node_id: node(),
        settings: AuthSettings::default(),
        passkeys: None,
    }));
    Fixture {
        store,
        clock,
        auth: AuthService::new(core.clone()),
        users: UserService::new(core),
    }
}

/// The principal of some stored bootstrap credential.
fn bootstrap() -> Principal {
    Principal::Bootstrap {
        credential_id: CredentialId::from_uuid(Uuid::from_u128(0xB0)),
    }
}

fn author() -> Author {
    Author {
        node_id: node(),
        principal: PrincipalId::new("bootstrap-admin").unwrap(),
    }
}

fn event(user: UserId, clock: i64, change: UserChange) -> UserEvent {
    UserEvent {
        event_id: UserEventId::from_uuid(Uuid::now_v7()),
        user_id: user,
        clock: RevisionClock(clock),
        change,
        author: author(),
        created_at: TimestampMs(clock),
    }
}

impl Fixture {
    fn now(&self) -> i64 {
        self.clock.now().0
    }

    async fn user(&self, name: &str, role: Role) -> UserId {
        let id = UserId::from_uuid(Uuid::now_v7());
        let t = self.now();
        self.store
            .apply(&[
                AuthWrite::InsertUser(UserIdentity {
                    user_id: id,
                    username: Some(Username::parse(name).unwrap()),
                    created_at: TimestampMs(t),
                    created_by_node: node(),
                    created_by: PrincipalId::new("bootstrap-admin").unwrap(),
                    created_op: None,
                }),
                AuthWrite::InsertUserEvent(event(id, t, UserChange::Role(role))),
                AuthWrite::InsertUserEvent(event(id, t, UserChange::Status(UserStatus::Active))),
            ])
            .await
            .unwrap();
        id
    }

    async fn change(&self, user: UserId, change: UserChange) {
        // A clock above every earlier event of the fixture.
        let clock = self.now() + 1_000_000;
        self.store
            .apply(&[AuthWrite::InsertUserEvent(event(user, clock, change))])
            .await
            .unwrap();
    }

    /// A session row as sign-in would write it, created now.
    async fn session(&self, user: UserId) -> String {
        let id = CredentialId::from_uuid(Uuid::now_v7());
        let issued = token::issue(CredentialKind::Session, id);
        let t = self.now();
        self.store
            .apply(&[AuthWrite::InsertCredential(CredentialRecord {
                credential_id: id,
                user_id: Some(user),
                kind: CredentialKind::Session,
                name: String::new(),
                secret_hash: issued.hash.clone(),
                scopes: vec![],
                created_at: TimestampMs(t),
                expires_at: Some(TimestampMs(t + 7 * 24 * 3_600_000)),
                revoked_at: None,
                retires: None,
                created_by_node: node(),
                created_by: PrincipalId::new(&format!("user:{user}")).unwrap(),
            })])
            .await
            .unwrap();
        issued.plaintext.expose_secret().to_string()
    }

    /// A cluster-token row as `tokens create` would write it; returns the bearer secret.
    async fn cluster_token_row(
        &self,
        kind: CredentialKind,
        owner: Option<UserId>,
        scopes: &[Scope],
        expires_at: Option<i64>,
        created_by: &str,
    ) -> (CredentialId, String) {
        let id = CredentialId::from_uuid(Uuid::now_v7());
        let issued = token::issue(CredentialKind::ClusterToken, id);
        self.store
            .apply(&[AuthWrite::InsertCredential(CredentialRecord {
                credential_id: id,
                user_id: owner,
                kind,
                name: "ci".into(),
                secret_hash: issued.hash.clone(),
                scopes: scopes.to_vec(),
                created_at: TimestampMs(self.now()),
                expires_at: expires_at.map(TimestampMs),
                revoked_at: None,
                retires: None,
                created_by_node: node(),
                created_by: PrincipalId::new(created_by).unwrap(),
            })])
            .await
            .unwrap();
        (id, issued.plaintext.expose_secret().to_string())
    }

    /// A bootstrap row `id` holding the hash of `secret`, with the fixed values every node
    /// writes for a file token.
    async fn bootstrap_row(&self, id: CredentialId, secret: &str) {
        self.store
            .apply(&[AuthWrite::InsertCredential(CredentialRecord {
                credential_id: id,
                user_id: None,
                kind: CredentialKind::Bootstrap,
                name: "bootstrap".into(),
                secret_hash: token::hash(secret),
                scopes: vec![],
                created_at: TimestampMs(0),
                expires_at: None,
                revoked_at: None,
                retires: None,
                created_by_node: NodeId::from_uuid(Uuid::nil()),
                created_by: PrincipalId::bootstrap(),
            })])
            .await
            .unwrap();
    }

    /// A generated bootstrap token (`mub_…`), stored; returns its id and plaintext.
    async fn generated_bootstrap(&self) -> (CredentialId, String) {
        let id = CredentialId::from_uuid(Uuid::now_v7());
        let issued = token::issue(CredentialKind::Bootstrap, id);
        let secret = issued.plaintext.expose_secret().to_string();
        self.bootstrap_row(id, &secret).await;
        (id, secret)
    }

    /// The operator's file secret, stored under the id derived from it.
    async fn file_bootstrap(&self, secret: &str) -> CredentialId {
        let id = token::bootstrap_credential_id(secret);
        self.bootstrap_row(id, secret).await;
        id
    }

    async fn revoke(&self, id: CredentialId) {
        self.store
            .apply(&[AuthWrite::RevokeCredential {
                id,
                at: TimestampMs(self.now()),
            }])
            .await
            .unwrap();
    }

    /// A row of `kind` under `id` that holds the hash of `secret`.
    async fn row_of_kind(&self, kind: CredentialKind, id: CredentialId, secret: &str) {
        self.store
            .apply(&[AuthWrite::InsertCredential(CredentialRecord {
                credential_id: id,
                user_id: None,
                kind,
                name: "ci".into(),
                secret_hash: token::hash(secret),
                scopes: vec![Scope::UsersWrite],
                created_at: TimestampMs(self.now()),
                expires_at: None,
                revoked_at: None,
                retires: None,
                created_by_node: node(),
                created_by: PrincipalId::bootstrap(),
            })])
            .await
            .unwrap();
    }

    async fn cluster_token(
        &self,
        scopes: &[Scope],
        expires_at: Option<i64>,
    ) -> (CredentialId, String) {
        self.cluster_token_row(
            CredentialKind::ClusterToken,
            None,
            scopes,
            expires_at,
            "bootstrap-admin",
        )
        .await
    }

    async fn session_principal(&self, user: UserId) -> (Principal, String) {
        let s = self.session(user).await;
        (self.auth.authenticate_session(&s).await.unwrap(), s)
    }

    async fn token(&self, user: UserId, scopes: &[Scope], days: Option<u32>) -> String {
        let (p, _) = self.session_principal(user).await;
        let Principal::User(up) = p else {
            panic!("user principal")
        };
        let (_, secret) = self
            .auth
            .create_token(
                &up,
                NewToken {
                    name: "ci".into(),
                    scopes: scopes.to_vec(),
                    expires_in_days: days,
                },
                &ctx(),
            )
            .await
            .unwrap();
        secret.expose_secret().to_string()
    }
}

fn ctx() -> AuditContext {
    AuditContext {
        request_id: Some("req-1".into()),
    }
}

fn perms(p: &Principal) -> Vec<Scope> {
    p.permissions().scopes()
}

#[tokio::test]
async fn api_token_authenticates_with_scopes_capped_by_role() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let token = f.token(ada, &[Scope::MonitorsWrite], None).await;
    let p = f.auth.authenticate_bearer(&token).await.unwrap();
    assert_eq!(perms(&p), vec![Scope::MonitorsRead, Scope::MonitorsWrite]);
    assert!(matches!(&p, Principal::User(u) if matches!(u.via, AuthVia::ApiToken { .. })));
    assert_eq!(p.principal_id().unwrap().as_str(), format!("user:{ada}"));

    f.change(ada, UserChange::Role(Role::Viewer)).await;
    let p = f.auth.authenticate_bearer(&token).await.unwrap();
    assert_eq!(
        perms(&p),
        vec![Scope::MonitorsRead],
        "the token follows its owner's demotion"
    );
    assert!(matches!(
        p.require(Scope::MonitorsWrite),
        Err(AppError::Forbidden {
            scope: Scope::MonitorsWrite
        })
    ));
}

#[tokio::test]
async fn token_scopes_beyond_role_are_refused() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let (p, _) = f.session_principal(ada).await;
    let Principal::User(up) = p else { panic!() };
    let err = f
        .auth
        .create_token(
            &up,
            NewToken {
                name: "x".into(),
                scopes: vec![Scope::MonitorsRead, Scope::UsersRead],
                expires_in_days: None,
            },
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            AppError::Forbidden {
                scope: Scope::UsersRead
            }
        ),
        "{err:?}"
    );
}

#[tokio::test]
async fn token_input_is_validated() {
    let f = fixture();
    let ada = f.user("ada", Role::Admin).await;
    let (p, _) = f.session_principal(ada).await;
    let Principal::User(up) = p else { panic!() };
    for (name, scopes, days, field) in [
        ("", vec![Scope::MonitorsRead], None, "name"),
        ("ok", vec![], None, "scopes"),
        (
            "ok",
            vec![Scope::MonitorsRead, Scope::MonitorsRead],
            None,
            "scopes",
        ),
        ("ok", vec![Scope::MonitorsRead], Some(0), "expires_in_days"),
        (
            "ok",
            vec![Scope::MonitorsRead],
            Some(3651),
            "expires_in_days",
        ),
    ] {
        let err = f
            .auth
            .create_token(
                &up,
                NewToken {
                    name: name.into(),
                    scopes,
                    expires_in_days: days,
                },
                &ctx(),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&err, AppError::InvalidInput { field: f, .. } if *f == field),
            "{field}: {err:?}"
        );
    }
}

#[tokio::test]
async fn expired_or_revoked_token_is_rejected() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let token = f.token(ada, &[Scope::MonitorsRead], Some(1)).await;
    assert!(f.auth.authenticate_bearer(&token).await.is_ok());
    f.clock.advance(Duration::from_secs(24 * 3600));
    assert!(matches!(
        f.auth.authenticate_bearer(&token).await,
        Err(AppError::Unauthenticated)
    ));

    let token = f.token(ada, &[Scope::MonitorsRead], None).await;
    let id = token::parse(&token).unwrap().credential_id;
    let tokens = f.auth.list_tokens(ada).await.unwrap();
    assert!(tokens.iter().any(|t| t.id == id && !t.expired));
    assert!(
        tokens.iter().any(|t| t.expired),
        "the expired one is listed as expired"
    );
    let (owner, _) = f.session_principal(ada).await;
    f.auth
        .revoke_token(&owner, Some(ada), id, &ctx())
        .await
        .unwrap();
    assert!(matches!(
        f.auth.authenticate_bearer(&token).await,
        Err(AppError::Unauthenticated)
    ));
    assert!(matches!(
        f.auth.revoke_token(&owner, Some(ada), id, &ctx()).await,
        Err(AppError::NotFound)
    ));
}

#[tokio::test]
async fn a_user_cannot_revoke_someone_elses_token() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let bob = f.user("bob", Role::Editor).await;
    let token = f.token(ada, &[Scope::MonitorsRead], None).await;
    let id = token::parse(&token).unwrap().credential_id;
    let (bob_p, _) = f.session_principal(bob).await;
    assert!(matches!(
        f.auth.revoke_token(&bob_p, Some(bob), id, &ctx()).await,
        Err(AppError::NotFound)
    ));
    assert!(f.auth.authenticate_bearer(&token).await.is_ok());
}

#[tokio::test]
async fn disabled_or_deleted_owner_rejects_credentials() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let token = f.token(ada, &[Scope::MonitorsRead], None).await;
    let session = f.session(ada).await;
    f.change(ada, UserChange::Status(UserStatus::Disabled))
        .await;
    assert!(matches!(
        f.auth.authenticate_bearer(&token).await,
        Err(AppError::Unauthenticated)
    ));
    assert!(matches!(
        f.auth.authenticate_session(&session).await,
        Err(AppError::Unauthenticated)
    ));

    let bob = f.user("bob", Role::Editor).await;
    let token = f.token(bob, &[Scope::MonitorsRead], None).await;
    f.change(bob, UserChange::Status(UserStatus::Deleted)).await;
    assert!(matches!(
        f.auth.authenticate_bearer(&token).await,
        Err(AppError::Unauthenticated)
    ));
}

fn refused(r: Result<Principal, AppError>) -> bool {
    matches!(r, Err(AppError::Unauthenticated))
}

#[tokio::test]
async fn generated_bootstrap_token_authenticates_as_bootstrap() {
    let f = fixture();
    let (id, secret) = f.generated_bootstrap().await;
    assert!(secret.starts_with("mub_"), "{secret}");
    let p = f.auth.authenticate_bearer(&secret).await.unwrap();
    assert_eq!(p, Principal::Bootstrap { credential_id: id });
    assert_eq!(perms(&p), Scope::ALL.to_vec());
    assert_eq!(p.principal_id().unwrap().as_str(), "bootstrap-admin");
    assert_eq!(p.actor_id(), PrincipalId::bootstrap());
    let window = Duration::from_secs(15 * 60);
    assert!(p.require_minting(f.clock.now(), window).is_ok());
    assert!(p.require_recent(f.clock.now(), window).is_ok());
    assert!(matches!(
        p.require_session(),
        Err(AppError::SessionRequired)
    ));
    assert!(p.user().is_none() && p.token().is_none());
    // The stored id with another secret.
    let forged = token::issue(CredentialKind::Bootstrap, id);
    assert!(refused(
        f.auth
            .authenticate_bearer(forged.plaintext.expose_secret())
            .await
    ));
    // Never a session cookie.
    assert!(refused(f.auth.authenticate_session(&secret).await));
}

#[tokio::test]
async fn user_defined_bootstrap_secret_authenticates_by_derived_id() {
    let f = fixture();
    let id = f.file_bootstrap(FILE_SECRET).await;
    assert_eq!(id, token::bootstrap_credential_id(FILE_SECRET));
    let p = f.auth.authenticate_bearer(FILE_SECRET).await.unwrap();
    assert_eq!(p, Principal::Bootstrap { credential_id: id });
    assert_eq!(perms(&p), Scope::ALL.to_vec());
    assert_eq!(p.actor_id(), PrincipalId::bootstrap());
    // Another secret derives another id, and nothing is stored there.
    let other = FILE_SECRET.replace('f', "e");
    assert!(refused(f.auth.authenticate_bearer(&other).await));
    // A row under the derived id must also hold the secret's hash.
    let third = FILE_SECRET.replace('0', "9");
    f.bootstrap_row(token::bootstrap_credential_id(&third), FILE_SECRET)
        .await;
    assert!(refused(f.auth.authenticate_bearer(&third).await));
    assert!(refused(f.auth.authenticate_session(FILE_SECRET).await));
}

#[tokio::test]
async fn revoked_bootstrap_is_refused() {
    let f = fixture();
    let (generated_id, generated) = f.generated_bootstrap().await;
    let file_id = f.file_bootstrap(FILE_SECRET).await;
    assert!(f.auth.authenticate_bearer(&generated).await.is_ok());
    assert!(f.auth.authenticate_bearer(FILE_SECRET).await.is_ok());
    f.revoke(generated_id).await;
    f.revoke(file_id).await;
    assert!(refused(f.auth.authenticate_bearer(&generated).await));
    assert!(refused(f.auth.authenticate_bearer(FILE_SECRET).await));
    // The credential stays. Its separate credential_marks row is the tombstone.
    let row = f.store.get_credential(file_id).await.unwrap().unwrap();
    assert!(row.unwrap().is_revoked());
    // A revocation that replicates before the row: the row arrives already revoked.
    let late = "ffeeddccbbaa99887766554433221100ffeeddccbbaa99887766554433221100";
    let late_id = token::bootstrap_credential_id(late);
    f.revoke(late_id).await;
    f.bootstrap_row(late_id, late).await;
    assert!(refused(f.auth.authenticate_bearer(late).await));
}

#[tokio::test]
async fn bootstrap_bearer_rejects_garbage() {
    let f = fixture();
    // Short strings are never hashed into a lookup, even when a row would match them.
    let ten = "0123456789";
    let thirty_one = "0123456789abcdef0123456789abcde";
    assert_eq!((ten.len(), thirty_one.len()), (10, 31));
    for s in [ten, thirty_one] {
        f.bootstrap_row(token::bootstrap_credential_id(s), s).await;
    }
    for bearer in ["", " ", ten, thirty_one] {
        assert!(
            refused(f.auth.authenticate_bearer(bearer).await),
            "{bearer:?}"
        );
    }
    // Nor read: with storage down they are still 401, never 503.
    f.store
        .set_failure(Some(StorageError::Unavailable("down".into())));
    assert!(refused(f.auth.authenticate_bearer(ten).await));
    assert!(refused(f.auth.authenticate_bearer(thirty_one).await));
    f.store.set_failure(None);

    // Malformed mub_ strings, while the token they mangle is stored.
    let (id, generated) = f.generated_bootstrap().await;
    let malformed = [
        generated[..79].to_string(),
        format!("{generated}A"),
        format!("{}={}", &generated[..40], &generated[41..]),
        format!("{}x{}", &generated[..36], &generated[37..]),
        format!("{}G{}", &generated[..4], &generated[5..]),
        generated[..36].to_string(),
        "mub_".to_string(),
        format!("mub_{}_{}", "g".repeat(32), "a".repeat(43)),
    ];
    for bearer in &malformed {
        assert!(token::parse(bearer).is_none(), "{bearer}");
        assert!(
            refused(f.auth.authenticate_bearer(bearer).await),
            "{bearer}"
        );
    }
    // Well-formed tokens of every bearer kind, for ids nobody stored.
    for kind in [
        CredentialKind::Bootstrap,
        CredentialKind::ApiToken,
        CredentialKind::ClusterToken,
    ] {
        let t = token::issue(kind, CredentialId::from_uuid(Uuid::now_v7()));
        assert!(
            refused(
                f.auth
                    .authenticate_bearer(t.plaintext.expose_secret())
                    .await
            ),
            "{kind:?}"
        );
    }
    // Long strings that are no token: looked up under their derived id, found nowhere.
    for bearer in ["x".repeat(32), "z".repeat(8192), FILE_SECRET.to_string()] {
        assert!(refused(f.auth.authenticate_bearer(&bearer).await));
    }
    // A matching hash under the right id is not enough: the row must be a bootstrap one.
    let posing = token::issue(
        CredentialKind::Bootstrap,
        CredentialId::from_uuid(Uuid::now_v7()),
    );
    let posing = posing.plaintext.expose_secret();
    f.row_of_kind(
        CredentialKind::ClusterToken,
        token::parse(posing).unwrap().credential_id,
        posing,
    )
    .await;
    assert!(refused(f.auth.authenticate_bearer(posing).await));
    let secret = FILE_SECRET.replace('a', "b");
    f.row_of_kind(
        CredentialKind::ClusterToken,
        token::bootstrap_credential_id(&secret),
        &secret,
    )
    .await;
    assert!(refused(f.auth.authenticate_bearer(&secret).await));
    // A stored row that fails validation is refused, not an internal error.
    f.store.inject_invalid_credential(&id.to_string());
    assert!(refused(f.auth.authenticate_bearer(&generated).await));
}

#[tokio::test]
async fn token_prefixed_bearers_never_take_the_derived_path() {
    let f = fixture();
    // Long strings that start like a token of each kind but are no token: even with a
    // bootstrap row under the id derived from each, holding its hash, none is looked up.
    let prefixed: Vec<String> = CredentialKind::ALL
        .into_iter()
        .map(|k| format!("{}_{}", k.prefix(), "x".repeat(40)))
        .collect();
    for bearer in &prefixed {
        assert!(token::parse(bearer).is_none(), "{bearer}");
        f.bootstrap_row(token::bootstrap_credential_id(bearer), bearer)
            .await;
        assert!(
            refused(f.auth.authenticate_bearer(bearer).await),
            "{bearer}"
        );
    }
    // Nor read: with storage down they are still 401, never 503.
    f.store
        .set_failure(Some(StorageError::Unavailable("down".into())));
    for bearer in &prefixed {
        assert!(
            refused(f.auth.authenticate_bearer(bearer).await),
            "{bearer}"
        );
    }
    f.store.set_failure(None);
    // A prefix is the three letters and the underscore: other `mu…` secrets are hashed.
    for secret in [
        format!("mub{}", "x".repeat(40)),
        format!("mux_{}", "x".repeat(40)),
    ] {
        let id = f.file_bootstrap(&secret).await;
        assert_eq!(
            f.auth.authenticate_bearer(&secret).await.unwrap(),
            Principal::Bootstrap { credential_id: id },
            "{secret}"
        );
    }
}

#[tokio::test]
async fn cluster_and_personal_tokens_unaffected() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let pat = f.token(ada, &[Scope::MonitorsRead], None).await;
    let (cluster_id, cluster) = f.cluster_token(&[Scope::UsersWrite], None).await;
    let session = f.session(ada).await;
    // Bootstrap rows under the ids these strings would derive, holding their hashes: a known
    // token format is never looked up as a user-defined bootstrap secret.
    for s in [&pat, &cluster, &session] {
        f.bootstrap_row(token::bootstrap_credential_id(s), s).await;
    }
    let p = f.auth.authenticate_bearer(&pat).await.unwrap();
    assert!(matches!(&p, Principal::User(u) if matches!(u.via, AuthVia::ApiToken { .. })));
    assert_eq!(perms(&p), vec![Scope::MonitorsRead]);
    let p = f.auth.authenticate_bearer(&cluster).await.unwrap();
    assert!(matches!(&p, Principal::Token(t) if t.credential_id == cluster_id));
    assert!(p.permissions().allows(Scope::UsersWrite));
    assert!(!p.permissions().allows(Scope::MonitorsRead));
    assert!(
        refused(f.auth.authenticate_bearer(&session).await),
        "a session is no bearer token"
    );
    assert!(f.auth.authenticate_session(&session).await.is_ok());
    // A bootstrap token re-labelled as another kind is checked as that kind, and fails.
    let (_, generated) = f.generated_bootstrap().await;
    for prefix in ["mut_", "muc_", "mus_"] {
        let relabelled = generated.replacen("mub_", prefix, 1);
        assert!(refused(f.auth.authenticate_bearer(&relabelled).await));
        assert!(refused(f.auth.authenticate_session(&relabelled).await));
    }
}

#[tokio::test]
async fn wrong_kind_token_rejected() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let session = f.session(ada).await;
    let token = f.token(ada, &[Scope::MonitorsRead], None).await;
    assert!(matches!(
        f.auth.authenticate_bearer(&session).await,
        Err(AppError::Unauthenticated)
    ));
    assert!(matches!(
        f.auth.authenticate_session(&token).await,
        Err(AppError::Unauthenticated)
    ));
    // A forged token with a real credential id but the wrong secret.
    let id = token::parse(&token).unwrap().credential_id;
    let forged = token::issue(CredentialKind::ApiToken, id);
    assert!(matches!(
        f.auth
            .authenticate_bearer(forged.plaintext.expose_secret())
            .await,
        Err(AppError::Unauthenticated)
    ));
    assert!(matches!(
        f.auth.authenticate_bearer("garbage").await,
        Err(AppError::Unauthenticated)
    ));
}

#[tokio::test]
async fn session_cutoff_revokes_older_sessions() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let old = f.session(ada).await;
    f.clock.advance(Duration::from_millis(1));
    let (actor, _) = f.session_principal(ada).await;
    f.clock.advance(Duration::from_millis(1));
    f.auth.revoke_sessions(&actor, ada, &ctx()).await.unwrap();
    assert!(matches!(
        f.auth.authenticate_session(&old).await,
        Err(AppError::Unauthenticated)
    ));
    f.clock.advance(Duration::from_millis(1));
    let fresh = f.session(ada).await;
    assert!(f.auth.authenticate_session(&fresh).await.is_ok());
    let token = f.token(ada, &[Scope::MonitorsRead], None).await;
    assert!(
        f.auth.authenticate_bearer(&token).await.is_ok(),
        "API tokens survive sign-out-everywhere"
    );
}

#[tokio::test]
async fn revoke_sessions_deletes_visible_sessions_even_if_created_after_cutoff_time() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    // A session written by a node whose clock runs 30 s ahead.
    f.clock.advance(Duration::from_secs(30));
    let skewed = f.session(ada).await;
    f.clock.0.fetch_sub(30_000, Ordering::SeqCst);
    f.auth
        .revoke_sessions(&bootstrap(), ada, &ctx())
        .await
        .unwrap();
    assert!(
        matches!(
            f.auth.authenticate_session(&skewed).await,
            Err(AppError::Unauthenticated)
        ),
        "the cutoff alone would miss it; deleting visible rows catches it"
    );
    let id = token::parse(&skewed).unwrap().credential_id;
    assert!(f.store.get_credential(id).await.unwrap().is_none());
}

#[tokio::test]
async fn credential_cutoff_kills_tokens_and_sessions() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let token = f.token(ada, &[Scope::MonitorsRead], None).await;
    let session = f.session(ada).await;
    f.clock.advance(Duration::from_millis(5));
    f.change(ada, UserChange::CredentialsRevokedBefore(f.clock.now()))
        .await;
    assert!(matches!(
        f.auth.authenticate_bearer(&token).await,
        Err(AppError::Unauthenticated)
    ));
    assert!(matches!(
        f.auth.authenticate_session(&session).await,
        Err(AppError::Unauthenticated)
    ));
}

#[tokio::test]
async fn token_limit_enforced() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let (p, _) = f.session_principal(ada).await;
    let Principal::User(up) = p else { panic!() };
    let new = || NewToken {
        name: "t".into(),
        scopes: vec![Scope::MonitorsRead],
        expires_in_days: None,
    };
    for _ in 0..50 {
        f.auth.create_token(&up, new(), &ctx()).await.unwrap();
    }
    assert!(matches!(
        f.auth.create_token(&up, new(), &ctx()).await,
        Err(AppError::LimitReached { limit: 50, .. })
    ));
}

#[tokio::test]
async fn minting_requires_recent_session() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let (p, _) = f.session_principal(ada).await;
    let Principal::User(up) = p.clone() else {
        panic!()
    };
    f.clock.advance(Duration::from_secs(16 * 60));
    let err = f
        .auth
        .create_token(
            &up,
            NewToken {
                name: "late".into(),
                scopes: vec![Scope::MonitorsRead],
                expires_in_days: None,
            },
            &ctx(),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::ReauthenticationRequired), "{err:?}");
    let now = f.clock.now();
    let window = Duration::from_secs(15 * 60);
    assert!(matches!(
        p.require_minting(now, window),
        Err(AppError::ReauthenticationRequired)
    ));
    let token = f.token(ada, &[Scope::MonitorsRead], None).await;
    let tp = f.auth.authenticate_bearer(&token).await.unwrap();
    assert!(matches!(
        tp.require_minting(now, window),
        Err(AppError::SessionRequired)
    ));
    assert!(
        tp.require_recent(now, window).is_ok(),
        "API tokens are not sessions"
    );
    assert!(bootstrap().require_minting(now, window).is_ok());
    assert!(Principal::Cli.require_minting(now, window).is_ok());
    assert!(matches!(
        Principal::Anonymous.require_minting(now, window),
        Err(AppError::Unauthenticated)
    ));
    assert!(matches!(
        Principal::Anonymous.require(Scope::MonitorsRead),
        Err(AppError::Unauthenticated)
    ));
}

#[tokio::test]
async fn logout_deletes_session_and_audits_session_ended() {
    let f = fixture();
    let ada = f.user("ada", Role::Viewer).await;
    let (p, s) = f.session_principal(ada).await;
    let Principal::User(up) = p else { panic!() };
    f.auth.logout(&up, &ctx()).await.unwrap();
    assert!(matches!(
        f.auth.authenticate_session(&s).await,
        Err(AppError::Unauthenticated)
    ));
    let audit = f.store.list_audit(None, 10).await.unwrap();
    let actions: Vec<String> = audit.rows.into_iter().map(|r| r.unwrap().action).collect();
    assert_eq!(actions, vec!["session.ended"]);
}

#[tokio::test]
async fn secrets_never_reach_audit_details() {
    let f = fixture();
    // A username with letters no hex id or hash contains, so finding it means it leaked.
    let zoe = f.user("zoe", Role::Admin).await;
    let token = f
        .token(zoe, &[Scope::MonitorsRead, Scope::AuditRead], Some(30))
        .await;
    let (p, session) = f.session_principal(zoe).await;
    let Principal::User(up) = p else { panic!() };
    let id = token::parse(&token).unwrap().credential_id;
    f.auth
        .revoke_token(&Principal::User(up.clone()), Some(zoe), id, &ctx())
        .await
        .unwrap();
    f.auth.logout(&up, &ctx()).await.unwrap();
    let page = f.store.list_audit(None, 50).await.unwrap();
    assert!(page.rows.len() >= 3);
    for row in page.rows {
        let e = row.unwrap();
        let text = format!("{:?}", e);
        for secret in [&token, &session] {
            assert!(!text.contains(secret.as_str()), "{text}");
            let hash = token::hash(secret);
            assert!(!text.contains(hash.as_str()), "{text}");
        }
        assert!(!text.contains("zoe"), "no usernames in audit: {text}");
    }
}

#[tokio::test]
async fn only_cluster_token_audit_rows_record_the_name() {
    // A revoked token has no row left to name it. A cluster token's audit rows do; a personal
    // token's name may be personal data and audit rows are insert-only, so its rows never do.
    let f = fixture();
    let grace = f.user("grace", Role::Admin).await;
    let (p, _) = f.session_principal(grace).await;
    let Principal::User(up) = &p else { panic!() };
    let new = |name: &str| NewToken {
        name: name.into(),
        scopes: vec![Scope::MonitorsRead],
        expires_in_days: None,
    };
    let (personal, _) = f
        .auth
        .create_token(up, new("laptop"), &ctx())
        .await
        .unwrap();
    let (cluster, _) = f
        .auth
        .create_cluster_token(&p, new("ci deploy"), &ctx())
        .await
        .unwrap();
    f.auth
        .revoke_token(&p, Some(grace), personal.id, &ctx())
        .await
        .unwrap();
    f.auth
        .revoke_token(&p, None, cluster.id, &ctx())
        .await
        .unwrap();
    let mut named: Vec<(String, String, String)> = f
        .store
        .list_audit(None, 50)
        .await
        .unwrap()
        .rows
        .into_iter()
        .map(Result::unwrap)
        .filter(|e| e.action.starts_with("token."))
        .map(|e| {
            let name = e.details.get("name").and_then(|v| v.as_str());
            (e.action, e.target_id, name.unwrap_or("").to_string())
        })
        .collect();
    named.sort();
    let row = |action: &str, id: CredentialId, name: &str| {
        (action.to_string(), id.to_string(), name.to_string())
    };
    let mut want = vec![
        row("token.created", personal.id, ""),
        row("token.created", cluster.id, "ci deploy"),
        row("token.revoked", personal.id, ""),
        row("token.revoked", cluster.id, "ci deploy"),
    ];
    want.sort();
    assert_eq!(named, want);
}

#[tokio::test]
async fn the_largest_token_still_fits_its_audit_row() {
    // Every scope, an expiry, and a name of 64 four-byte characters: the audit details stay
    // within their 512 bytes (the name is shortened there if it must be).
    let f = fixture();
    let grace = f.user("grace", Role::Admin).await;
    let (p, _) = f.session_principal(grace).await;
    let name = "𝔊".repeat(64);
    let (view, _) = f
        .auth
        .create_cluster_token(
            &p,
            NewToken {
                name: name.clone(),
                scopes: Scope::ALL.to_vec(),
                expires_in_days: Some(3650),
            },
            &ctx(),
        )
        .await
        .unwrap();
    assert_eq!(view.name, name, "the token keeps its full name");
    f.auth
        .revoke_token(&p, None, view.id, &ctx())
        .await
        .unwrap();
    for e in f.store.list_audit(None, 50).await.unwrap().rows {
        let e = e.unwrap();
        if e.action.starts_with("token.") {
            let audited = e.details["name"].as_str().unwrap();
            assert!(
                !audited.is_empty() && name.starts_with(audited),
                "{audited}"
            );
        }
    }
}

#[tokio::test]
async fn storage_outage_is_not_reported_as_bad_credentials() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let token = f.token(ada, &[Scope::MonitorsRead], None).await;
    f.store
        .set_failure(Some(StorageError::Unavailable("down".into())));
    assert!(matches!(
        f.auth.authenticate_bearer(&token).await,
        Err(AppError::StorageUnavailable)
    ));
    f.store.set_failure(None);
    assert!(f.auth.authenticate_bearer(&token).await.is_ok());
}

#[tokio::test]
async fn cluster_token_authenticates_with_exactly_its_scopes() {
    let f = fixture();
    let (id, secret) = f.cluster_token(&[Scope::UsersWrite], None).await;
    let p = f.auth.authenticate_bearer(&secret).await.unwrap();
    let Principal::Token(t) = &p else {
        panic!("token principal, got {p:?}")
    };
    assert_eq!(t.credential_id, id);
    assert_eq!(t.name, "ci");
    assert!(p.permissions().allows(Scope::UsersWrite));
    assert!(!p.permissions().allows(Scope::MonitorsRead));
    assert_eq!(p.actor_id(), PrincipalId::token(id));
    assert_eq!(p.principal_id(), Some(PrincipalId::token(id)));
    assert!(p.token().is_some() && p.user().is_none());
    assert!(p.require(Scope::UsersWrite).is_ok());
    assert!(matches!(
        p.require(Scope::MonitorsRead),
        Err(AppError::Forbidden { .. })
    ));
}

#[tokio::test]
async fn expired_cluster_token_is_rejected() {
    let f = fixture();
    let (_, secret) = f
        .cluster_token(&[Scope::UsersWrite], Some(f.now() + 1_000))
        .await;
    assert!(f.auth.authenticate_bearer(&secret).await.is_ok());
    f.clock.advance(Duration::from_secs(2));
    assert!(matches!(
        f.auth.authenticate_bearer(&secret).await,
        Err(AppError::Unauthenticated)
    ));
}

#[tokio::test]
async fn cluster_token_survives_its_creator() {
    let f = fixture();
    let admin = f.user("root", Role::Admin).await;
    let other = f.user("other", Role::Admin).await;
    let (_, secret) = f
        .cluster_token_row(
            CredentialKind::ClusterToken,
            None,
            &[Scope::MonitorsRead],
            None,
            &format!("user:{admin}"),
        )
        .await;
    f.users
        .delete_user(&bootstrap(), admin, &ctx())
        .await
        .unwrap();
    let _ = other;
    let p = f.auth.authenticate_bearer(&secret).await.unwrap();
    assert!(matches!(p, Principal::Token(_)));
}

#[tokio::test]
async fn pat_presented_as_cluster_kind_is_rejected() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let pat = f.token(ada, &[Scope::MonitorsRead], None).await;
    let forged = pat.replacen("mut_", "muc_", 1);
    assert!(forged.starts_with("muc_"));
    assert!(matches!(
        f.auth.authenticate_bearer(&forged).await,
        Err(AppError::Unauthenticated)
    ));
    // A muc_ secret whose row is kind api_token (and owned).
    let (_, secret) = f
        .cluster_token_row(
            CredentialKind::ApiToken,
            Some(ada),
            &[Scope::MonitorsRead],
            None,
            "bootstrap-admin",
        )
        .await;
    assert!(matches!(
        f.auth.authenticate_bearer(&secret).await,
        Err(AppError::Unauthenticated)
    ));
}

#[tokio::test]
async fn unknown_kind_row_is_unauthenticated() {
    let f = fixture();
    let (id, secret) = f.cluster_token(&[Scope::UsersWrite], None).await;
    f.store.inject_invalid_credential(&id.to_string());
    assert!(matches!(
        f.auth.authenticate_bearer(&secret).await,
        Err(AppError::Unauthenticated)
    ));
}

#[tokio::test]
async fn cluster_token_storage_outage_is_a_storage_error() {
    let f = fixture();
    let (_, secret) = f.cluster_token(&[Scope::UsersWrite], None).await;
    f.store
        .set_failure(Some(StorageError::Unavailable("down".into())));
    assert!(matches!(
        f.auth.authenticate_bearer(&secret).await,
        Err(AppError::StorageUnavailable)
    ));
}

#[tokio::test]
async fn token_principal_never_mints() {
    let f = fixture();
    let (_, secret) = f.cluster_token(&[Scope::UsersWrite], None).await;
    let p = f.auth.authenticate_bearer(&secret).await.unwrap();
    let window = Duration::from_secs(300);
    assert!(matches!(
        p.require_minting(TimestampMs(T0), window),
        Err(AppError::SessionRequired)
    ));
    assert!(matches!(
        p.require_session(),
        Err(AppError::SessionRequired)
    ));
    assert!(p.require_recent(TimestampMs(T0), window).is_ok());
}
