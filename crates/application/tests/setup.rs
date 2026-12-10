#![allow(clippy::unwrap_used, clippy::expect_used)]
//! First-run setup (`POST /api/v1/setup`): the bootstrap token creates the first administrator
//! and an enrollment link that, once finished, revokes exactly that bootstrap credential.

use meshuptime_application::{
    AppError, AuditContext, AuthCompactor, AuthCore, AuthDeps, AuthService, AuthSettings, Clock,
    NewUser, Principal, RequestContext, SessionIssued, SetupOutcome, SetupService, TokenPrincipal,
    UserPatch, UserService,
};
use meshuptime_auth::passkey::{PasskeyRp, PasskeySettings};
use meshuptime_auth::token;
use meshuptime_domain::auth::{
    AuditEvent, CredentialKind, CredentialRecord, PermissionSet, Profile, Role, UserStatus,
    Username,
};
use meshuptime_domain::ids::{CredentialId, NodeId, PrincipalId, UserId};
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{AuditRepository, AuthWrite, UserRepository};
use meshuptime_testkit::VirtualAuthenticator;
use secrecy::ExposeSecret;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::{Duration, Instant};
use url::Url;
use uuid::Uuid;

const T0: i64 = 1_800_000_000_000;
const ORIGIN: &str = "http://localhost:8080";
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
    setup: SetupService,
    compactor: AuthCompactor,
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
        passkeys: Some(
            PasskeyRp::new(&PasskeySettings {
                rp_id: "localhost".into(),
                rp_name: "meshuptime".into(),
                origins: vec![Url::parse(ORIGIN).unwrap()],
                allow_subdomains: false,
            })
            .unwrap(),
        ),
    }));
    Fixture {
        store,
        clock,
        auth: AuthService::new(core.clone()),
        users: UserService::new(core.clone()),
        setup: SetupService::new(core.clone()),
        compactor: AuthCompactor::new(core),
    }
}

fn ctx() -> AuditContext {
    AuditContext {
        request_id: Some("req-setup".into()),
    }
}

fn credential_of(p: &Principal) -> CredentialId {
    match p {
        Principal::Bootstrap { credential_id } => *credential_id,
        other => panic!("not a bootstrap principal: {other:?}"),
    }
}

/// The bootstrap row `id` holding the hash of `secret`.
fn bootstrap_row(id: CredentialId, secret: &str, created_at: i64) -> CredentialRecord {
    CredentialRecord {
        credential_id: id,
        user_id: None,
        kind: CredentialKind::Bootstrap,
        name: "bootstrap".into(),
        secret_hash: token::hash(secret),
        scopes: vec![],
        created_at: TimestampMs(created_at),
        expires_at: None,
        revoked_at: None,
        retires: None,
        created_by_node: NodeId::from_uuid(Uuid::nil()),
        created_by: PrincipalId::bootstrap(),
    }
}

impl Fixture {
    /// A generated bootstrap token (`mub_…`), stored: its principal and plaintext.
    async fn generated_token(&self) -> (Principal, String) {
        let id = CredentialId::from_uuid(Uuid::now_v7());
        let issued = token::issue(CredentialKind::Bootstrap, id);
        let secret = issued.plaintext.expose_secret().to_string();
        self.store
            .apply(&[AuthWrite::InsertCredential(bootstrap_row(id, &secret, T0))])
            .await
            .unwrap();
        (Principal::Bootstrap { credential_id: id }, secret)
    }

    /// The operator's user-defined file token, stored as provisioning stores it.
    async fn file_token(&self) -> Principal {
        let id = token::bootstrap_credential_id(FILE_SECRET);
        self.store
            .apply(&[AuthWrite::InsertCredential(bootstrap_row(
                id,
                FILE_SECRET,
                0,
            ))])
            .await
            .unwrap();
        Principal::Bootstrap { credential_id: id }
    }

    async fn setup(&self, actor: &Principal, name: &str) -> Result<SetupOutcome, AppError> {
        self.setup.setup(actor, name, None, &ctx()).await
    }

    /// A user made through `POST /api/v1/users` (headless automation), with their link.
    async fn headless(&self, actor: &Principal, name: &str, role: Role) -> (UserId, String) {
        let created = self
            .users
            .create_user(
                actor,
                NewUser {
                    username: name.into(),
                    role,
                    profile: Profile::default(),
                },
                &RequestContext {
                    principal: actor.actor_id(),
                    node_id: node(),
                    idempotency_key: None,
                    method: "POST",
                    route: "/api/v1/users",
                },
                &ctx(),
            )
            .await
            .unwrap();
        let token = created
            .enrollment
            .unwrap()
            .token
            .expose_secret()
            .to_string();
        (created.user.id, token)
    }

    /// Registers a passkey with the enrollment link `token`, which signs its user in.
    async fn enroll(&self, token: &str) -> Result<SessionIssued, AppError> {
        let start = self.auth.start_enrollment(token, Instant::now()).await?;
        let mut va = VirtualAuthenticator::new();
        let response = va.register(&start.options, ORIGIN).unwrap();
        self.auth
            .finish_enrollment(&start.ceremony_id, &response, "key", &ctx(), Instant::now())
            .await
    }

    async fn link_works(&self, token: &str) -> bool {
        self.auth
            .start_enrollment(token, Instant::now())
            .await
            .is_ok()
    }

    async fn enrollments(&self, user: UserId) -> Vec<CredentialRecord> {
        self.store
            .credentials_for_user(user, CredentialKind::Enrollment)
            .await
            .unwrap()
            .into_iter()
            .map(Result::unwrap)
            .collect()
    }

    async fn revoked(&self, id: CredentialId) -> bool {
        self.store
            .get_credential(id)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
            .is_revoked()
    }

    async fn named(&self, name: &str) -> usize {
        self.store
            .users_by_username(&Username::parse(name).unwrap())
            .await
            .unwrap()
            .len()
    }

    async fn audit(&self, action: &str) -> Vec<AuditEvent> {
        self.store
            .list_audit(None, 200)
            .await
            .unwrap()
            .rows
            .into_iter()
            .map(Result::unwrap)
            .filter(|e| e.action == action)
            .collect()
    }
}

#[tokio::test]
async fn setup_creates_admin_and_marked_enrollment() {
    let f = fixture();
    let (b, _) = f.generated_token().await;
    let out = f
        .setup
        .setup(&b, "root", Some("Root Admin"), &ctx())
        .await
        .unwrap();
    assert_eq!(out.user.username.as_ref().unwrap().as_str(), "root");
    assert_eq!(out.user.role, Some(Role::Admin));
    assert_eq!(out.user.status, UserStatus::Active);
    assert_eq!(out.user.display_name.as_deref(), Some("Root Admin"));
    assert_eq!(out.user.email, None);
    assert!(out.enrollment.token.expose_secret().starts_with("mue_"));
    assert_eq!(out.enrollment.expires_at, TimestampMs(T0 + 24 * 3_600_000));
    // The link is marked: finishing it retires the calling bootstrap credential.
    let rows = f.enrollments(out.user.id).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].retires, Some(credential_of(&b)));
    // Audited as setup, by the bootstrap actor.
    let created = f.audit("user.created").await;
    assert_eq!(created.len(), 1);
    assert_eq!(created[0].actor.as_str(), "bootstrap-admin");
    assert_eq!(created[0].details["role"], "admin");
    assert_eq!(created[0].details["via"], "setup");
    let enrolled = f.audit("enrollment.created").await;
    assert_eq!(enrolled.len(), 1);
    assert_eq!(
        enrolled[0].details["retires"],
        credential_of(&b).to_string()
    );
    // The link enrolls the new administrator.
    let start = f
        .auth
        .start_enrollment(out.enrollment.token.expose_secret(), Instant::now())
        .await
        .unwrap();
    assert_eq!(start.username.unwrap().as_str(), "root");
    assert_eq!(start.display_name.as_deref(), Some("Root Admin"));
}

#[tokio::test]
async fn finishing_setup_enrollment_revokes_exactly_the_calling_bootstrap() {
    let f = fixture();
    let (caller, caller_secret) = f.generated_token().await;
    // A user-defined file token kept for automation stays live.
    let kept = f.file_token().await;
    let out = f.setup(&caller, "root").await.unwrap();
    let session = f
        .enroll(out.enrollment.token.expose_secret())
        .await
        .unwrap();
    assert_eq!(session.principal.user().unwrap().user_id, out.user.id);
    assert!(f.revoked(credential_of(&caller)).await);
    assert!(!f.revoked(credential_of(&kept)).await);
    assert!(matches!(
        f.auth.authenticate_bearer(&caller_secret).await,
        Err(AppError::Unauthenticated)
    ));
    assert_eq!(f.auth.authenticate_bearer(FILE_SECRET).await.unwrap(), kept);
    // The revocation is audited, by the new administrator, as part of setup.
    let revoked = f.audit("token.revoked").await;
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0].target_id, credential_of(&caller).to_string());
    assert_eq!(revoked[0].details["kind"], "bootstrap");
    assert_eq!(revoked[0].details["via"], "setup");
    assert_eq!(
        revoked[0].actor,
        PrincipalId::for_user(out.user.id),
        "the new administrator finished setup"
    );
    // The link is consumed and setup is over.
    assert!(f.enrollments(out.user.id).await.is_empty());
    assert!(!f.auth.setup_required().await.unwrap());
}

#[tokio::test]
async fn headless_created_admin_enrollment_revokes_nothing() {
    let f = fixture();
    let (b, secret) = f.generated_token().await;
    let (tf, link) = f.headless(&b, "terraform", Role::Admin).await;
    assert_eq!(f.enrollments(tf).await[0].retires, None);
    f.enroll(&link).await.unwrap();
    assert!(!f.revoked(credential_of(&b)).await);
    assert_eq!(f.auth.authenticate_bearer(&secret).await.unwrap(), b);
    assert!(f.audit("token.revoked").await.is_empty());
}

#[tokio::test]
async fn setup_reissues_for_same_username_without_passkey() {
    let f = fixture();
    let (b, _) = f.generated_token().await;
    let first = f.setup(&b, "root").await.unwrap();
    let second = f.setup(&b, "root").await.unwrap();
    assert_eq!(second.user.id, first.user.id, "the same administrator");
    assert_eq!(f.named("root").await, 1);
    let (old, new) = (
        first.enrollment.token.expose_secret(),
        second.enrollment.token.expose_secret(),
    );
    assert_ne!(old, new);
    assert!(matches!(
        f.auth.start_enrollment(old, Instant::now()).await,
        Err(AppError::EnrollmentInvalid)
    ));
    assert!(f.link_works(new).await);
    // One live link, still retiring the caller.
    let rows = f.enrollments(first.user.id).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].retires, Some(credential_of(&b)));
    // Finishing the fresh link completes setup.
    f.enroll(new).await.unwrap();
    assert!(f.revoked(credential_of(&b)).await);
}

#[tokio::test]
async fn resuming_with_another_bootstrap_token_retires_that_token() {
    let f = fixture();
    // The generated token starts setup; the operator's file token resumes it.
    let (first_caller, first_secret) = f.generated_token().await;
    let resumer = f.file_token().await;
    let first = f.setup(&first_caller, "root").await.unwrap();
    let second = f.setup(&resumer, "root").await.unwrap();
    assert_eq!(second.user.id, first.user.id, "the same administrator");
    assert_eq!(f.named("root").await, 1);
    assert!(
        !f.link_works(first.enrollment.token.expose_secret()).await,
        "the first link was replaced"
    );
    // The one live link retires the credential of the call that issued it.
    let rows = f.enrollments(first.user.id).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].retires, Some(credential_of(&resumer)));
    f.enroll(second.enrollment.token.expose_secret())
        .await
        .unwrap();
    assert!(f.revoked(credential_of(&resumer)).await);
    assert!(matches!(
        f.auth.authenticate_bearer(FILE_SECRET).await,
        Err(AppError::Unauthenticated)
    ));
    // The token that started setup is not the caller of the finished link: it stays live.
    assert!(!f.revoked(credential_of(&first_caller)).await);
    assert_eq!(
        f.auth.authenticate_bearer(&first_secret).await.unwrap(),
        first_caller
    );
    let revoked = f.audit("token.revoked").await;
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0].target_id, credential_of(&resumer).to_string());
}

#[tokio::test]
async fn concurrent_setup_same_username_leaves_one_link() {
    let f = fixture();
    let (b, _) = f.generated_token().await;
    let (one, two) = tokio::join!(f.setup(&b, "root"), f.setup(&b, "root"));
    let (one, two) = (one.unwrap(), two.unwrap());
    assert_eq!(one.user.id, two.user.id, "one administrator");
    assert_eq!(f.named("root").await, 1);
    assert_eq!(f.enrollments(one.user.id).await.len(), 1, "one link");
    let mut working = 0;
    for out in [&one, &two] {
        if f.link_works(out.enrollment.token.expose_secret()).await {
            working += 1;
        }
    }
    assert_eq!(working, 1, "exactly one of the two links works");
}

#[tokio::test]
async fn setup_refuses_when_any_passkey_exists() {
    let f = fixture();
    let (b, _) = f.generated_token().await;
    // A viewer, not an administrator, registers a passkey.
    let (_, link) = f.headless(&b, "watcher", Role::Viewer).await;
    f.enroll(&link).await.unwrap();
    assert!(matches!(
        f.setup(&b, "root").await,
        Err(AppError::Conflict {
            code: "setup-complete"
        })
    ));
    assert_eq!(f.named("root").await, 0, "nothing was created");
}

#[tokio::test]
async fn setup_refuses_username_owned_by_non_setup_user() {
    let f = fixture();
    let (b, _) = f.generated_token().await;
    // A passkey-less administrator and a viewer made through POST /users.
    f.headless(&b, "ops", Role::Admin).await;
    f.headless(&b, "watcher", Role::Viewer).await;
    for name in ["ops", "watcher"] {
        assert!(
            matches!(
                f.setup(&b, name).await,
                Err(AppError::Conflict {
                    code: "username-taken"
                })
            ),
            "{name}"
        );
    }
    // A user setup created but that is no longer an administrator is someone else too.
    let root = f.setup(&b, "root").await.unwrap();
    f.users
        .update_user(
            &b,
            root.user.id,
            UserPatch {
                role: Some(Role::Viewer),
                ..UserPatch::default()
            },
            &ctx(),
        )
        .await
        .unwrap();
    assert!(matches!(
        f.setup(&b, "root").await,
        Err(AppError::Conflict {
            code: "username-taken"
        })
    ));
    // Nothing was re-issued for any of them.
    assert_eq!(f.named("ops").await, 1);
    assert_eq!(f.enrollments(root.user.id).await.len(), 1);
    assert!(f.link_works(root.enrollment.token.expose_secret()).await);
}

#[tokio::test]
async fn new_username_allowed_beside_passkeyless_headless_admin() {
    let f = fixture();
    let (b, _) = f.generated_token().await;
    let (tf, tf_link) = f.headless(&b, "terraform", Role::Admin).await;
    let root = f.setup(&b, "root").await.unwrap();
    assert_ne!(root.user.id, tf);
    assert_eq!(root.user.role, Some(Role::Admin));
    assert_eq!(
        f.enrollments(root.user.id).await[0].retires,
        Some(credential_of(&b))
    );
    // The headless administrator's link is untouched.
    assert_eq!(f.enrollments(tf).await.len(), 1);
    assert!(f.link_works(&tf_link).await);
}

#[tokio::test]
async fn setup_required_means_no_passkey() {
    let f = fixture();
    let (b, _) = f.generated_token().await;
    assert!(f.auth.setup_required().await.unwrap(), "nothing yet");
    // Users without a passkey keep setup open, administrators or not.
    let (_, admin_link) = f.headless(&b, "terraform", Role::Admin).await;
    let (viewer, viewer_link) = f.headless(&b, "watcher", Role::Viewer).await;
    assert!(f.auth.setup_required().await.unwrap(), "users, no passkey");
    // Any passkey closes it, whatever its owner's role.
    f.enroll(&viewer_link).await.unwrap();
    assert!(
        !f.auth.setup_required().await.unwrap(),
        "a viewer's passkey"
    );
    // Without passkeys again, it is open again.
    for p in f.store.passkeys_for_user(viewer).await.unwrap() {
        f.store
            .apply(&[AuthWrite::DeletePasskey(p.unwrap().passkey_id)])
            .await
            .unwrap();
    }
    assert!(f.auth.setup_required().await.unwrap(), "passkey removed");
    f.enroll(&admin_link).await.unwrap();
    assert!(
        !f.auth.setup_required().await.unwrap(),
        "an admin's passkey"
    );
}

#[tokio::test]
async fn setup_reissues_after_first_link_expired() {
    let f = fixture();
    let (b, _) = f.generated_token().await;
    let first = f.setup(&b, "root").await.unwrap();
    // The link expires and compaction deletes it, with its mark.
    f.clock.advance(Duration::from_secs(49 * 3600));
    let report = f.compactor.run_once(1000).await.unwrap();
    assert!(report.expired_credentials >= 1, "{report:?}");
    assert!(f.enrollments(first.user.id).await.is_empty());
    // The user still records that setup created it, so setup resumes.
    let second = f.setup(&b, "root").await.unwrap();
    assert_eq!(second.user.id, first.user.id);
    assert_eq!(f.named("root").await, 1);
    assert_eq!(
        f.enrollments(first.user.id).await[0].retires,
        Some(credential_of(&b))
    );
    f.enroll(second.enrollment.token.expose_secret())
        .await
        .unwrap();
    assert!(f.revoked(credential_of(&b)).await);
}

#[tokio::test]
async fn setup_requires_the_bootstrap_principal() {
    let f = fixture();
    let cluster = Principal::Token(TokenPrincipal {
        credential_id: CredentialId::from_uuid(Uuid::now_v7()),
        name: "automation".into(),
        permissions: PermissionSet::all(),
    });
    assert!(matches!(
        f.setup(&Principal::Anonymous, "root").await,
        Err(AppError::Unauthenticated)
    ));
    for other in [cluster, Principal::Cli] {
        assert!(
            matches!(
                f.setup(&other, "root").await,
                Err(AppError::BootstrapRequired)
            ),
            "{other:?}"
        );
    }
    // A signed-in administrator is not the bootstrap token either.
    let (b, _) = f.generated_token().await;
    let root = f.setup(&b, "root").await.unwrap();
    let session = f
        .enroll(root.enrollment.token.expose_secret())
        .await
        .unwrap();
    assert!(matches!(
        f.setup(&session.principal, "other").await,
        Err(AppError::BootstrapRequired)
    ));
    assert_eq!(f.named("other").await, 0);
}

#[tokio::test]
async fn setup_validates_username_and_display_name() {
    let f = fixture();
    let (b, _) = f.generated_token().await;
    assert!(matches!(
        f.setup(&b, "No Spaces").await,
        Err(AppError::InvalidInput {
            field: "username",
            ..
        })
    ));
    assert!(matches!(
        f.setup.setup(&b, "root", Some(""), &ctx()).await,
        Err(AppError::InvalidInput {
            field: "display_name",
            ..
        })
    ));
    assert_eq!(f.named("root").await, 0);
}
