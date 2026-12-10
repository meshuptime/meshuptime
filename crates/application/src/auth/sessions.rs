//! Ending sessions: logout and "sign out everywhere".

use super::core::details;
use super::{AuditContext, AuthService, AuthVia, Principal, UserPrincipal};
use crate::AppError;
use crate::errors::read_error;
use meshuptime_domain::auth::{
    AuditAction, AuditTargetKind, CredentialKind, Scope, UserChange, UserEvent, next_user_clock,
};
use meshuptime_domain::ids::{UserEventId, UserId};
use meshuptime_domain::monitor::Author;
use meshuptime_storage::{AuthWrite, MAX_AUTH_BATCH};
use serde_json::Value;
use uuid::Uuid;

impl AuthService {
    /// Ends the caller's own session (deletes the row).
    pub async fn logout(&self, caller: &UserPrincipal, ctx: &AuditContext) -> Result<(), AppError> {
        let AuthVia::Session { credential_id, .. } = caller.via else {
            return Err(AppError::SessionRequired);
        };
        let audit = self.core.audit(
            caller.principal_id(),
            AuditAction::SessionEnded,
            (AuditTargetKind::Credential, credential_id.to_string()),
            details([]),
            ctx,
        );
        self.core
            .apply(
                &[
                    AuthWrite::DeleteCredential(credential_id),
                    AuthWrite::InsertAudit(audit),
                ],
                credential_id,
            )
            .await
    }

    /// Signs `user` out everywhere: a `sessions_revoked_before = now` event (catches sessions
    /// not yet replicated here) plus deleting every session row this node can see (catches
    /// sessions stamped by a node whose clock runs ahead).
    pub async fn revoke_sessions(
        &self,
        actor: &Principal,
        user: UserId,
        ctx: &AuditContext,
    ) -> Result<(), AppError> {
        if actor.user().is_some_and(|u| u.user_id == user) {
            actor.require_session()?;
        } else {
            actor.require(Scope::UsersWrite)?;
        }
        if self.core.identity(user).await?.is_none() {
            return Err(AppError::NotFound);
        }
        let now = self.core.now();
        let events = self.core.events(&[user]).await?;
        let clock = next_user_clock(&events, now)
            .map_err(|e| AppError::Internal(format!("user clock: {e}")))?;
        let cutoff = UserEvent {
            event_id: UserEventId::from_uuid(Uuid::now_v7()),
            user_id: user,
            clock,
            change: UserChange::SessionsRevokedBefore(now),
            author: Author {
                node_id: self.core.node_id,
                principal: actor.actor_id(),
            },
            created_at: now,
        };
        let audit = self.core.audit(
            actor.actor_id(),
            AuditAction::SessionsRevoked,
            (AuditTargetKind::User, user.to_string()),
            details([("revoked_before", Value::from(now.0))]),
            ctx,
        );
        let sessions = self
            .core
            .users
            .credentials_for_user(user, CredentialKind::Session)
            .await
            .map_err(read_error)?;
        let mut deletes = sessions
            .into_iter()
            .filter_map(Result::ok)
            .map(|s| AuthWrite::DeleteCredential(s.credential_id));
        let mut first = vec![
            AuthWrite::InsertUserEvent(cutoff),
            AuthWrite::InsertAudit(audit),
        ];
        first.extend(deletes.by_ref().take(MAX_AUTH_BATCH - first.len()));
        self.core.apply(&first, user).await?;
        loop {
            let batch: Vec<AuthWrite> = deletes.by_ref().take(MAX_AUTH_BATCH).collect();
            if batch.is_empty() {
                return Ok(());
            }
            self.core.apply(&batch, user).await?;
        }
    }
}
