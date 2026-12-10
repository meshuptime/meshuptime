#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Passkey sign-in, enrollment and account passkeys against a software authenticator.

use meshuptime_application::{
    AppError, AuditContext, AuthCore, AuthDeps, AuthService, AuthSettings, Clock, Principal,
    SessionIssued,
};
use meshuptime_auth::passkey::{PasskeyRp, PasskeySettings};
use meshuptime_auth::token;
use meshuptime_domain::auth::{
    CredentialKind, CredentialRecord, Role, UserChange, UserEvent, UserIdentity, UserStatus,
    Username,
};
use meshuptime_domain::ids::{CredentialId, NodeId, PrincipalId, UserEventId, UserId};
use meshuptime_domain::monitor::Author;
use meshuptime_domain::time::{RevisionClock, TimestampMs};
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{AuditRepository, AuthWrite, UserRepository};
use meshuptime_testkit::VirtualAuthenticator;
use secrecy::ExposeSecret;
use serde_json::json;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};
use url::Url;
use uuid::Uuid;

const T0: i64 = 1_800_000_000_000;
const ORIGIN: &str = "http://localhost:8080";

struct TestClock(AtomicI64);

impl Clock for TestClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.0.load(Ordering::SeqCst))
    }
}

struct Fixture {
    store: Arc<MemoryStore>,
    clock: Arc<TestClock>,
    auth: AuthService,
}

fn node() -> NodeId {
    NodeId::from_uuid(Uuid::from_u128(0xA))
}

fn fixture_with(passkeys: bool, capacity: Option<usize>) -> Fixture {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(TestClock(AtomicI64::new(T0)));
    let rp = passkeys.then(|| {
        PasskeyRp::new(&PasskeySettings {
            rp_id: "localhost".into(),
            rp_name: "meshuptime".into(),
            origins: vec![Url::parse(ORIGIN).unwrap()],
            allow_subdomains: false,
        })
        .unwrap()
    });
    let mut core = AuthCore::new(AuthDeps {
        users: store.clone(),
        audit: store.clone(),
        clock: clock.clone(),
        node_id: node(),
        settings: AuthSettings::default(),
        passkeys: rp,
    });
    if let Some(c) = capacity {
        core = core.with_ceremony_capacity(c);
    }
    Fixture {
        store,
        clock,
        auth: AuthService::new(Arc::new(core)),
    }
}

fn fixture() -> Fixture {
    fixture_with(true, None)
}

/// The principal of some stored bootstrap credential.
fn bootstrap() -> Principal {
    Principal::Bootstrap {
        credential_id: CredentialId::from_uuid(Uuid::from_u128(0xB0)),
    }
}

fn ctx() -> AuditContext {
    AuditContext {
        request_id: Some("req-p".into()),
    }
}

fn event(user: UserId, clock: i64, change: UserChange) -> UserEvent {
    UserEvent {
        event_id: UserEventId::from_uuid(Uuid::now_v7()),
        user_id: user,
        clock: RevisionClock(clock),
        change,
        author: Author {
            node_id: node(),
            principal: PrincipalId::bootstrap(),
        },
        created_at: TimestampMs(clock),
    }
}

impl Fixture {
    fn now_ms(&self) -> i64 {
        self.clock.now().0
    }

    async fn user(&self, name: &str, role: Role) -> UserId {
        let id = UserId::from_uuid(Uuid::now_v7());
        let t = self.now_ms();
        self.store
            .apply(&[
                AuthWrite::InsertUser(UserIdentity {
                    user_id: id,
                    username: Some(Username::parse(name).unwrap()),
                    created_at: TimestampMs(t),
                    created_by_node: node(),
                    created_by: PrincipalId::bootstrap(),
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
        self.store
            .apply(&[AuthWrite::InsertUserEvent(event(
                user,
                self.now_ms() + 1_000_000,
                change,
            ))])
            .await
            .unwrap();
    }

    /// An enrollment token as an admin would issue it.
    async fn enrollment(&self, user: UserId, ttl_ms: i64) -> String {
        let id = CredentialId::from_uuid(Uuid::now_v7());
        let issued = token::issue(CredentialKind::Enrollment, id);
        let t = self.now_ms();
        self.store
            .apply(&[AuthWrite::InsertCredential(CredentialRecord {
                credential_id: id,
                user_id: Some(user),
                kind: CredentialKind::Enrollment,
                name: String::new(),
                secret_hash: issued.hash.clone(),
                scopes: vec![],
                created_at: TimestampMs(t),
                expires_at: Some(TimestampMs(t + ttl_ms)),
                revoked_at: None,
                retires: None,
                created_by_node: node(),
                created_by: PrincipalId::bootstrap(),
            })])
            .await
            .unwrap();
        issued.plaintext.expose_secret().to_string()
    }

    async fn enroll(
        &self,
        user: UserId,
        va: &mut VirtualAuthenticator,
        name: &str,
    ) -> SessionIssued {
        let token = self.enrollment(user, 3_600_000).await;
        let start = self
            .auth
            .start_enrollment(&token, Instant::now())
            .await
            .unwrap();
        let response = va.register(&start.options, ORIGIN).unwrap();
        self.auth
            .finish_enrollment(&start.ceremony_id, &response, name, &ctx(), Instant::now())
            .await
            .unwrap()
    }

    async fn sign_in(&self, va: &mut VirtualAuthenticator) -> Result<SessionIssued, AppError> {
        let start = self.auth.start_login(Instant::now()).unwrap();
        let assertion = va.authenticate(&start.options, ORIGIN).unwrap();
        self.auth
            .finish_login(&start.ceremony_id, &assertion, &ctx(), Instant::now())
            .await
    }
}

fn base64_url(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n =
            chunk.iter().fold(0u32, |acc, b| (acc << 8) | u32::from(*b)) << (8 * (3 - chunk.len()));
        for i in 0..=chunk.len() {
            out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

async fn actions(store: &MemoryStore) -> Vec<String> {
    let mut a: Vec<String> = store
        .list_audit(None, 100)
        .await
        .unwrap()
        .rows
        .into_iter()
        .map(|r| r.unwrap().action)
        .collect();
    a.sort();
    a
}

#[tokio::test]
async fn enrollment_registers_passkey_consumes_token_and_signs_in() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let token = f.enrollment(ada, 3_600_000).await;
    let start = f
        .auth
        .start_enrollment(&token, Instant::now())
        .await
        .unwrap();
    assert_eq!(start.username.as_ref().unwrap().as_str(), "ada");
    assert_eq!(start.options["publicKey"]["user"]["name"], "ada");
    let mut va = VirtualAuthenticator::new();
    let response = va.register(&start.options, ORIGIN).unwrap();
    let issued = f
        .auth
        .finish_enrollment(
            &start.ceremony_id,
            &response,
            "MacBook",
            &ctx(),
            Instant::now(),
        )
        .await
        .unwrap();
    assert!(issued.token.expose_secret().starts_with("mus_"));
    assert_eq!(
        issued.csrf_token,
        f.auth.csrf_token(issued.token.expose_secret())
    );
    assert_eq!(issued.expires_at, TimestampMs(f.now_ms() + 168 * 3_600_000));
    let p = f
        .auth
        .authenticate_session(issued.token.expose_secret())
        .await
        .unwrap();
    assert_eq!(p.user().unwrap().user_id, ada);
    assert_eq!(p, issued.principal);
    let keys = f.auth.list_passkeys(ada).await.unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].name, "MacBook");
    let id = token::parse(&token).unwrap().credential_id;
    assert!(
        f.store.get_credential(id).await.unwrap().is_none(),
        "token consumed"
    );
    assert_eq!(
        actions(&f.store).await,
        vec!["passkey.registered", "session.created"]
    );
}

#[tokio::test]
async fn enrollment_token_is_single_use() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let token = f.enrollment(ada, 3_600_000).await;
    let mut va = VirtualAuthenticator::new();
    let start = f
        .auth
        .start_enrollment(&token, Instant::now())
        .await
        .unwrap();
    let response = va.register(&start.options, ORIGIN).unwrap();
    f.auth
        .finish_enrollment(&start.ceremony_id, &response, "a", &ctx(), Instant::now())
        .await
        .unwrap();
    assert!(matches!(
        f.auth.start_enrollment(&token, Instant::now()).await,
        Err(AppError::EnrollmentInvalid)
    ));
}

#[tokio::test]
async fn a_token_used_twice_before_finishing_registers_only_once_per_node() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let token = f.enrollment(ada, 3_600_000).await;
    let first = f
        .auth
        .start_enrollment(&token, Instant::now())
        .await
        .unwrap();
    let second = f
        .auth
        .start_enrollment(&token, Instant::now())
        .await
        .unwrap();
    let mut a = VirtualAuthenticator::new();
    let mut b = VirtualAuthenticator::new();
    let ra = a.register(&first.options, ORIGIN).unwrap();
    let rb = b.register(&second.options, ORIGIN).unwrap();
    f.auth
        .finish_enrollment(&first.ceremony_id, &ra, "a", &ctx(), Instant::now())
        .await
        .unwrap();
    assert!(matches!(
        f.auth
            .finish_enrollment(&second.ceremony_id, &rb, "b", &ctx(), Instant::now())
            .await,
        Err(AppError::EnrollmentInvalid)
    ));
    assert_eq!(f.auth.list_passkeys(ada).await.unwrap().len(), 1);
}

#[tokio::test]
async fn expired_enrollment_token_is_invalid() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let token = f.enrollment(ada, 1_000).await;
    f.clock.0.fetch_add(1_000, Ordering::SeqCst);
    assert!(matches!(
        f.auth.start_enrollment(&token, Instant::now()).await,
        Err(AppError::EnrollmentInvalid)
    ));
    assert!(matches!(
        f.auth.start_enrollment("mue_garbage", Instant::now()).await,
        Err(AppError::EnrollmentInvalid)
    ));
    let disabled = f.user("bob", Role::Editor).await;
    let token = f.enrollment(disabled, 3_600_000).await;
    f.change(disabled, UserChange::Status(UserStatus::Disabled))
        .await;
    assert!(matches!(
        f.auth.start_enrollment(&token, Instant::now()).await,
        Err(AppError::EnrollmentInvalid)
    ));
}

#[tokio::test]
async fn sign_in_with_registered_passkey_creates_session() {
    let f = fixture();
    let ada = f.user("ada", Role::Viewer).await;
    let mut va = VirtualAuthenticator::new();
    f.enroll(ada, &mut va, "laptop").await;
    let issued = f.sign_in(&mut va).await.unwrap();
    let p = f
        .auth
        .authenticate_session(issued.token.expose_secret())
        .await
        .unwrap();
    assert_eq!(p.user().unwrap().user_id, ada);
    assert_eq!(p.user().unwrap().role, Role::Viewer);
}

#[tokio::test]
async fn sign_in_failures_are_uniform() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let mut va = VirtualAuthenticator::new();
    f.enroll(ada, &mut va, "laptop").await;

    // An authenticator the server has never seen.
    let mut stranger = VirtualAuthenticator::new();
    let start = f.auth.start_login(Instant::now()).unwrap();
    let foreign_reg = stranger
        .register(
            &json!({"publicKey": {"rp": {"id": "localhost"}, "challenge": "AAAA", "user": {"id": "AAAAAAAAAAAAAAAAAAAAAA"}}}),
            ORIGIN,
        )
        .unwrap();
    assert!(foreign_reg.is_object());
    let assertion = stranger.authenticate(&start.options, ORIGIN).unwrap();
    assert!(matches!(
        f.auth
            .finish_login(&start.ceremony_id, &assertion, &ctx(), Instant::now())
            .await,
        Err(AppError::SignInFailed)
    ));

    // A tampered signature.
    va.tamper_next_signature();
    assert!(matches!(
        f.sign_in(&mut va).await,
        Err(AppError::SignInFailed)
    ));

    // Garbage.
    let start = f.auth.start_login(Instant::now()).unwrap();
    assert!(matches!(
        f.auth
            .finish_login(
                &start.ceremony_id,
                &json!({"nope": 1}),
                &ctx(),
                Instant::now()
            )
            .await,
        Err(AppError::SignInFailed)
    ));

    // A valid assertion whose (unsigned) user handle names another account.
    let start = f.auth.start_login(Instant::now()).unwrap();
    let mut assertion = va.authenticate(&start.options, ORIGIN).unwrap();
    let other = base64_url(UserId::from_uuid(Uuid::from_u128(42)).as_uuid().as_bytes());
    assertion["response"]["userHandle"] = json!(other);
    assert!(matches!(
        f.auth
            .finish_login(&start.ceremony_id, &assertion, &ctx(), Instant::now())
            .await,
        Err(AppError::SignInFailed)
    ));

    // A disabled user with a valid passkey.
    f.change(ada, UserChange::Status(UserStatus::Disabled))
        .await;
    assert!(matches!(
        f.sign_in(&mut va).await,
        Err(AppError::SignInFailed)
    ));
}

#[tokio::test]
async fn ceremony_is_single_use() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let mut va = VirtualAuthenticator::new();
    f.enroll(ada, &mut va, "laptop").await;
    let start = f.auth.start_login(Instant::now()).unwrap();
    let assertion = va.authenticate(&start.options, ORIGIN).unwrap();
    f.auth
        .finish_login(&start.ceremony_id, &assertion, &ctx(), Instant::now())
        .await
        .unwrap();
    assert!(matches!(
        f.auth
            .finish_login(&start.ceremony_id, &assertion, &ctx(), Instant::now())
            .await,
        Err(AppError::CeremonyExpired)
    ));
    assert!(matches!(
        f.auth
            .finish_login("unknown-ceremony", &assertion, &ctx(), Instant::now())
            .await,
        Err(AppError::CeremonyExpired)
    ));
    let start = f.auth.start_login(Instant::now()).unwrap();
    let assertion = va.authenticate(&start.options, ORIGIN).unwrap();
    assert!(matches!(
        f.auth
            .finish_login(
                &start.ceremony_id,
                &assertion,
                &ctx(),
                Instant::now() + Duration::from_secs(301)
            )
            .await,
        Err(AppError::CeremonyExpired)
    ));
}

#[tokio::test]
async fn ceremony_capacity_yields_overloaded() {
    let f = fixture_with(true, Some(2));
    f.auth.start_login(Instant::now()).unwrap();
    f.auth.start_login(Instant::now()).unwrap();
    assert!(matches!(
        f.auth.start_login(Instant::now()),
        Err(AppError::Overloaded)
    ));
}

#[tokio::test]
async fn passkeys_not_configured() {
    let f = fixture_with(false, None);
    assert!(matches!(
        f.auth.start_login(Instant::now()),
        Err(AppError::PasskeysNotConfigured)
    ));
    let ada = f.user("ada", Role::Editor).await;
    let token = f.enrollment(ada, 3_600_000).await;
    assert!(matches!(
        f.auth.start_enrollment(&token, Instant::now()).await,
        Err(AppError::PasskeysNotConfigured)
    ));
}

#[tokio::test]
async fn registration_ceremony_is_bound_to_its_user() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let bob = f.user("bob", Role::Editor).await;
    let mut va = VirtualAuthenticator::new();
    let ada_session = f.enroll(ada, &mut va, "a").await;
    let mut vb = VirtualAuthenticator::new();
    let bob_session = f.enroll(bob, &mut vb, "b").await;
    let ada_p = ada_session.principal.user().unwrap().clone();
    let bob_p = bob_session.principal.user().unwrap().clone();
    let start = f
        .auth
        .start_passkey_registration(&ada_p, Instant::now())
        .await
        .unwrap();
    let mut extra = VirtualAuthenticator::new();
    let response = extra.register(&start.options, ORIGIN).unwrap();
    assert!(matches!(
        f.auth
            .finish_passkey_registration(
                &bob_p,
                &start.ceremony_id,
                &response,
                "x",
                &ctx(),
                Instant::now()
            )
            .await,
        Err(AppError::CeremonyExpired)
    ));
    assert_eq!(f.auth.list_passkeys(bob).await.unwrap().len(), 1);
}

#[tokio::test]
async fn add_second_passkey_then_sign_in_with_it() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let mut va = VirtualAuthenticator::new();
    let session = f.enroll(ada, &mut va, "laptop").await;
    let p = session.principal.user().unwrap().clone();
    let start = f
        .auth
        .start_passkey_registration(&p, Instant::now())
        .await
        .unwrap();
    let mut phone = VirtualAuthenticator::new();
    let response = phone.register(&start.options, ORIGIN).unwrap();
    let view = f
        .auth
        .finish_passkey_registration(
            &p,
            &start.ceremony_id,
            &response,
            "phone",
            &ctx(),
            Instant::now(),
        )
        .await
        .unwrap();
    assert_eq!(view.name, "phone");
    assert_eq!(f.auth.list_passkeys(ada).await.unwrap().len(), 2);
    assert!(f.sign_in(&mut phone).await.is_ok());
}

#[tokio::test]
async fn registering_a_passkey_needs_a_recent_session() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let mut va = VirtualAuthenticator::new();
    let session = f.enroll(ada, &mut va, "laptop").await;
    let p = session.principal.user().unwrap().clone();
    f.clock.0.fetch_add(16 * 60 * 1000, Ordering::SeqCst);
    assert!(matches!(
        f.auth.start_passkey_registration(&p, Instant::now()).await,
        Err(AppError::ReauthenticationRequired)
    ));
}

#[tokio::test]
async fn last_passkey_cannot_be_self_removed_but_admin_can() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let mut va = VirtualAuthenticator::new();
    let session = f.enroll(ada, &mut va, "laptop").await;
    let key = f.auth.list_passkeys(ada).await.unwrap()[0].id;
    assert!(matches!(
        f.auth
            .delete_passkey(&session.principal, ada, key, &ctx())
            .await,
        Err(AppError::Conflict {
            code: "last-passkey"
        })
    ));
    // Another editor may not touch it.
    let bob = f.user("bob", Role::Editor).await;
    let mut vb = VirtualAuthenticator::new();
    let bob_session = f.enroll(bob, &mut vb, "b").await;
    assert!(matches!(
        f.auth
            .delete_passkey(&bob_session.principal, ada, key, &ctx())
            .await,
        Err(AppError::Forbidden { .. })
    ));
    // An administrator may (recovery: the device was lost).
    f.auth
        .delete_passkey(&bootstrap(), ada, key, &ctx())
        .await
        .unwrap();
    assert!(f.auth.list_passkeys(ada).await.unwrap().is_empty());
    assert!(matches!(
        f.sign_in(&mut va).await,
        Err(AppError::SignInFailed)
    ));
}

#[tokio::test]
async fn passkey_limit_enforced() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let mut va = VirtualAuthenticator::new();
    let session = f.enroll(ada, &mut va, "first").await;
    let p = session.principal.user().unwrap().clone();
    for i in 1..20 {
        let start = f
            .auth
            .start_passkey_registration(&p, Instant::now())
            .await
            .unwrap();
        let mut k = VirtualAuthenticator::new();
        let r = k.register(&start.options, ORIGIN).unwrap();
        f.auth
            .finish_passkey_registration(
                &p,
                &start.ceremony_id,
                &r,
                &format!("k{i}"),
                &ctx(),
                Instant::now(),
            )
            .await
            .unwrap();
    }
    assert!(matches!(
        f.auth.start_passkey_registration(&p, Instant::now()).await,
        Err(AppError::LimitReached { limit: 20, .. })
    ));
}

#[tokio::test]
async fn duplicate_credential_id_rejected() {
    let f = fixture();
    let ada = f.user("ada", Role::Editor).await;
    let mut va = VirtualAuthenticator::new();
    let session = f.enroll(ada, &mut va, "laptop").await;
    let p = session.principal.user().unwrap().clone();
    let start = f
        .auth
        .start_passkey_registration(&p, Instant::now())
        .await
        .unwrap();
    let excluded = start.options["publicKey"]["excludeCredentials"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(excluded, 1, "existing credentials are excluded");
    // A hostile authenticator ignores the exclude list and attests an existing credential id.
    va.ignore_exclude_list(true);
    let existing = va.credential_ids()[0].clone();
    va.reuse_credential_id_once(&existing).unwrap();
    let response = va.register(&start.options, ORIGIN).unwrap();
    let err = f
        .auth
        .finish_passkey_registration(
            &p,
            &start.ceremony_id,
            &response,
            "dup",
            &ctx(),
            Instant::now(),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            AppError::InvalidInput {
                field: "credential",
                ..
            }
        ),
        "{err:?}"
    );
    assert_eq!(f.auth.list_passkeys(ada).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_sign_in_flood_cannot_starve_enrollment() {
    let f = fixture_with(true, Some(2));
    for _ in 0..2 {
        f.auth.start_login(Instant::now()).unwrap();
    }
    assert!(matches!(
        f.auth.start_login(Instant::now()),
        Err(AppError::Overloaded)
    ));
    // Anonymous sign-in starts have their own capacity: enrollment still works.
    let user = f.user("newcomer", Role::Viewer).await;
    let token = f.enrollment(user, 3_600_000).await;
    assert!(
        f.auth
            .start_enrollment(&token, Instant::now())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn an_enrollment_link_registers_one_passkey_even_when_finished_concurrently() {
    let f = fixture();
    let user = f.user("twice", Role::Viewer).await;
    let token = f.enrollment(user, 3_600_000).await;
    let one = f
        .auth
        .start_enrollment(&token, Instant::now())
        .await
        .unwrap();
    let two = f
        .auth
        .start_enrollment(&token, Instant::now())
        .await
        .unwrap();
    let mut va1 = VirtualAuthenticator::new();
    let mut va2 = VirtualAuthenticator::new();
    let r1 = va1.register(&one.options, ORIGIN).unwrap();
    let r2 = va2.register(&two.options, ORIGIN).unwrap();
    let audit = ctx();
    let (a, b) = tokio::join!(
        f.auth
            .finish_enrollment(&one.ceremony_id, &r1, "one", &audit, Instant::now()),
        f.auth
            .finish_enrollment(&two.ceremony_id, &r2, "two", &audit, Instant::now())
    );
    assert_eq!(
        [a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(),
        1,
        "one link, one passkey: {a:?} / {b:?}"
    );
    assert_eq!(f.auth.list_passkeys(user).await.unwrap().len(), 1);
}
