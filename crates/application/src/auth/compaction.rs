//! Bounded auth housekeeping (design § Compaction): expired credentials, leftovers of deleted
//! users (rows written concurrently elsewhere after the delete), and audit events past
//! retention. Any node may run it: every delete is idempotent and no key is ever reused.

use super::AuthCore;
use crate::AppError;
use crate::errors::read_error;
use meshuptime_domain::auth::{CredentialKind, UserChange, UserState, UserStatus};
use meshuptime_domain::time::TimestampMs;
use meshuptime_observability::names::AUTH_COMPACTED_TOTAL;
use meshuptime_storage::{AuthWrite, MAX_AUTH_BATCH};
use rand::RngExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Rows removed per run at most.
pub const AUTH_COMPACTION_BUDGET: usize = 1000;
/// Expired credentials are kept this long so lists can still show them as expired.
const EXPIRED_GRACE_MS: i64 = 24 * 3_600_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AuthCompactionReport {
    pub expired_credentials: usize,
    pub deleted_user_rows: usize,
    pub audit_events: usize,
}

pub struct AuthCompactor {
    core: Arc<AuthCore>,
}

impl AuthCompactor {
    pub fn new(core: Arc<AuthCore>) -> AuthCompactor {
        AuthCompactor { core }
    }

    async fn delete(&self, writes: Vec<AuthWrite>, kind: &'static str) -> Result<usize, AppError> {
        let n = writes.len();
        for chunk in writes.chunks(MAX_AUTH_BATCH) {
            self.core.apply(chunk, "auth-compaction").await?;
        }
        metrics::counter!(AUTH_COMPACTED_TOTAL, "kind" => kind).increment(n as u64);
        Ok(n)
    }

    /// Rows a deleted user no longer needs: credentials, passkeys, and every event except
    /// its status and cutoffs (which keep it deleted and its old credentials dead).
    async fn leftovers(
        &self,
        state: &UserState,
        budget: usize,
    ) -> Result<Vec<AuthWrite>, AppError> {
        let id = state.identity.user_id;
        let mut out = Vec::new();
        for kind in CredentialKind::ALL {
            out.extend(
                self.core
                    .users
                    .credentials_for_user(id, kind)
                    .await
                    .map_err(read_error)?
                    .into_iter()
                    .filter_map(Result::ok)
                    .map(|c| AuthWrite::DeleteCredential(c.credential_id)),
            );
        }
        out.extend(
            self.core
                .users
                .passkeys_for_user(id)
                .await
                .map_err(read_error)?
                .into_iter()
                .filter_map(Result::ok)
                .map(|p| AuthWrite::DeletePasskey(p.passkey_id)),
        );
        out.extend(
            self.core
                .events(&[id])
                .await?
                .into_iter()
                .filter(|e| {
                    !matches!(
                        e.change,
                        UserChange::Status(_)
                            | UserChange::SessionsRevokedBefore(_)
                            | UserChange::CredentialsRevokedBefore(_)
                    )
                })
                .map(|e| AuthWrite::DeleteUserEvent(e.event_id)),
        );
        out.truncate(budget);
        Ok(out)
    }

    pub async fn run_once(&self, budget: usize) -> Result<AuthCompactionReport, AppError> {
        let now = self.core.now();
        let mut report = AuthCompactionReport::default();
        let mut left = budget;

        let expired = self
            .core
            .users
            .expired_credentials(
                TimestampMs(now.0.saturating_sub(EXPIRED_GRACE_MS)),
                u32::try_from(left).unwrap_or(u32::MAX),
            )
            .await
            .map_err(read_error)?;
        report.expired_credentials = self
            .delete(
                expired
                    .into_iter()
                    .map(AuthWrite::DeleteCredential)
                    .collect(),
                "credential",
            )
            .await?;
        left = left.saturating_sub(report.expired_credentials);

        let mut after = None;
        while left > 0 {
            let page = self
                .core
                .users
                .list_users(after.clone(), 200)
                .await
                .map_err(read_error)?;
            let full = page.rows.len() == 200;
            let identities: Vec<_> = page.rows.into_iter().filter_map(Result::ok).collect();
            let ids: Vec<_> = identities.iter().map(|i| i.user_id).collect();
            let events = self.core.events(&ids).await?;
            for identity in identities {
                let state = UserState::reduce(identity, &events);
                if state.status != UserStatus::Deleted || left == 0 {
                    continue;
                }
                let rows = self.leftovers(&state, left).await?;
                let n = self.delete(rows, "deleted_user_row").await?;
                report.deleted_user_rows += n;
                left = left.saturating_sub(n);
            }
            if !full {
                break;
            }
            after = page.last_key;
        }

        if left > 0 {
            let retention =
                i64::try_from(self.core.settings.audit_retention.as_millis()).unwrap_or(i64::MAX);
            let old = self
                .core
                .audit_log
                .audit_before(
                    TimestampMs(now.0.saturating_sub(retention)),
                    u32::try_from(left).unwrap_or(u32::MAX),
                )
                .await
                .map_err(read_error)?;
            report.audit_events = self
                .delete(
                    old.into_iter().map(AuthWrite::DeleteAudit).collect(),
                    "audit",
                )
                .await?;
        }
        Ok(report)
    }
}

/// Runs `run_once` every `every` (±10% jitter) until `cancel` fires.
pub fn spawn_auth_compaction(
    compactor: Arc<AuthCompactor>,
    every: Duration,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let wait = every.mul_f64(rand::rng().random_range(0.9..=1.1));
            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(wait) => {}
            }
            tokio::select! {
                () = cancel.cancelled() => break,
                result = compactor.run_once(AUTH_COMPACTION_BUDGET) => match result {
                    Ok(r) if r == AuthCompactionReport::default() => tracing::debug!("auth compaction: nothing to delete"),
                    Ok(r) => tracing::info!(expired = r.expired_credentials, deleted_user_rows = r.deleted_user_rows, audit = r.audit_events, "auth compaction"),
                    Err(e) => tracing::warn!(error = %e, "auth compaction failed; retrying next run"),
                },
            }
        }
    })
}
