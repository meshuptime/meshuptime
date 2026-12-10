//! First-run setup without a CLI (design 2026-12-07, § 3): the bootstrap token creates the
//! first administrator and an enrollment link that, once finished, revokes that token.
//!
//! Every rule is evaluated on this node's replica. Setup is open until any user of any role has
//! a passkey. A username is new (create), or belongs to an administrator that setup created and
//! that has no passkey yet (issue a fresh link, so a failed ceremony or a reloaded page resumes),
//! or belongs to someone else (`username-taken`).
//!
//! "Created by setup" is recorded on the user's identity row, which is never deleted: its
//! `created_op` is the operation of `POST /api/v1/setup` by the bootstrap actor for that
//! username. The enrollment row cannot carry it alone: compaction deletes expired links.

use super::users::{Creation, profile_error};
use super::{AuditContext, AuthCore, EnrollmentIssued, Principal, UserService, UserView};
use crate::errors::read_error;
use crate::{AppError, RequestContext, op_id};
use meshuptime_domain::auth::{Profile, Role, UserState, Username};
use meshuptime_domain::ids::{OperationId, PrincipalId, UserId};
use std::sync::Arc;
use uuid::Uuid;

/// The route whose operation marks a user as created by setup.
const SETUP_ROUTE: &str = "/api/v1/setup";

/// The administrator setup created or resumed, and their one live enrollment link.
#[derive(Clone, Debug)]
pub struct SetupOutcome {
    pub user: UserView,
    pub enrollment: EnrollmentIssued,
}

pub struct SetupService {
    core: Arc<AuthCore>,
    users: UserService,
}

impl SetupService {
    pub fn new(core: Arc<AuthCore>) -> SetupService {
        SetupService {
            users: UserService::new(core.clone()),
            core,
        }
    }

    /// The operation recorded on every user setup creates under `username`. The same on every
    /// node, and no other route's request can produce it (the route is part of the material).
    fn marker(&self, username: &Username) -> Result<OperationId, AppError> {
        op_id(&RequestContext {
            principal: PrincipalId::bootstrap(),
            node_id: self.core.node_id,
            idempotency_key: Some(username.as_str().to_string()),
            method: "POST",
            route: SETUP_ROUTE,
        })
        .ok_or_else(|| AppError::Internal("setup marker: no operation id".into()))
    }

    /// Creates the first administrator, `username`, with an enrollment link that retires the
    /// calling bootstrap credential; or, for an administrator setup created that has no passkey
    /// yet, issues a fresh link (the earlier one stops working) and leaves the account as it is.
    /// Either way the link retires the credential of this call, the one the caller holds.
    ///
    /// Only [`Principal::Bootstrap`] may call it: anonymous callers are `Unauthenticated`, any
    /// other credential `BootstrapRequired`. `Conflict` `setup-complete` once any passkey exists,
    /// `username-taken` when the username is someone else's.
    pub async fn setup(
        &self,
        actor: &Principal,
        username: &str,
        display_name: Option<&str>,
        ctx: &AuditContext,
    ) -> Result<SetupOutcome, AppError> {
        let caller = match actor {
            Principal::Bootstrap { credential_id } => *credential_id,
            Principal::Anonymous => return Err(AppError::Unauthenticated),
            Principal::Cli | Principal::User(_) | Principal::Token(_) => {
                return Err(AppError::BootstrapRequired);
            }
        };
        let username = Username::parse(username).map_err(|e| AppError::InvalidInput {
            field: "username",
            message: e.to_string(),
        })?;
        let profile = Profile {
            display_name: display_name.map(str::to_string),
            email: None,
        };
        profile.validate().map_err(|e| profile_error(&e))?;
        let marker = self.marker(&username)?;
        // Two setups of one username on this node, and a create of it through `POST /users`,
        // run one at a time (the user service takes the same lock): the later one sees what the
        // earlier wrote, so they leave one administrator and one live link. A passkey finish
        // does not take this lock: one landing between the `any_passkey` check and the re-issue
        // below gives an administrator who already has a passkey a fresh link, which is
        // accepted, since the caller held a token that may mint links anyway.
        let _guard = self
            .core
            .locks
            .lock(&format!("username:{}", username.as_str()))
            .await;
        if self.core.users.any_passkey().await.map_err(read_error)? {
            return Err(AppError::Conflict {
                code: "setup-complete",
            });
        }
        let namesakes = self.users.live_namesakes(&username).await?;
        // Two namesakes (made on two nodes before replication) resume the earlier.
        let Some(first) = namesakes
            .iter()
            .min_by_key(|s| (s.identity.created_at, s.identity.user_id.to_string()))
        else {
            let (user, enrollment) = self
                .users
                .insert_user(
                    actor,
                    Creation {
                        id: UserId::from_uuid(Uuid::now_v7()),
                        username,
                        role: Role::Admin,
                        profile,
                        op: Some(marker),
                        retires: Some(caller),
                        via: Some("setup"),
                    },
                    ctx,
                )
                .await?;
            return Ok(SetupOutcome { user, enrollment });
        };
        // No passkey exists here (checked above), so none of them has one. Setup resumes only
        // active administrators it created itself.
        let resumable = |s: &UserState| {
            s.identity.created_op.as_ref() == Some(&marker)
                && s.is_active()
                && s.role == Some(Role::Admin)
        };
        if !namesakes.iter().all(resumable) {
            return Err(AppError::Conflict {
                code: "username-taken",
            });
        }
        let enrollment = self
            .users
            .reissue_enrollment(actor, first.identity.user_id, Some(caller), ctx)
            .await?;
        Ok(SetupOutcome {
            user: UserView::of(first),
            enrollment,
        })
    }
}
