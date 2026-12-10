//! Turning a presented credential into a [`Principal`]. Every failure is the same
//! `Unauthenticated` to the caller; the reason goes to a debug log and a metric. A storage
//! outage is reported as such (503), never as a bad credential.

use super::{AuthService, AuthVia, Principal, TokenPrincipal, UserPrincipal};
use crate::AppError;
use crate::errors::read_error;
use meshuptime_auth::{csrf, token};
use meshuptime_domain::auth::{CredentialKind, CredentialRecord, PermissionSet};
use meshuptime_domain::ids::CredentialId;
use meshuptime_observability::names::AUTH_REQUESTS_TOTAL;

fn rejected(via: &'static str, reason: &'static str) -> AppError {
    metrics::counter!(AUTH_REQUESTS_TOTAL, "via" => via, "outcome" => "rejected").increment(1);
    tracing::debug!(via, reason, "credential rejected");
    AppError::Unauthenticated
}

fn accepted(via: &'static str) {
    metrics::counter!(AUTH_REQUESTS_TOTAL, "via" => via, "outcome" => "ok").increment(1);
}

impl AuthService {
    /// `Authorization: Bearer …`: an API token, a cluster token or a bootstrap credential.
    ///
    /// A token string routes by its prefix; a generated bootstrap token (`mub_…`) names its
    /// id. A malformed string with a token prefix is refused without a lookup. Any other bearer
    /// can only be a user-defined bootstrap secret: one of at least
    /// [`token::BOOTSTRAP_TOKEN_MIN_BYTES`] is looked up under the id derived from it, and a
    /// shorter one is refused without a lookup.
    pub async fn authenticate_bearer(&self, presented: &str) -> Result<Principal, AppError> {
        match token::parse(presented) {
            Some(parsed) => match parsed.kind {
                CredentialKind::Bootstrap => {
                    self.authenticate_bootstrap(presented, parsed.credential_id)
                        .await
                }
                CredentialKind::ClusterToken => {
                    self.authenticate_cluster_token(presented, parsed.credential_id)
                        .await
                }
                _ => {
                    self.authenticate(presented, CredentialKind::ApiToken, "api_token")
                        .await
                }
            },
            None if token::token_prefix(presented).is_some() => {
                Err(rejected("api_token", "malformed"))
            }
            None if presented.len() >= token::BOOTSTRAP_TOKEN_MIN_BYTES => {
                self.authenticate_bootstrap(presented, token::bootstrap_credential_id(presented))
                    .await
            }
            None => Err(rejected("api_token", "malformed")),
        }
    }

    /// The stored credential `id`. A missing or invalid row is a rejection counted under
    /// `via`; an outage is an error.
    async fn stored_credential(
        &self,
        id: CredentialId,
        via: &'static str,
    ) -> Result<CredentialRecord, AppError> {
        match self
            .core
            .users
            .get_credential(id)
            .await
            .map_err(read_error)?
        {
            Some(Ok(record)) => Ok(record),
            Some(Err(_)) => Err(rejected(via, "credential row invalid")),
            None => Err(rejected(via, "unknown credential")),
        }
    }

    /// A bootstrap credential has no owner and every permission. Revoking marks its row,
    /// which then never authenticates again.
    async fn authenticate_bootstrap(
        &self,
        presented: &str,
        id: CredentialId,
    ) -> Result<Principal, AppError> {
        const VIA: &str = "bootstrap";
        let record = self.stored_credential(id, VIA).await?;
        if record.kind != CredentialKind::Bootstrap
            || !token::matches(presented, &record.secret_hash)
        {
            return Err(rejected(VIA, "secret mismatch"));
        }
        if record.is_revoked() {
            return Err(rejected(VIA, "revoked"));
        }
        accepted(VIA);
        Ok(Principal::Bootstrap {
            credential_id: record.credential_id,
        })
    }

    /// A cluster token has no owner: no user state, role or cutoff applies; its permissions
    /// are exactly its scopes.
    async fn authenticate_cluster_token(
        &self,
        presented: &str,
        id: CredentialId,
    ) -> Result<Principal, AppError> {
        const VIA: &str = "cluster_token";
        let record = self.stored_credential(id, VIA).await?;
        if record.kind != CredentialKind::ClusterToken
            || !token::matches(presented, &record.secret_hash)
        {
            return Err(rejected(VIA, "secret mismatch"));
        }
        if record.is_expired(self.core.now()) {
            return Err(rejected(VIA, "expired"));
        }
        accepted(VIA);
        Ok(Principal::Token(TokenPrincipal {
            credential_id: record.credential_id,
            name: record.name,
            permissions: PermissionSet::of(&record.scopes),
        }))
    }

    /// The session cookie.
    pub async fn authenticate_session(&self, presented: &str) -> Result<Principal, AppError> {
        self.authenticate(presented, CredentialKind::Session, "session")
            .await
    }

    /// First-run setup is open: no passkey row exists on this node's replica, whoever would own
    /// it. It stays open between creating the first administrator and enrolling their passkey,
    /// and while users made headlessly have none.
    pub async fn setup_required(&self) -> Result<bool, AppError> {
        Ok(!self.core.users.any_passkey().await.map_err(read_error)?)
    }

    /// The caller's own account (reading yourself needs no permission).
    pub async fn user_view(
        &self,
        user: meshuptime_domain::ids::UserId,
    ) -> Result<Option<super::UserView>, AppError> {
        Ok(self
            .core
            .user_state(user)
            .await?
            .map(|s| super::UserView::of(&s)))
    }

    /// The CSRF token bound to a session token.
    pub fn csrf_token(&self, session_token: &str) -> String {
        csrf::csrf_token(session_token)
    }

    pub fn verify_csrf(&self, session_token: &str, presented: &str) -> bool {
        csrf::verify(session_token, presented)
    }

    async fn authenticate(
        &self,
        presented: &str,
        kind: CredentialKind,
        via: &'static str,
    ) -> Result<Principal, AppError> {
        let Some(parsed) = token::parse(presented).filter(|p| p.kind == kind) else {
            return Err(rejected(via, "malformed or wrong kind"));
        };
        let record = self.stored_credential(parsed.credential_id, via).await?;
        if record.kind != kind || !token::matches(presented, &record.secret_hash) {
            return Err(rejected(via, "secret mismatch"));
        }
        let now = self.core.now();
        if record.is_expired(now) {
            return Err(rejected(via, "expired"));
        }
        let Some(owner) = record.user_id else {
            return Err(rejected(via, "credential has no owner"));
        };
        let Some(state) = self.core.user_state(owner).await? else {
            return Err(rejected(via, "unknown user"));
        };
        if !state.is_active() {
            return Err(rejected(via, "user not active"));
        }
        let valid = match kind {
            CredentialKind::Session => state.session_valid(record.created_at),
            _ => state.credential_valid(record.created_at),
        };
        if !valid {
            return Err(rejected(via, "revoked by cutoff"));
        }
        let Some(role) = state.role else {
            return Err(rejected(via, "user has no role"));
        };
        let (via_kind, permissions) = match kind {
            CredentialKind::Session => (
                AuthVia::Session {
                    credential_id: record.credential_id,
                    created_at: record.created_at,
                    expires_at: record.expires_at.unwrap_or(now),
                },
                role.permissions(),
            ),
            _ => (
                AuthVia::ApiToken {
                    credential_id: record.credential_id,
                    scopes: record.scopes.clone(),
                },
                PermissionSet::of(&record.scopes).intersection(&role.permissions()),
            ),
        };
        accepted(via);
        Ok(Principal::User(UserPrincipal {
            user_id: owner,
            username: state.identity.username,
            role,
            via: via_kind,
            permissions,
        }))
    }
}
