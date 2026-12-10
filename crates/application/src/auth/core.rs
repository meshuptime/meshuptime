//! Shared state and helpers of the auth services: dependencies, settings, user-state
//! loading, atomic batches with error mapping, and audit event construction.

use crate::errors::{read_error, write_error};
use crate::{AppError, Clock};
use meshuptime_auth::ceremony::CeremonyStore;
use meshuptime_auth::passkey::{LoginState, PasskeyRp, RegistrationState};
use meshuptime_auth::token::{self, IssuedToken};
use meshuptime_domain::auth::{
    AuditAction, AuditEvent, AuditTargetKind, CredentialKind, CredentialRecord, Role, UserEvent,
    UserIdentity, UserState,
};
use meshuptime_domain::ids::{AuditEventId, CredentialId, NodeId, PrincipalId, UserId};
use meshuptime_domain::time::TimestampMs;
use meshuptime_observability::names::AUTH_CEREMONIES_PENDING;
use meshuptime_storage::{AuditRepository, AuthWrite, UserRepository};
use serde_json::{Map, Value};
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;
use uuid::Uuid;

use super::{AuthVia, UserPrincipal};

/// How long a WebAuthn ceremony may take (the WebAuthn default timeout).
pub const CEREMONY_TTL: Duration = Duration::from_secs(300);
/// Ceremonies held per node at most; beyond this, starting one answers `Overloaded`.
pub const CEREMONY_CAPACITY: usize = 10_000;

/// Server-side state between a ceremony's *start* and *finish*.
#[derive(Debug)]
pub(crate) enum Ceremony {
    Login(LoginState),
    Enrollment {
        state: RegistrationState,
        enrollment: CredentialId,
        user: UserId,
    },
    Register {
        state: RegistrationState,
        user: UserId,
    },
}

/// A new session: the row to write, its token, and the principal it authenticates.
pub(crate) struct NewSession {
    pub record: CredentialRecord,
    pub issued: IssuedToken,
    pub principal: UserPrincipal,
}

/// Lifetimes and windows (config `auth.*`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthSettings {
    pub session_ttl: Duration,
    pub enrollment_ttl: Duration,
    pub audit_retention: Duration,
    /// Sensitive session actions need a session at most this old.
    pub recent_auth: Duration,
}

impl Default for AuthSettings {
    fn default() -> Self {
        AuthSettings {
            session_ttl: Duration::from_secs(168 * 3600),
            enrollment_ttl: Duration::from_secs(24 * 3600),
            audit_retention: Duration::from_secs(90 * 24 * 3600),
            recent_auth: Duration::from_secs(15 * 60),
        }
    }
}

pub struct AuthDeps {
    pub users: Arc<dyn UserRepository>,
    pub audit: Arc<dyn AuditRepository>,
    pub clock: Arc<dyn Clock>,
    pub node_id: NodeId,
    pub settings: AuthSettings,
    /// `None` when `auth.passkeys` is not configured.
    pub passkeys: Option<PasskeyRp>,
}

/// Request facts recorded with audit events. Never personal data (no IP addresses).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuditContext {
    pub request_id: Option<String>,
}

pub struct AuthCore {
    pub(crate) users: Arc<dyn UserRepository>,
    pub(crate) audit_log: Arc<dyn AuditRepository>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) node_id: NodeId,
    pub(crate) settings: AuthSettings,
    pub(crate) passkeys: Option<PasskeyRp>,
    /// Sign-in ceremonies: anyone may start one, so they get capacity of their own and a flood
    /// cannot starve enrollment or passkey registration (which need a link or a session).
    pub(crate) login_ceremonies: CeremonyStore<Ceremony>,
    pub(crate) registration_ceremonies: CeremonyStore<Ceremony>,
    /// Serializes check-then-write sequences on this node (idempotent creates, single-use
    /// enrollment links). Across nodes the documented replication window still applies.
    pub(crate) locks: crate::KeyedLocks,
}

pub(crate) fn ms(d: Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

impl AuthCore {
    pub fn new(deps: AuthDeps) -> AuthCore {
        AuthCore {
            users: deps.users,
            audit_log: deps.audit,
            clock: deps.clock,
            node_id: deps.node_id,
            settings: deps.settings,
            passkeys: deps.passkeys,
            login_ceremonies: CeremonyStore::new(CEREMONY_TTL, CEREMONY_CAPACITY),
            registration_ceremonies: CeremonyStore::new(CEREMONY_TTL, CEREMONY_CAPACITY),
            locks: crate::KeyedLocks::new(),
        }
    }

    /// Smaller ceremony stores, `capacity` each (tests, constrained nodes).
    #[must_use]
    pub fn with_ceremony_capacity(mut self, capacity: usize) -> AuthCore {
        self.login_ceremonies = CeremonyStore::new(CEREMONY_TTL, capacity);
        self.registration_ceremonies = CeremonyStore::new(CEREMONY_TTL, capacity);
        self
    }

    pub(crate) fn rp(&self) -> Result<&PasskeyRp, AppError> {
        self.passkeys
            .as_ref()
            .ok_or(AppError::PasskeysNotConfigured)
    }

    fn store_for(&self, c: &Ceremony) -> &CeremonyStore<Ceremony> {
        match c {
            Ceremony::Login(_) => &self.login_ceremonies,
            _ => &self.registration_ceremonies,
        }
    }

    pub(crate) fn begin_ceremony(&self, c: Ceremony, now: Instant) -> Result<String, AppError> {
        let id = self
            .store_for(&c)
            .insert(c, now)
            .map_err(|_| AppError::Overloaded)?;
        self.report_ceremonies();
        Ok(id)
    }

    /// Ceremony ids are random, so looking in both stores cannot confuse two ceremonies.
    pub(crate) fn take_ceremony(&self, id: &str, now: Instant) -> Option<Ceremony> {
        let c = self
            .login_ceremonies
            .take(id, now)
            .or_else(|| self.registration_ceremonies.take(id, now));
        self.report_ceremonies();
        c
    }

    fn report_ceremonies(&self) {
        let pending = self.login_ceremonies.len() + self.registration_ceremonies.len();
        metrics::gauge!(AUTH_CEREMONIES_PENDING).set(pending as f64);
    }

    /// A session for `state`'s user (who must be active with `role`), created now.
    pub(crate) fn new_session(&self, state: &UserState, role: Role) -> NewSession {
        let now = self.now();
        let user = state.identity.user_id;
        let id = CredentialId::from_uuid(Uuid::now_v7());
        let issued = token::issue(CredentialKind::Session, id);
        let expires_at = TimestampMs(now.0.saturating_add(ms(self.settings.session_ttl)));
        let record = CredentialRecord {
            credential_id: id,
            user_id: Some(user),
            kind: CredentialKind::Session,
            name: String::new(),
            secret_hash: issued.hash.clone(),
            scopes: vec![],
            created_at: now,
            expires_at: Some(expires_at),
            revoked_at: None,
            retires: None,
            created_by_node: self.node_id,
            created_by: PrincipalId::for_user(user),
        };
        let principal = UserPrincipal {
            user_id: user,
            username: state.identity.username.clone(),
            role,
            via: AuthVia::Session {
                credential_id: id,
                created_at: now,
                expires_at,
            },
            permissions: role.permissions(),
        };
        NewSession {
            record,
            issued,
            principal,
        }
    }

    pub fn settings(&self) -> &AuthSettings {
        &self.settings
    }

    pub fn passkeys_enabled(&self) -> bool {
        self.passkeys.is_some()
    }

    pub fn rp_id(&self) -> Option<&str> {
        self.passkeys.as_ref().map(PasskeyRp::rp_id)
    }

    pub(crate) fn now(&self) -> TimestampMs {
        self.clock.now()
    }

    /// The identity row, or `None` when absent or invalid (invalid rows are already counted).
    pub(crate) async fn identity(&self, id: UserId) -> Result<Option<UserIdentity>, AppError> {
        match self.users.get_user(id).await.map_err(read_error)? {
            Some(Ok(identity)) => Ok(Some(identity)),
            Some(Err(bad)) => {
                tracing::warn!(table = bad.table, key = %bad.key, reason = %bad.reason, "invalid user row ignored");
                Ok(None)
            }
            None => Ok(None),
        }
    }

    /// Valid events of these users (invalid ones are skipped; they are counted by the store).
    pub(crate) async fn events(&self, users: &[UserId]) -> Result<Vec<UserEvent>, AppError> {
        Ok(self
            .users
            .user_events(users)
            .await
            .map_err(read_error)?
            .into_iter()
            .filter_map(Result::ok)
            .collect())
    }

    /// The reduced state of one user (`None` when the identity row is absent or invalid).
    pub(crate) async fn user_state(&self, id: UserId) -> Result<Option<UserState>, AppError> {
        let Some(identity) = self.identity(id).await? else {
            return Ok(None);
        };
        let events = self.events(&[id]).await?;
        Ok(Some(UserState::reduce(identity, &events)))
    }

    /// Commits a batch; an ambiguous outcome names `resource` so the client can check.
    pub(crate) async fn apply(
        &self,
        writes: &[AuthWrite],
        resource: impl std::fmt::Display,
    ) -> Result<(), AppError> {
        self.users
            .apply(writes)
            .await
            .map(|_| ())
            .map_err(|e| write_error(e, resource))
    }

    pub(crate) fn audit(
        &self,
        actor: PrincipalId,
        action: AuditAction,
        target: (AuditTargetKind, String),
        details: Map<String, Value>,
        ctx: &AuditContext,
    ) -> AuditEvent {
        AuditEvent::new(
            AuditEventId::from_uuid(Uuid::now_v7()),
            self.now(),
            self.node_id,
            actor,
            action,
            target,
        )
        .with_details(details)
        .with_request_id(ctx.request_id.clone())
    }
}

/// Builds an audit `details` object from key/value pairs.
pub(crate) fn details<const N: usize>(pairs: [(&str, Value); N]) -> Map<String, Value> {
    pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}
