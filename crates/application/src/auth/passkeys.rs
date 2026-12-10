//! Passkey sign-in and the signed-in user's passkeys (design § Passkeys).

use super::core::{Ceremony, NewSession, details};
use super::{AuditContext, AuthService, Principal, UserPrincipal};
use crate::AppError;
use crate::errors::read_error;
use meshuptime_auth::passkey::PasskeyError;
use meshuptime_domain::auth::{
    AuditAction, AuditTargetKind, MAX_PASSKEYS_PER_USER, MAX_TOKEN_NAME_CHARS, PasskeyRecord,
    Scope, UserState, Username,
};
use meshuptime_domain::ids::{PasskeyId, UserId};
use meshuptime_domain::time::TimestampMs;
use meshuptime_observability::names::AUTH_SIGNINS_TOTAL;
use meshuptime_storage::AuthWrite;
use secrecy::{ExposeSecret, SecretString};
use serde_json::Value;
use std::time::Instant;
use uuid::Uuid;

/// What the browser needs to run a WebAuthn ceremony.
#[derive(Clone, Debug, PartialEq)]
pub struct CeremonyStart {
    pub ceremony_id: String,
    /// `{"publicKey": …}` options for `navigator.credentials.create()` / `.get()`.
    pub options: Value,
}

/// A signed-in browser session. The token goes into the HttpOnly cookie only.
#[derive(Clone, Debug)]
pub struct SessionIssued {
    pub token: SecretString,
    pub csrf_token: String,
    pub expires_at: TimestampMs,
    pub principal: Principal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PasskeyView {
    pub id: PasskeyId,
    pub name: String,
    pub created_at: TimestampMs,
}

impl PasskeyView {
    fn of(p: &PasskeyRecord) -> PasskeyView {
        PasskeyView {
            id: p.passkey_id,
            name: p.name.clone(),
            created_at: p.created_at,
        }
    }
}

fn failed(reason: &str) -> AppError {
    metrics::counter!(AUTH_SIGNINS_TOTAL, "outcome" => "failed").increment(1);
    tracing::info!(reason, "passkey sign-in failed");
    AppError::SignInFailed
}

pub(crate) fn passkey_name(name: &str) -> Result<String, AppError> {
    if name.trim().is_empty()
        || name.chars().count() > MAX_TOKEN_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(AppError::InvalidInput {
            field: "passkey_name",
            message: "must be 1-64 characters".into(),
        });
    }
    Ok(name.to_string())
}

/// A rejected registration response, as a field error on the submitted credential.
pub(crate) fn credential_rejected(e: &PasskeyError) -> AppError {
    tracing::info!(error = %e, "passkey registration rejected");
    let message = match e {
        PasskeyError::TooLarge => "the passkey is too large to store",
        _ => "the passkey could not be verified",
    };
    AppError::InvalidInput {
        field: "credential",
        message: message.into(),
    }
}

/// The names WebAuthn shows in the authenticator's account picker.
pub(crate) fn webauthn_names(state: &UserState) -> (String, String) {
    let username = state.identity.username.as_ref().map_or_else(
        || state.identity.user_id.to_string(),
        |u| u.as_str().to_string(),
    );
    let display = state
        .profile
        .display_name
        .clone()
        .unwrap_or_else(|| username.clone());
    (username, display)
}

impl AuthService {
    pub(crate) fn session_issued(&self, s: NewSession) -> SessionIssued {
        let token = s.issued.plaintext;
        SessionIssued {
            csrf_token: self.csrf_token(token.expose_secret()),
            token,
            expires_at: s.record.expires_at.unwrap_or_else(|| self.core.now()),
            principal: Principal::User(s.principal),
        }
    }

    pub(crate) fn session_audit(
        &self,
        s: &NewSession,
        ctx: &AuditContext,
    ) -> meshuptime_domain::auth::AuditEvent {
        self.core.audit(
            s.principal.principal_id(),
            AuditAction::SessionCreated,
            (
                meshuptime_domain::auth::AuditTargetKind::Credential,
                s.record.credential_id.to_string(),
            ),
            details([]),
            ctx,
        )
    }

    /// Options for a username-less passkey sign-in.
    pub fn start_login(&self, now: Instant) -> Result<CeremonyStart, AppError> {
        let (options, state) = self
            .core
            .rp()?
            .start_login()
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let ceremony_id = self.core.begin_ceremony(Ceremony::Login(state), now)?;
        Ok(CeremonyStart {
            ceremony_id,
            options,
        })
    }

    /// Verifies the assertion and opens a session. Every failure is `SignInFailed`.
    pub async fn finish_login(
        &self,
        ceremony_id: &str,
        response: &Value,
        ctx: &AuditContext,
        now: Instant,
    ) -> Result<SessionIssued, AppError> {
        let rp = self.core.rp()?;
        let Some(Ceremony::Login(state)) = self.core.take_ceremony(ceremony_id, now) else {
            return Err(AppError::CeremonyExpired);
        };
        let Ok((handle, credential_id)) = rp.identify(response) else {
            return Err(failed("malformed assertion"));
        };
        let candidates: Vec<PasskeyRecord> = self
            .core
            .users
            .passkeys_by_credential(&credential_id)
            .await
            .map_err(read_error)?
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        let [passkey] = candidates.as_slice() else {
            return Err(failed(if candidates.is_empty() {
                "unknown credential"
            } else {
                "ambiguous credential id"
            }));
        };
        if passkey.user_id != handle {
            return Err(failed("user handle does not match the passkey"));
        }
        if let Err(e) = rp.finish_login(response, state, &passkey.passkey_json) {
            tracing::debug!(error = %e, "assertion verification failed");
            return Err(failed("assertion did not verify"));
        }
        let Some(user) = self.core.user_state(passkey.user_id).await? else {
            return Err(failed("unknown user"));
        };
        let (true, Some(role)) = (user.is_active(), user.role) else {
            return Err(failed("user not active"));
        };
        let session = self.core.new_session(&user, role);
        let audit = self.session_audit(&session, ctx);
        self.core
            .apply(
                &[
                    AuthWrite::InsertCredential(session.record.clone()),
                    AuthWrite::InsertAudit(audit),
                ],
                session.record.credential_id,
            )
            .await?;
        metrics::counter!(AUTH_SIGNINS_TOTAL, "outcome" => "ok").increment(1);
        Ok(self.session_issued(session))
    }

    async fn valid_passkeys(&self, user: UserId) -> Result<Vec<PasskeyRecord>, AppError> {
        Ok(self
            .core
            .users
            .passkeys_for_user(user)
            .await
            .map_err(read_error)?
            .into_iter()
            .filter_map(Result::ok)
            .collect())
    }

    /// Registration options for `user`, excluding the credentials they already hold.
    pub(crate) async fn registration_options(
        &self,
        state: &UserState,
    ) -> Result<(Value, meshuptime_auth::passkey::RegistrationState), AppError> {
        let rp = self.core.rp()?;
        let existing = self.valid_passkeys(state.identity.user_id).await?;
        if existing.len() >= MAX_PASSKEYS_PER_USER {
            return Err(AppError::LimitReached {
                what: "passkeys",
                limit: MAX_PASSKEYS_PER_USER,
            });
        }
        let exclude: Vec<String> = existing.into_iter().map(|p| p.credential_id).collect();
        let (username, display) = webauthn_names(state);
        rp.start_registration(state.identity.user_id, &username, &display, &exclude)
            .map_err(|e| AppError::Internal(e.to_string()))
    }

    /// Verifies a registration response and builds the passkey row (not yet written).
    pub(crate) async fn verified_passkey(
        &self,
        user: UserId,
        response: &Value,
        state: &meshuptime_auth::passkey::RegistrationState,
        name: String,
    ) -> Result<PasskeyRecord, AppError> {
        let registered = self
            .core
            .rp()?
            .finish_registration(response, state)
            .map_err(|e| credential_rejected(&e))?;
        let clash = self
            .core
            .users
            .passkeys_by_credential(&registered.credential_id)
            .await
            .map_err(read_error)?;
        if !clash.is_empty() {
            return Err(AppError::InvalidInput {
                field: "credential",
                message: "this passkey is already registered".into(),
            });
        }
        if self.valid_passkeys(user).await?.len() >= MAX_PASSKEYS_PER_USER {
            return Err(AppError::LimitReached {
                what: "passkeys",
                limit: MAX_PASSKEYS_PER_USER,
            });
        }
        Ok(PasskeyRecord {
            passkey_id: PasskeyId::from_uuid(Uuid::now_v7()),
            user_id: user,
            credential_id: registered.credential_id,
            name,
            passkey_json: registered.passkey_json,
            created_at: self.core.now(),
            created_by_node: self.core.node_id,
        })
    }

    /// Options to add a passkey to the signed-in account (needs a recent session).
    pub async fn start_passkey_registration(
        &self,
        caller: &UserPrincipal,
        now: Instant,
    ) -> Result<CeremonyStart, AppError> {
        self.core.rp()?;
        Principal::User(caller.clone())
            .require_minting(self.core.now(), self.core.settings.recent_auth)?;
        let Some(state) = self.core.user_state(caller.user_id).await? else {
            return Err(AppError::Unauthenticated);
        };
        let (options, reg) = self.registration_options(&state).await?;
        let ceremony_id = self.core.begin_ceremony(
            Ceremony::Register {
                state: reg,
                user: caller.user_id,
            },
            now,
        )?;
        Ok(CeremonyStart {
            ceremony_id,
            options,
        })
    }

    pub async fn finish_passkey_registration(
        &self,
        caller: &UserPrincipal,
        ceremony_id: &str,
        response: &Value,
        name: &str,
        ctx: &AuditContext,
        now: Instant,
    ) -> Result<PasskeyView, AppError> {
        let name = passkey_name(name)?;
        self.core.rp()?;
        let state = match self.core.take_ceremony(ceremony_id, now) {
            Some(Ceremony::Register { state, user }) if user == caller.user_id => state,
            _ => return Err(AppError::CeremonyExpired),
        };
        let record = self
            .verified_passkey(caller.user_id, response, &state, name)
            .await?;
        let audit = self.core.audit(
            caller.principal_id(),
            AuditAction::PasskeyRegistered,
            (AuditTargetKind::Passkey, record.passkey_id.to_string()),
            details([("user_id", Value::from(caller.user_id.to_string()))]),
            ctx,
        );
        self.core
            .apply(
                &[
                    AuthWrite::InsertPasskey(record.clone()),
                    AuthWrite::InsertAudit(audit),
                ],
                record.passkey_id,
            )
            .await?;
        Ok(PasskeyView::of(&record))
    }

    pub async fn list_passkeys(&self, user: UserId) -> Result<Vec<PasskeyView>, AppError> {
        Ok(self
            .valid_passkeys(user)
            .await?
            .iter()
            .map(PasskeyView::of)
            .collect())
    }

    /// A user's passkeys, for someone with `users:read`.
    pub async fn user_passkeys(
        &self,
        actor: &Principal,
        user: UserId,
    ) -> Result<Vec<PasskeyView>, AppError> {
        actor.require(Scope::UsersRead)?;
        self.list_passkeys(user).await
    }

    /// Removes a passkey. The owner (with a recent session) may remove any but their last;
    /// someone with `users:write` may remove any, including the last (lost-device recovery).
    pub async fn delete_passkey(
        &self,
        actor: &Principal,
        user: UserId,
        id: PasskeyId,
        ctx: &AuditContext,
    ) -> Result<(), AppError> {
        let own = actor.user().is_some_and(|u| u.user_id == user);
        if own {
            actor.require_session()?;
        } else {
            actor.require(Scope::UsersWrite)?;
        }
        actor.require_recent(self.core.now(), self.core.settings.recent_auth)?;
        let passkeys = self.valid_passkeys(user).await?;
        if !passkeys.iter().any(|p| p.passkey_id == id) {
            return Err(AppError::NotFound);
        }
        if own && passkeys.len() <= 1 {
            return Err(AppError::Conflict {
                code: "last-passkey",
            });
        }
        let audit = self.core.audit(
            actor.actor_id(),
            AuditAction::PasskeyRemoved,
            (AuditTargetKind::Passkey, id.to_string()),
            details([("user_id", Value::from(user.to_string()))]),
            ctx,
        );
        self.core
            .apply(
                &[AuthWrite::DeletePasskey(id), AuthWrite::InsertAudit(audit)],
                id,
            )
            .await
    }
}

/// The username shown to an enrolling user (none once scrubbed).
pub(crate) fn shown_username(state: &UserState) -> Option<Username> {
    state.identity.username.clone()
}
