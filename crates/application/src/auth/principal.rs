//! Who is behind a request, and what they may do (design § Principals, roles, permissions).

use crate::AppError;
use meshuptime_domain::auth::{PermissionSet, Role, Scope, Username};
use meshuptime_domain::ids::{CredentialId, PrincipalId, UserId};
use meshuptime_domain::time::TimestampMs;
use std::time::Duration;

/// How a user authenticated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthVia {
    /// A browser session (cookie).
    Session {
        credential_id: CredentialId,
        created_at: TimestampMs,
        expires_at: TimestampMs,
    },
    /// An API token (bearer); its permissions are its scopes capped by the owner's role.
    ApiToken {
        credential_id: CredentialId,
        scopes: Vec<Scope>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserPrincipal {
    pub user_id: UserId,
    pub username: Option<Username>,
    pub role: Role,
    pub via: AuthVia,
    /// The effective permissions, computed when the credential was authenticated.
    pub permissions: PermissionSet,
}

impl UserPrincipal {
    pub fn principal_id(&self) -> PrincipalId {
        PrincipalId::for_user(self.user_id)
    }

    pub fn is_session(&self) -> bool {
        matches!(self.via, AuthVia::Session { .. })
    }
}

/// A cluster token: no owning user, exactly the permissions of its scopes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenPrincipal {
    pub credential_id: CredentialId,
    pub name: String,
    pub permissions: PermissionSet,
}

impl TokenPrincipal {
    pub fn principal_id(&self) -> PrincipalId {
        PrincipalId::token(self.credential_id)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Principal {
    Anonymous,
    /// A bootstrap credential (`mub_…`, or the secret in `auth.bootstrap_token_file`): every
    /// permission. Its actor is `bootstrap-admin` whichever credential it is; the id names the
    /// credential, so it can be found and revoked.
    Bootstrap {
        credential_id: CredentialId,
    },
    /// The operator CLI (`meshuptime users …`): every permission.
    Cli,
    User(UserPrincipal),
    /// A cluster token (`muc_…`): not a user, never a session, never mints.
    Token(TokenPrincipal),
}

impl Principal {
    /// The id recorded as author, actor and idempotency principal.
    pub fn principal_id(&self) -> Option<PrincipalId> {
        match self {
            Principal::Anonymous => None,
            Principal::Bootstrap { .. } => Some(PrincipalId::bootstrap()),
            Principal::Cli => Some(PrincipalId::cli()),
            Principal::User(u) => Some(u.principal_id()),
            Principal::Token(t) => Some(t.principal_id()),
        }
    }

    /// `principal_id`, or `anonymous` for audit records of unauthenticated actions.
    pub fn actor_id(&self) -> PrincipalId {
        self.principal_id().unwrap_or_else(PrincipalId::anonymous)
    }

    pub fn user(&self) -> Option<&UserPrincipal> {
        match self {
            Principal::User(u) => Some(u),
            _ => None,
        }
    }

    pub fn token(&self) -> Option<&TokenPrincipal> {
        match self {
            Principal::Token(t) => Some(t),
            _ => None,
        }
    }

    pub fn permissions(&self) -> PermissionSet {
        match self {
            Principal::Anonymous => PermissionSet::none(),
            Principal::Bootstrap { .. } | Principal::Cli => PermissionSet::all(),
            Principal::User(u) => u.permissions.clone(),
            Principal::Token(t) => t.permissions.clone(),
        }
    }

    /// 401 for anonymous callers, 403 naming the scope when it is missing.
    pub fn require(&self, scope: Scope) -> Result<(), AppError> {
        match self {
            Principal::Anonymous => Err(AppError::Unauthenticated),
            p if p.permissions().allows(scope) => Ok(()),
            _ => Err(AppError::Forbidden { scope }),
        }
    }

    /// A browser session, for account self-service.
    pub fn require_session(&self) -> Result<&UserPrincipal, AppError> {
        match self {
            Principal::Anonymous => Err(AppError::Unauthenticated),
            Principal::User(u) if u.is_session() => Ok(u),
            Principal::Bootstrap { .. }
            | Principal::Cli
            | Principal::User(_)
            | Principal::Token(_) => Err(AppError::SessionRequired),
        }
    }

    /// Sessions must be younger than `window` for sensitive actions; API tokens and operator
    /// credentials are not sessions and pass.
    pub fn require_recent(&self, now: TimestampMs, window: Duration) -> Result<(), AppError> {
        match self {
            Principal::Anonymous => Err(AppError::Unauthenticated),
            Principal::User(UserPrincipal {
                via: AuthVia::Session { created_at, .. },
                ..
            }) => {
                let age = now.0.saturating_sub(created_at.0);
                let limit = i64::try_from(window.as_millis()).unwrap_or(i64::MAX);
                if age <= limit {
                    Ok(())
                } else {
                    Err(AppError::ReauthenticationRequired)
                }
            }
            Principal::Bootstrap { .. }
            | Principal::Cli
            | Principal::User(_)
            | Principal::Token(_) => Ok(()),
        }
    }

    /// Minting a credential (API token, passkey, user, enrollment): a recent session, the
    /// bootstrap token or the CLI. API tokens never mint.
    pub fn require_minting(&self, now: TimestampMs, window: Duration) -> Result<(), AppError> {
        match self {
            Principal::Anonymous => Err(AppError::Unauthenticated),
            Principal::Bootstrap { .. } | Principal::Cli => Ok(()),
            Principal::User(u) if u.is_session() => self.require_recent(now, window),
            Principal::User(_) | Principal::Token(_) => Err(AppError::SessionRequired),
        }
    }
}
