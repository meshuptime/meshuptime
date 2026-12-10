#![allow(clippy::unwrap_used, clippy::expect_used)]
//! User administration, admin token listing, the audit log and auth compaction.

use meshuptime_application::{
    AppError, AuditContext, AuthCompactor, AuthCore, AuthDeps, AuthService, AuthSettings, Clock,
    NewToken, NewUser, Principal, RequestContext, UserPatch, UserService,
};
use meshuptime_auth::passkey::{PasskeyRp, PasskeySettings};
use meshuptime_domain::auth::{Profile, Role, Scope, UserStatus};
use meshuptime_domain::ids::{CredentialId, NodeId, UserId};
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
        compactor: AuthCompactor::new(core),
    }
}

/// The principal of some stored bootstrap credential.
fn bootstrap() -> Principal {
    Principal::Bootstrap {
        credential_id: CredentialId::from_uuid(Uuid::from_u128(0xB0)),
    }
}

fn ctx() -> AuditContext {
    AuditContext {
        request_id: Some("req-u".into()),
    }
}

fn rctx(principal: &Principal, key: Option<&str>) -> RequestContext {
    RequestContext {
        principal: principal.actor_id(),
        node_id: node(),
        idempotency_key: key.map(str::to_string),
        method: "POST",
        route: "/api/v1/users",
    }
}

fn new_user(name: &str, role: Role) -> NewUser {
    NewUser {
        username: name.into(),
        role,
        profile: Profile {
            display_name: Some(format!("{name} display")),
            email: Some(format!("{}@example.com", name.replace('@', "."))),
        },
    }
}

impl Fixture {
    /// Creates a user as bootstrap and signs them in with a fresh passkey.
    async fn member(&self, name: &str, role: Role) -> (UserId, Principal, VirtualAuthenticator) {
        let created = self
            .users
            .create_user(
                &bootstrap(),
                new_user(name, role),
                &rctx(&bootstrap(), None),
                &ctx(),
            )
            .await
            .unwrap();
        let token = created.enrollment.unwrap().token;
        let start = self
            .auth
            .start_enrollment(token.expose_secret(), Instant::now())
            .await
            .unwrap();
        let mut va = VirtualAuthenticator::new();
        let response = va.register(&start.options, ORIGIN).unwrap();
        let session = self
            .auth
            .finish_enrollment(&start.ceremony_id, &response, "key", &ctx(), Instant::now())
            .await
            .unwrap();
        (created.user.id, session.principal, va)
    }

    async fn audit_actions(&self) -> Vec<String> {
        self.store
            .list_audit(None, 200)
            .await
            .unwrap()
            .rows
            .into_iter()
            .map(|r| r.unwrap().action)
            .collect()
    }
}

#[tokio::test]
async fn admin_creates_user_with_enrollment_and_audit() {
    let f = fixture();
    let created = f
        .users
        .create_user(
            &bootstrap(),
            new_user("ada", Role::Editor),
            &rctx(&bootstrap(), None),
            &ctx(),
        )
        .await
        .unwrap();
    assert!(created.created);
    assert_eq!(created.user.username.as_ref().unwrap().as_str(), "ada");
    assert_eq!(created.user.role, Some(Role::Editor));
    assert_eq!(created.user.status, UserStatus::Active);
    assert_eq!(created.user.email.as_deref(), Some("ada@example.com"));
    let enrollment = created.enrollment.unwrap();
    assert!(enrollment.token.expose_secret().starts_with("mue_"));
    assert_eq!(enrollment.expires_at, TimestampMs(T0 + 24 * 3_600_000));
    let mut actions = f.audit_actions().await;
    actions.sort();
    assert_eq!(actions, vec!["enrollment.created", "user.created"]);
    // The enrollment works.
    let start = f
        .auth
        .start_enrollment(enrollment.token.expose_secret(), Instant::now())
        .await
        .unwrap();
    assert_eq!(start.username.unwrap().as_str(), "ada");
}

#[tokio::test]
async fn username_taken_conflict_ignores_deleted_users() {
    let f = fixture();
    let b = bootstrap();
    let first = f
        .users
        .create_user(&b, new_user("ada", Role::Viewer), &rctx(&b, None), &ctx())
        .await
        .unwrap();
    assert!(matches!(
        f.users
            .create_user(&b, new_user("ADA", Role::Viewer), &rctx(&b, None), &ctx())
            .await,
        Err(AppError::Conflict {
            code: "username-taken"
        })
    ));
    f.users
        .delete_user(&b, first.user.id, &ctx())
        .await
        .unwrap();
    let again = f
        .users
        .create_user(&b, new_user("ada", Role::Viewer), &rctx(&b, None), &ctx())
        .await
        .unwrap();
    assert_ne!(
        again.user.id, first.user.id,
        "a deleted user's name can be reused"
    );
}

#[tokio::test]
async fn invalid_user_input_names_the_field() {
    let f = fixture();
    let b = bootstrap();
    let mut bad = new_user("ab", Role::Viewer);
    assert!(matches!(
        f.users
            .create_user(&b, bad.clone(), &rctx(&b, None), &ctx())
            .await,
        Err(AppError::InvalidInput {
            field: "username",
            ..
        })
    ));
    bad.username = "abc".into();
    bad.profile.email = Some("nope".into());
    assert!(matches!(
        f.users.create_user(&b, bad, &rctx(&b, None), &ctx()).await,
        Err(AppError::InvalidInput { field: "email", .. })
    ));
}

#[tokio::test]
async fn keyed_create_replays_without_new_enrollment() {
    let f = fixture();
    let b = bootstrap();
    let first = f
        .users
        .create_user(
            &b,
            new_user("ada", Role::Editor),
            &rctx(&b, Some("k1")),
            &ctx(),
        )
        .await
        .unwrap();
    let replay = f
        .users
        .create_user(
            &b,
            new_user("ada", Role::Editor),
            &rctx(&b, Some("k1")),
            &ctx(),
        )
        .await
        .unwrap();
    assert!(!replay.created);
    assert!(replay.enrollment.is_none());
    assert_eq!(replay.user.id, first.user.id);
    assert!(matches!(
        f.users
            .create_user(
                &b,
                new_user("bob", Role::Editor),
                &rctx(&b, Some("k1")),
                &ctx()
            )
            .await,
        Err(AppError::IdempotencyKeyReused)
    ));
}

#[tokio::test]
async fn viewer_cannot_manage_users() {
    let f = fixture();
    let (_, viewer, _) = f.member("vic", Role::Viewer).await;
    assert!(matches!(
        f.users
            .create_user(
                &viewer,
                new_user("x1x", Role::Viewer),
                &rctx(&viewer, None),
                &ctx()
            )
            .await,
        Err(AppError::Forbidden {
            scope: Scope::UsersWrite
        })
    ));
    assert!(matches!(
        f.users.list_users(&viewer, None, 50, false).await,
        Err(AppError::Forbidden {
            scope: Scope::UsersRead
        })
    ));
    assert!(matches!(
        f.users.list_audit(&viewer, None, 50).await,
        Err(AppError::Forbidden {
            scope: Scope::AuditRead
        })
    ));
    assert!(matches!(
        f.users.admin_list_tokens(&viewer, None, None, 50).await,
        Err(AppError::Forbidden {
            scope: Scope::TokensRead
        })
    ));
}

async fn admin_token(f: &Fixture, admin: &Principal) -> Principal {
    let (_, secret) = f
        .auth
        .create_token(
            admin.user().unwrap(),
            NewToken {
                name: "ops".into(),
                scopes: vec![Scope::UsersRead, Scope::UsersWrite],
                expires_in_days: None,
            },
            &ctx(),
        )
        .await
        .unwrap();
    f.auth
        .authenticate_bearer(secret.expose_secret())
        .await
        .unwrap()
}

#[tokio::test]
async fn api_token_cannot_create_users_or_enrollments() {
    let f = fixture();
    let (_, admin, _) = f.member("adm", Role::Admin).await;
    let token = admin_token(&f, &admin).await;
    assert!(matches!(
        f.users
            .create_user(
                &token,
                new_user("eve", Role::Admin),
                &rctx(&token, None),
                &ctx()
            )
            .await,
        Err(AppError::SessionRequired)
    ));
    let (ada, _, _) = f.member("ada", Role::Viewer).await;
    assert!(matches!(
        f.users.issue_enrollment(&token, ada, &ctx()).await,
        Err(AppError::SessionRequired)
    ));
}

#[tokio::test]
async fn admin_token_with_users_write_can_disable_users() {
    let f = fixture();
    let (_, admin, _) = f.member("adm", Role::Admin).await;
    let token = admin_token(&f, &admin).await;
    let (ada, _, _) = f.member("ada", Role::Viewer).await;
    let view = f
        .users
        .update_user(
            &token,
            ada,
            UserPatch {
                status: Some(UserStatus::Disabled),
                ..UserPatch::default()
            },
            &ctx(),
        )
        .await
        .unwrap();
    assert_eq!(view.status, UserStatus::Disabled);
}

#[tokio::test]
async fn role_change_and_disable_apply_immediately_locally() {
    let f = fixture();
    let (ada, _, _) = f.member("ada", Role::Editor).await;
    let b = bootstrap();
    let view = f
        .users
        .update_user(
            &b,
            ada,
            UserPatch {
                role: Some(Role::Viewer),
                ..UserPatch::default()
            },
            &ctx(),
        )
        .await
        .unwrap();
    assert_eq!(view.role, Some(Role::Viewer));
    assert_eq!(f.users.get_user(&b, ada).await.unwrap(), view);
    let view = f
        .users
        .update_user(
            &b,
            ada,
            UserPatch {
                profile: Some(Profile {
                    display_name: Some("Ada L".into()),
                    email: None,
                }),
                ..UserPatch::default()
            },
            &ctx(),
        )
        .await
        .unwrap();
    assert_eq!(view.display_name.as_deref(), Some("Ada L"));
    assert_eq!(view.email, None);
    assert!(matches!(
        f.users
            .update_user(
                &b,
                ada,
                UserPatch {
                    status: Some(UserStatus::Deleted),
                    ..UserPatch::default()
                },
                &ctx()
            )
            .await,
        Err(AppError::InvalidInput {
            field: "status",
            ..
        })
    ));
}

#[tokio::test]
async fn last_admin_cannot_be_demoted_disabled_or_deleted() {
    let f = fixture();
    let (adm, admin, _) = f.member("adm", Role::Admin).await;
    for patch in [
        UserPatch {
            role: Some(Role::Editor),
            ..UserPatch::default()
        },
        UserPatch {
            status: Some(UserStatus::Disabled),
            ..UserPatch::default()
        },
    ] {
        assert!(matches!(
            f.users.update_user(&admin, adm, patch, &ctx()).await,
            Err(AppError::Conflict { code: "last-admin" })
        ));
    }
    assert!(matches!(
        f.users.delete_user(&admin, adm, &ctx()).await,
        Err(AppError::Conflict { code: "last-admin" })
    ));
    let (_, _, _) = f.member("adm2", Role::Admin).await;
    f.users
        .update_user(
            &admin,
            adm,
            UserPatch {
                role: Some(Role::Editor),
                ..UserPatch::default()
            },
            &ctx(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn delete_is_terminal_and_removes_credentials_and_passkeys() {
    let f = fixture();
    let (ada, ada_session, mut va) = f.member("ada", Role::Editor).await;
    let (_, secret) = f
        .auth
        .create_token(
            ada_session.user().unwrap(),
            NewToken {
                name: "t".into(),
                scopes: vec![Scope::MonitorsRead],
                expires_in_days: None,
            },
            &ctx(),
        )
        .await
        .unwrap();
    let b = bootstrap();
    f.users.delete_user(&b, ada, &ctx()).await.unwrap();
    assert!(matches!(
        f.users
            .update_user(
                &b,
                ada,
                UserPatch {
                    role: Some(Role::Viewer),
                    ..UserPatch::default()
                },
                &ctx()
            )
            .await,
        Err(AppError::UserDeleted)
    ));
    assert!(matches!(
        f.auth.authenticate_bearer(secret.expose_secret()).await,
        Err(AppError::Unauthenticated)
    ));
    assert!(f.auth.list_passkeys(ada).await.unwrap().is_empty());
    assert!(
        f.store
            .credentials_for_user(ada, meshuptime_domain::auth::CredentialKind::ApiToken)
            .await
            .unwrap()
            .is_empty()
    );
    let start = f.auth.start_login(Instant::now()).unwrap();
    let assertion = va.authenticate(&start.options, ORIGIN).unwrap();
    assert!(matches!(
        f.auth
            .finish_login(&start.ceremony_id, &assertion, &ctx(), Instant::now())
            .await,
        Err(AppError::SignInFailed)
    ));
    f.users.delete_user(&b, ada, &ctx()).await.unwrap();
}

#[tokio::test]
async fn delete_erases_personal_data() {
    let f = fixture();
    let (ada, _, _) = f.member("ada@example.com", Role::Editor).await;
    let b = bootstrap();
    f.users
        .update_user(
            &b,
            ada,
            UserPatch {
                profile: Some(Profile {
                    display_name: Some("Ada Lovelace".into()),
                    email: Some("ada@example.com".into()),
                }),
                ..UserPatch::default()
            },
            &ctx(),
        )
        .await
        .unwrap();
    f.users.delete_user(&b, ada, &ctx()).await.unwrap();
    let identity = f.store.get_user(ada).await.unwrap().unwrap().unwrap();
    assert_eq!(identity.username, None);
    let events = f.store.user_events(&[ada]).await.unwrap();
    for e in &events {
        let e = e.as_ref().unwrap();
        assert!(
            !matches!(e.change, meshuptime_domain::auth::UserChange::Profile(_)),
            "profile events are erased: {e:?}"
        );
    }
    let view = f.users.get_user(&b, ada).await.unwrap();
    assert_eq!(view.status, UserStatus::Deleted);
    assert_eq!(
        (view.username, view.display_name, view.email),
        (None, None, None)
    );
    for row in f.store.list_audit(None, 200).await.unwrap().rows {
        let text = format!("{:?}", row.unwrap().details);
        for pii in [
            "ada@example.com",
            "Ada Lovelace",
            "ada@example.com display",
            "ada.example.com",
        ] {
            assert!(
                !text.contains(pii),
                "audit details carry no personal data: {text}"
            );
        }
    }
}

#[tokio::test]
async fn re_enable_does_not_restore_old_credentials() {
    let f = fixture();
    let (ada, ada_session, _) = f.member("ada", Role::Editor).await;
    let (_, secret) = f
        .auth
        .create_token(
            ada_session.user().unwrap(),
            NewToken {
                name: "t".into(),
                scopes: vec![Scope::MonitorsRead],
                expires_in_days: None,
            },
            &ctx(),
        )
        .await
        .unwrap();
    let b = bootstrap();
    f.clock.advance(Duration::from_millis(10));
    f.users
        .update_user(
            &b,
            ada,
            UserPatch {
                status: Some(UserStatus::Disabled),
                ..UserPatch::default()
            },
            &ctx(),
        )
        .await
        .unwrap();
    f.clock.advance(Duration::from_millis(10));
    f.users
        .update_user(
            &b,
            ada,
            UserPatch {
                status: Some(UserStatus::Active),
                ..UserPatch::default()
            },
            &ctx(),
        )
        .await
        .unwrap();
    assert!(matches!(
        f.auth.authenticate_bearer(secret.expose_secret()).await,
        Err(AppError::Unauthenticated)
    ));
}

#[tokio::test]
async fn stale_session_needs_reauthentication_for_role_change() {
    let f = fixture();
    let (_, admin, _) = f.member("adm", Role::Admin).await;
    let (ada, _, _) = f.member("ada", Role::Editor).await;
    f.clock.advance(Duration::from_secs(16 * 60));
    assert!(matches!(
        f.users
            .update_user(
                &admin,
                ada,
                UserPatch {
                    role: Some(Role::Viewer),
                    ..UserPatch::default()
                },
                &ctx()
            )
            .await,
        Err(AppError::ReauthenticationRequired)
    ));
    // Profile edits are not sensitive.
    f.users
        .update_user(
            &admin,
            ada,
            UserPatch {
                profile: Some(Profile::default()),
                ..UserPatch::default()
            },
            &ctx(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn new_enrollment_replaces_older_unconsumed_tokens() {
    let f = fixture();
    let b = bootstrap();
    let created = f
        .users
        .create_user(&b, new_user("ada", Role::Editor), &rctx(&b, None), &ctx())
        .await
        .unwrap();
    let old = created.enrollment.unwrap().token;
    let new = f
        .users
        .issue_enrollment(&b, created.user.id, &ctx())
        .await
        .unwrap();
    assert!(matches!(
        f.auth
            .start_enrollment(old.expose_secret(), Instant::now())
            .await,
        Err(AppError::EnrollmentInvalid)
    ));
    assert!(
        f.auth
            .start_enrollment(new.token.expose_secret(), Instant::now())
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn list_users_pages_and_hides_deleted() {
    let f = fixture();
    let b = bootstrap();
    let mut ids = Vec::new();
    for n in ["aaa", "bbb", "ccc", "ddd"] {
        ids.push(
            f.users
                .create_user(&b, new_user(n, Role::Viewer), &rctx(&b, None), &ctx())
                .await
                .unwrap()
                .user
                .id,
        );
    }
    f.users.delete_user(&b, ids[1], &ctx()).await.unwrap();
    let (page, next) = f.users.list_users(&b, None, 2, false).await.unwrap();
    let (rest, last) = f
        .users
        .list_users(&b, next.clone(), 2, false)
        .await
        .unwrap();
    assert!(next.is_some());
    let mut seen: Vec<UserId> = page.iter().chain(&rest).map(|u| u.id).collect();
    if let Some(cursor) = last {
        let (tail, _) = f
            .users
            .list_users(&b, Some(cursor), 2, false)
            .await
            .unwrap();
        seen.extend(tail.iter().map(|u| u.id));
    }
    assert_eq!(seen, vec![ids[0], ids[2], ids[3]]);
    let (all, _) = f.users.list_users(&b, None, 10, true).await.unwrap();
    assert_eq!(all.len(), 4);
}

#[tokio::test]
async fn audit_lists_newest_first_and_requires_audit_read() {
    let f = fixture();
    let b = bootstrap();
    for n in ["aaa", "bbb", "ccc"] {
        f.clock.advance(Duration::from_millis(5));
        f.users
            .create_user(&b, new_user(n, Role::Viewer), &rctx(&b, None), &ctx())
            .await
            .unwrap();
    }
    let (page, next) = f.users.list_audit(&b, None, 4).await.unwrap();
    assert_eq!(page.len(), 4);
    assert!(
        page.windows(2)
            .all(|w| w[0].occurred_at >= w[1].occurred_at)
    );
    let (rest, _) = f.users.list_audit(&b, next, 4).await.unwrap();
    assert_eq!(rest.len(), 2);
}

#[tokio::test]
async fn admin_lists_and_revokes_anyones_tokens() {
    let f = fixture();
    let (ada, ada_session, _) = f.member("ada", Role::Editor).await;
    let (view, secret) = f
        .auth
        .create_token(
            ada_session.user().unwrap(),
            NewToken {
                name: "ci".into(),
                scopes: vec![Scope::MonitorsRead],
                expires_in_days: Some(7),
            },
            &ctx(),
        )
        .await
        .unwrap();
    let b = bootstrap();
    let (tokens, _) = f.users.admin_list_tokens(&b, None, None, 50).await.unwrap();
    assert_eq!(tokens.len(), 1);
    assert_eq!(tokens[0].user_id, Some(ada));
    let (_, viewer, _) = f.member("vic", Role::Viewer).await;
    assert!(matches!(
        f.auth.revoke_token(&viewer, None, view.id, &ctx()).await,
        Err(AppError::Forbidden {
            scope: Scope::TokensWrite
        })
    ));
    f.auth
        .revoke_token(&b, None, view.id, &ctx())
        .await
        .unwrap();
    assert!(
        f.auth
            .authenticate_bearer(secret.expose_secret())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn compaction_removes_expired_credentials_deleted_users_rows_and_old_audit() {
    let f = fixture();
    let b = bootstrap();
    let ada = f
        .users
        .create_user(&b, new_user("ada", Role::Viewer), &rctx(&b, None), &ctx())
        .await
        .unwrap()
        .user
        .id;
    let (bob, _, _) = f.member("bob", Role::Viewer).await;
    f.users.delete_user(&b, bob, &ctx()).await.unwrap();
    // A straggler written concurrently on another node after the delete.
    let straggler = meshuptime_domain::auth::UserEvent {
        event_id: meshuptime_domain::ids::UserEventId::from_uuid(Uuid::now_v7()),
        user_id: bob,
        clock: meshuptime_domain::time::RevisionClock(T0 + 10_000_000),
        change: meshuptime_domain::auth::UserChange::Profile(Profile {
            display_name: Some("Bob".into()),
            email: None,
        }),
        author: meshuptime_domain::monitor::Author {
            node_id: node(),
            principal: meshuptime_domain::ids::PrincipalId::bootstrap(),
        },
        created_at: TimestampMs(T0),
    };
    f.store
        .apply(&[AuthWrite::InsertUserEvent(straggler)])
        .await
        .unwrap();
    // ada's enrollment (24 h) expires; audit ages past 90 days.
    f.clock.advance(Duration::from_secs(91 * 24 * 3600));
    let report = f.compactor.run_once(1000).await.unwrap();
    assert!(report.expired_credentials >= 1, "{report:?}");
    assert!(report.deleted_user_rows >= 1, "{report:?}");
    assert!(report.audit_events >= 1, "{report:?}");
    assert!(
        f.store
            .credentials_for_user(ada, meshuptime_domain::auth::CredentialKind::Enrollment)
            .await
            .unwrap()
            .is_empty()
    );
    let left: Vec<_> = f
        .store
        .user_events(&[bob])
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.unwrap().change)
        .collect();
    assert!(
        left.iter()
            .all(|c| !matches!(c, meshuptime_domain::auth::UserChange::Profile(_))),
        "{left:?}"
    );
    assert!(f.store.list_audit(None, 100).await.unwrap().rows.is_empty());
    let again = f.compactor.run_once(1000).await.unwrap();
    assert_eq!((again.expired_credentials, again.audit_events), (0, 0));
}

#[tokio::test]
async fn concurrent_role_and_status_edits_converge() {
    // Node A demotes ada while node B disables her; each store sees both edits, in opposite
    // orders. Both must reduce to the same user.
    let a = fixture();
    let b_store = Arc::new(MemoryStore::new());
    let b = bootstrap();
    let ada = a
        .users
        .create_user(&b, new_user("ada", Role::Editor), &rctx(&b, None), &ctx())
        .await
        .unwrap()
        .user
        .id;
    let base: Vec<AuthWrite> = {
        let identity = a.store.get_user(ada).await.unwrap().unwrap().unwrap();
        let mut w = vec![AuthWrite::InsertUser(identity)];
        w.extend(
            a.store
                .user_events(&[ada])
                .await
                .unwrap()
                .into_iter()
                .map(|e| AuthWrite::InsertUserEvent(e.unwrap())),
        );
        w
    };
    b_store.apply(&base).await.unwrap();
    let before: Vec<_> = a.store.user_events(&[ada]).await.unwrap();
    a.users
        .update_user(
            &b,
            ada,
            UserPatch {
                role: Some(Role::Viewer),
                ..UserPatch::default()
            },
            &ctx(),
        )
        .await
        .unwrap();
    let demote: Vec<AuthWrite> = a
        .store
        .user_events(&[ada])
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.unwrap())
        .filter(|e| {
            !before
                .iter()
                .any(|x| x.as_ref().unwrap().event_id == e.event_id)
        })
        .map(AuthWrite::InsertUserEvent)
        .collect();
    let b_core = Arc::new(AuthCore::new(AuthDeps {
        users: b_store.clone(),
        audit: b_store.clone(),
        clock: a.clock.clone(),
        node_id: NodeId::from_uuid(Uuid::from_u128(0xB)),
        settings: AuthSettings::default(),
        passkeys: None,
    }));
    let b_users = UserService::new(b_core);
    b_users
        .update_user(
            &b,
            ada,
            UserPatch {
                status: Some(UserStatus::Disabled),
                ..UserPatch::default()
            },
            &ctx(),
        )
        .await
        .unwrap();
    let disable: Vec<AuthWrite> = b_store
        .user_events(&[ada])
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.unwrap())
        .filter(|e| {
            !before
                .iter()
                .any(|x| x.as_ref().unwrap().event_id == e.event_id)
        })
        .map(AuthWrite::InsertUserEvent)
        .collect();
    a.store.apply(&disable).await.unwrap();
    b_store.apply(&demote).await.unwrap();
    let on_a = a.users.get_user(&b, ada).await.unwrap();
    let on_b = b_users.get_user(&b, ada).await.unwrap();
    assert_eq!(on_a, on_b);
    assert_eq!(on_a.role, Some(Role::Viewer));
    assert_eq!(on_a.status, UserStatus::Disabled);
}

#[tokio::test]
async fn profile_fields_change_independently() {
    let f = fixture();
    let (ada, _, _) = f.member("ada", Role::Editor).await;
    let b = bootstrap();
    let patch = |display_name: Option<Option<&str>>, email: Option<Option<&str>>| UserPatch {
        display_name: display_name.map(|d| d.map(str::to_string)),
        email: email.map(|e| e.map(str::to_string)),
        ..UserPatch::default()
    };
    let v = f
        .users
        .update_user(
            &b,
            ada,
            patch(Some(Some("Ada")), Some(Some("ada@example.com"))),
            &ctx(),
        )
        .await
        .unwrap();
    assert_eq!(
        (v.display_name.as_deref(), v.email.as_deref()),
        (Some("Ada"), Some("ada@example.com"))
    );

    // Only the display name: the email stays.
    let v = f
        .users
        .update_user(&b, ada, patch(Some(Some("Ada L.")), None), &ctx())
        .await
        .unwrap();
    assert_eq!(
        (v.display_name.as_deref(), v.email.as_deref()),
        (Some("Ada L."), Some("ada@example.com"))
    );

    // Clearing the email leaves the display name.
    let v = f
        .users
        .update_user(&b, ada, patch(None, Some(None)), &ctx())
        .await
        .unwrap();
    assert_eq!((v.display_name.as_deref(), v.email), (Some("Ada L."), None));

    // A field edit is validated after merging, against its own field.
    let err = f
        .users
        .update_user(&b, ada, patch(None, Some(Some("not an email"))), &ctx())
        .await
        .unwrap_err();
    assert!(
        matches!(err, AppError::InvalidInput { field: "email", .. }),
        "{err:?}"
    );
}

#[tokio::test]
async fn re_enabling_restores_no_credential_minted_by_a_fast_node() {
    let f = fixture();
    let (ada, session, mut va) = f.member("ada", Role::Editor).await;
    // A node whose clock runs three minutes ahead mints a token and a session for ada.
    f.clock.advance(Duration::from_secs(180));
    let (_, token) = f
        .auth
        .create_token(
            session.user().unwrap(),
            NewToken {
                name: "fast".into(),
                scopes: vec![Scope::MonitorsRead],
                expires_in_days: None,
            },
            &ctx(),
        )
        .await
        .unwrap();
    let start = f.auth.start_login(Instant::now()).unwrap();
    let assertion = va.authenticate(&start.options, ORIGIN).unwrap();
    let fast_session = f
        .auth
        .finish_login(&start.ceremony_id, &assertion, &ctx(), Instant::now())
        .await
        .unwrap();
    // Back on true time, an admin disables ada: the cutoff is earlier than both credentials.
    f.clock.0.fetch_sub(180_000, Ordering::SeqCst);
    let b = bootstrap();
    for status in [UserStatus::Disabled, UserStatus::Active] {
        f.users
            .update_user(
                &b,
                ada,
                UserPatch {
                    status: Some(status),
                    ..UserPatch::default()
                },
                &ctx(),
            )
            .await
            .unwrap();
    }
    assert!(
        matches!(
            f.auth.authenticate_bearer(token.expose_secret()).await,
            Err(AppError::Unauthenticated)
        ),
        "a token from before the disable works again"
    );
    assert!(
        matches!(
            f.auth
                .authenticate_session(fast_session.token.expose_secret())
                .await,
            Err(AppError::Unauthenticated)
        ),
        "a session from before the disable works again"
    );
}

#[tokio::test]
async fn concurrent_keyed_creates_yield_one_user_and_one_enrollment_token() {
    let f = fixture();
    let b = bootstrap();
    let request = rctx(&b, Some("retry-1"));
    let audit = ctx();
    let create = || {
        f.users
            .create_user(&b, new_user("racer", Role::Viewer), &request, &audit)
    };
    let (first, second) = tokio::join!(create(), create());
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first.user.id, second.user.id);
    assert_eq!(
        [first.created, second.created]
            .iter()
            .filter(|c| **c)
            .count(),
        1,
        "exactly one request creates the user"
    );
    assert_eq!(
        [&first.enrollment, &second.enrollment]
            .iter()
            .filter(|e| e.is_some())
            .count(),
        1,
        "exactly one enrollment token is issued"
    );
    let links = f
        .store
        .credentials_for_user(
            first.user.id,
            meshuptime_domain::auth::CredentialKind::Enrollment,
        )
        .await
        .unwrap();
    assert_eq!(links.len(), 1, "{links:?}");
}

#[tokio::test]
async fn concurrent_enrollment_issues_leave_one_live_link() {
    let f = fixture();
    let b = bootstrap();
    let created = f
        .users
        .create_user(
            &b,
            new_user("issuer", Role::Viewer),
            &rctx(&b, None),
            &ctx(),
        )
        .await
        .unwrap();
    let id = created.user.id;
    let audit = ctx();
    let (one, two) = tokio::join!(
        f.users.issue_enrollment(&b, id, &audit),
        f.users.issue_enrollment(&b, id, &audit)
    );
    one.unwrap();
    two.unwrap();
    let links = f
        .store
        .credentials_for_user(id, meshuptime_domain::auth::CredentialKind::Enrollment)
        .await
        .unwrap();
    assert_eq!(links.len(), 1, "{links:?}");
}

#[tokio::test]
async fn a_late_profile_edit_never_resurfaces_a_deleted_users_personal_data() {
    use meshuptime_domain::auth::{UserChange, UserEvent};
    use meshuptime_domain::ids::{PrincipalId, UserEventId};
    use meshuptime_domain::monitor::Author;
    use meshuptime_domain::time::RevisionClock;
    let f = fixture();
    let (ada, _, _) = f.member("ada", Role::Editor).await;
    let b = bootstrap();
    f.users.delete_user(&b, ada, &ctx()).await.unwrap();
    // A profile edit made on another node before the delete reached it, replicating late.
    let late = UserEvent {
        event_id: UserEventId::from_uuid(Uuid::now_v7()),
        user_id: ada,
        clock: RevisionClock(T0 + 3_600_000),
        change: UserChange::Profile(Profile {
            display_name: Some("Ada Lovelace".into()),
            email: Some("ada@example.com".into()),
        }),
        author: Author {
            node_id: NodeId::from_uuid(Uuid::from_u128(0xB)),
            principal: PrincipalId::bootstrap(),
        },
        created_at: TimestampMs(T0 + 3_600_000),
    };
    f.store
        .apply(&[AuthWrite::InsertUserEvent(late)])
        .await
        .unwrap();
    let view = f.users.get_user(&b, ada).await.unwrap();
    assert_eq!(view.status, UserStatus::Deleted);
    assert_eq!((view.display_name, view.email), (None, None));
}
