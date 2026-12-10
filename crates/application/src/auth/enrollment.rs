//! Enrollment: a one-time token (issued by an admin or the CLI) lets its holder register a
//! passkey for that user, which also signs them in (design § Passkeys).

use super::core::{Ceremony, details};
use super::passkeys::{passkey_name, shown_username};
use super::{AuditContext, AuthService};
use crate::AppError;
use crate::errors::read_error;
use meshuptime_auth::token;
use meshuptime_domain::auth::{
    AuditAction, AuditTargetKind, CredentialKind, CredentialRecord, UserState, Username,
};
use meshuptime_domain::ids::CredentialId;
use meshuptime_storage::AuthWrite;
use serde_json::Value;
use std::time::Instant;

/// Registration options for an enrollment, with the account it enrolls.
#[derive(Clone, Debug, PartialEq)]
pub struct EnrollmentStart {
    pub ceremony_id: String,
    pub options: Value,
    pub username: Option<Username>,
    pub display_name: Option<String>,
}

fn invalid(reason: &str) -> AppError {
    tracing::info!(reason, "enrollment token rejected");
    AppError::EnrollmentInvalid
}

impl AuthService {
    /// The enrollment credential and its active user, or `EnrollmentInvalid`.
    async fn usable_enrollment(
        &self,
        id: CredentialId,
        presented: Option<&str>,
    ) -> Result<(CredentialRecord, UserState), AppError> {
        let record = match self
            .core
            .users
            .get_credential(id)
            .await
            .map_err(read_error)?
        {
            Some(Ok(r)) if r.kind == CredentialKind::Enrollment => r,
            _ => return Err(invalid("unknown or consumed")),
        };
        if presented.is_some_and(|t| !token::matches(t, &record.secret_hash)) {
            return Err(invalid("secret mismatch"));
        }
        if record.is_expired(self.core.now()) {
            return Err(invalid("expired"));
        }
        let Some(owner) = record.user_id else {
            return Err(invalid("no owner"));
        };
        let Some(state) = self.core.user_state(owner).await? else {
            return Err(invalid("unknown user"));
        };
        if !state.is_active() || state.role.is_none() || !state.credential_valid(record.created_at)
        {
            return Err(invalid("user not active or token revoked"));
        }
        Ok((record, state))
    }

    pub async fn start_enrollment(
        &self,
        presented: &str,
        now: Instant,
    ) -> Result<EnrollmentStart, AppError> {
        self.core.rp()?;
        let Some(parsed) = token::parse(presented).filter(|p| p.kind == CredentialKind::Enrollment)
        else {
            return Err(invalid("malformed"));
        };
        let (record, state) = self
            .usable_enrollment(parsed.credential_id, Some(presented))
            .await?;
        let (options, reg) = self.registration_options(&state).await?;
        let ceremony_id = self.core.begin_ceremony(
            Ceremony::Enrollment {
                state: reg,
                enrollment: record.credential_id,
                user: state.identity.user_id,
            },
            now,
        )?;
        Ok(EnrollmentStart {
            ceremony_id,
            options,
            username: shown_username(&state),
            display_name: state.profile.display_name.clone(),
        })
    }

    /// Registers the passkey, consumes the token and opens a session, in one batch.
    pub async fn finish_enrollment(
        &self,
        ceremony_id: &str,
        response: &Value,
        passkey: &str,
        ctx: &AuditContext,
        now: Instant,
    ) -> Result<super::SessionIssued, AppError> {
        let name = passkey_name(passkey)?;
        self.core.rp()?;
        let Some(Ceremony::Enrollment {
            state,
            enrollment,
            user,
        }) = self.core.take_ceremony(ceremony_id, now)
        else {
            return Err(AppError::CeremonyExpired);
        };
        // One link, one passkey: concurrent finishes for the same link serialize here, and the
        // re-check below sees what the first one consumed.
        let _guard = self
            .core
            .locks
            .lock(&format!("enrollment:{enrollment}"))
            .await;
        // Re-check: the token may have been consumed or revoked since the ceremony began.
        let (consumed, account) = self.usable_enrollment(enrollment, None).await?;
        if account.identity.user_id != user {
            return Err(invalid("token changed owner"));
        }
        let record = self.verified_passkey(user, response, &state, name).await?;
        let Some(role) = account.role else {
            return Err(invalid("user has no role"));
        };
        let session = self.core.new_session(&account, role);
        let registered = self.core.audit(
            session.principal.principal_id(),
            AuditAction::PasskeyRegistered,
            (AuditTargetKind::Passkey, record.passkey_id.to_string()),
            details([
                ("user_id", Value::from(user.to_string())),
                ("via", Value::from("enrollment")),
            ]),
            ctx,
        );
        let signed_in = self.session_audit(&session, ctx);
        let mut writes = vec![
            AuthWrite::InsertPasskey(record),
            AuthWrite::DeleteCredential(enrollment),
            AuthWrite::InsertCredential(session.record.clone()),
            AuthWrite::InsertAudit(registered),
            AuthWrite::InsertAudit(signed_in),
        ];
        // A setup enrollment completes first-run setup: it revokes, in the same batch, the
        // bootstrap credential recorded on the row just consumed, and never any other. (A
        // revocation mark cannot be undone, and a wrong id would make that credential an invalid
        // row on every node.) The credential may not have replicated here yet: the mark then
        // waits for it.
        if let Some(retired) = consumed.retires {
            writes.push(AuthWrite::RevokeCredential {
                id: retired,
                at: self.core.now(),
            });
            writes.push(AuthWrite::InsertAudit(self.core.audit(
                session.principal.principal_id(),
                AuditAction::TokenRevoked,
                (AuditTargetKind::Credential, retired.to_string()),
                details([
                    ("kind", Value::from("bootstrap")),
                    ("user_id", Value::Null),
                    ("via", Value::from("setup")),
                ]),
                ctx,
            )));
        }
        self.core
            .apply(&writes, session.record.credential_id)
            .await?;
        Ok(self.session_issued(session))
    }
}
