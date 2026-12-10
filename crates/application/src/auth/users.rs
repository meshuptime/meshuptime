//! User administration (design § Users and their state): create with an enrollment token,
//! change role, status and profile, delete (terminal; erases personal data), re-enroll, and
//! the administrator's views of tokens and the audit log.

use super::core::details;
use super::{AuditContext, AuthCore, Principal, TokenKind, TokenView, parse_token_cursor};
use crate::errors::read_error;
use crate::{AppError, RequestContext, keyed_user_id, op_id};
use meshuptime_auth::token;
use meshuptime_domain::auth::{
    AuditAction, AuditEvent, AuditTargetKind, AuthDomainError, CredentialKind, CredentialRecord,
    Profile, Role, Scope, UserChange, UserEvent, UserIdentity, UserState, UserStatus, Username,
    next_user_clock,
};
use meshuptime_domain::ids::{
    CredentialId, OperationId, PasskeyId, PrincipalId, UserEventId, UserId,
};
use meshuptime_domain::monitor::Author;
use meshuptime_domain::time::TimestampMs;
use meshuptime_observability::names::AUDIT_LABEL_FAILURES_TOTAL;
use meshuptime_storage::{AuditKey, AuthWrite, MAX_AUTH_BATCH, StorageError};
use secrecy::SecretString;
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewUser {
    pub username: String,
    pub role: Role,
    pub profile: Profile,
}

/// A validated user to write ([`UserService::insert_user`]).
pub(crate) struct Creation {
    pub id: UserId,
    pub username: Username,
    pub role: Role,
    pub profile: Profile,
    /// Recorded on the identity row: a keyed request's operation, or first-run setup's marker.
    pub op: Option<OperationId>,
    /// Stamped on the enrollment: the bootstrap credential that finishing it revokes.
    pub retires: Option<CredentialId>,
    /// How the user was created, as the `via` detail of its `user.created` audit event.
    pub via: Option<&'static str>,
}

/// Fields to change; `None` leaves a field as it is. `profile` replaces the whole profile;
/// `display_name` and `email` then change one field each (`Some(None)` clears it), merged with
/// the stored profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserPatch {
    pub role: Option<Role>,
    /// `Active` or `Disabled` (deletion is `delete_user`).
    pub status: Option<UserStatus>,
    pub profile: Option<Profile>,
    pub display_name: Option<Option<String>>,
    pub email: Option<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserView {
    pub id: UserId,
    /// `None` once a deletion scrubbed it.
    pub username: Option<Username>,
    pub display_name: Option<String>,
    pub email: Option<String>,
    pub role: Option<Role>,
    pub status: UserStatus,
    pub created_at: TimestampMs,
}

impl UserView {
    pub fn of(s: &UserState) -> UserView {
        UserView {
            id: s.identity.user_id,
            username: s.identity.username.clone(),
            display_name: s.profile.display_name.clone(),
            email: s.profile.email.clone(),
            role: s.role,
            status: s.status,
            created_at: s.identity.created_at,
        }
    }
}

/// A one-time enrollment token; the secret is only ever returned here.
#[derive(Clone, Debug)]
pub struct EnrollmentIssued {
    pub token: SecretString,
    pub expires_at: TimestampMs,
}

#[derive(Clone, Debug)]
pub struct UserCreated {
    pub user: UserView,
    /// `None` on an idempotent replay (the original token cannot be shown again).
    pub enrollment: Option<EnrollmentIssued>,
    pub created: bool,
}

/// The current names of the things a page of audit events acted on, resolved when the page is
/// read. Nothing here is stored in the log: user deletion erases personal data, and a username
/// copied into an insert-only row would outlive it.
#[derive(Clone, Debug, Default)]
pub struct AuditLabels {
    targets: HashMap<(String, String), String>,
    actors: HashMap<String, String>,
}

impl AuditLabels {
    /// The label of the target `(kind, id)`, as recorded on the event (`user`, `credential` or
    /// `passkey`); `None` when it no longer exists, was erased or may not be shown to the caller.
    pub fn get(&self, kind: &str, id: &str) -> Option<&str> {
        self.targets
            .get(&(kind.to_string(), id.to_string()))
            .map(String::as_str)
    }

    /// The current name of an actor: a `user:<id>` actor's username (needs `users:read`) or a
    /// `token:<id>` actor's token name (needs `tokens:read`); `None` for `bootstrap-admin`, `cli`,
    /// erased users, revoked tokens and callers without the scope.
    pub fn actor(&self, actor: &str) -> Option<&str> {
        self.actors.get(actor).map(String::as_str)
    }
}

pub struct UserService {
    core: Arc<AuthCore>,
}

pub(crate) fn profile_error(e: &AuthDomainError) -> AppError {
    let message = e.to_string();
    let field = if message.contains("display_name") {
        "display_name"
    } else {
        "email"
    };
    AppError::InvalidInput { field, message }
}

fn clock_error(e: impl std::fmt::Display) -> AppError {
    AppError::Internal(format!("user clock: {e}"))
}

/// Splits `writes` into batches the store accepts, keeping `first` together in the first.
fn batches(first: Vec<AuthWrite>, rest: Vec<AuthWrite>) -> Vec<Vec<AuthWrite>> {
    let mut out = Vec::new();
    let mut current = first;
    for w in rest {
        if current.len() >= MAX_AUTH_BATCH {
            out.push(std::mem::take(&mut current));
        }
        current.push(w);
    }
    out.push(current);
    out
}

impl UserService {
    pub fn new(core: Arc<AuthCore>) -> UserService {
        UserService { core }
    }

    fn event(
        &self,
        actor: &Principal,
        user: UserId,
        clock: meshuptime_domain::time::RevisionClock,
        change: UserChange,
    ) -> UserEvent {
        UserEvent {
            event_id: UserEventId::from_uuid(Uuid::now_v7()),
            user_id: user,
            clock,
            change,
            author: Author {
                node_id: self.core.node_id,
                principal: actor.actor_id(),
            },
            created_at: self.core.now(),
        }
    }

    /// Reduced states of these identities, with their events read in one batched query.
    async fn states(&self, identities: Vec<UserIdentity>) -> Result<Vec<UserState>, AppError> {
        let ids: Vec<UserId> = identities.iter().map(|i| i.user_id).collect();
        let events = self.core.events(&ids).await?;
        Ok(identities
            .into_iter()
            .map(|i| UserState::reduce(i, &events))
            .collect())
    }

    async fn loaded(&self, id: UserId) -> Result<(UserState, Vec<UserEvent>), AppError> {
        let identity = self.core.identity(id).await?.ok_or(AppError::NotFound)?;
        let events = self.core.events(&[id]).await?;
        Ok((UserState::reduce(identity, &events), events))
    }

    /// Every user this node knows (best-effort views such as the last-admin guard).
    async fn all_states(&self) -> Result<Vec<UserState>, AppError> {
        let mut out = Vec::new();
        let mut after = None;
        loop {
            let page = self
                .core
                .users
                .list_users(after.clone(), 200)
                .await
                .map_err(read_error)?;
            let full = page.rows.len() == 200;
            let identities: Vec<UserIdentity> =
                page.rows.into_iter().filter_map(Result::ok).collect();
            out.extend(self.states(identities).await?);
            if !full {
                return Ok(out);
            }
            after = page.last_key;
        }
    }

    async fn other_active_admins(&self, id: UserId) -> Result<usize, AppError> {
        Ok(self
            .all_states()
            .await?
            .iter()
            .filter(|s| s.identity.user_id != id && s.is_active() && s.role == Some(Role::Admin))
            .count())
    }

    /// A new enrollment row for `user`. `retires` names the bootstrap credential that finishing
    /// it revokes (first-run setup only).
    fn enrollment(
        &self,
        actor: &Principal,
        user: UserId,
        retires: Option<CredentialId>,
    ) -> (CredentialRecord, token::IssuedToken) {
        let now = self.core.now();
        let id = CredentialId::from_uuid(Uuid::now_v7());
        let issued = token::issue(CredentialKind::Enrollment, id);
        let ttl = i64::try_from(self.core.settings.enrollment_ttl.as_millis()).unwrap_or(i64::MAX);
        let record = CredentialRecord {
            credential_id: id,
            user_id: Some(user),
            kind: CredentialKind::Enrollment,
            name: String::new(),
            secret_hash: issued.hash.clone(),
            scopes: vec![],
            created_at: now,
            expires_at: Some(TimestampMs(now.0.saturating_add(ttl))),
            revoked_at: None,
            retires,
            created_by_node: self.core.node_id,
            created_by: actor.actor_id(),
        };
        (record, issued)
    }

    fn enrollment_audit(
        &self,
        actor: &Principal,
        record: &CredentialRecord,
        ctx: &AuditContext,
    ) -> AuditEvent {
        let mut fields = details([
            (
                "credential_id",
                Value::from(record.credential_id.to_string()),
            ),
            (
                "expires_at",
                Value::from(record.expires_at.map_or(0, |t| t.0)),
            ),
        ]);
        if let Some(retires) = record.retires {
            fields.insert("retires".into(), Value::from(retires.to_string()));
        }
        self.core.audit(
            actor.actor_id(),
            AuditAction::EnrollmentCreated,
            (
                AuditTargetKind::User,
                record.user_id.map_or_else(String::new, |u| u.to_string()),
            ),
            fields,
            ctx,
        )
    }

    /// Non-deleted users named `username`, reduced (normally one; uniqueness is best-effort).
    pub(crate) async fn live_namesakes(
        &self,
        username: &Username,
    ) -> Result<Vec<UserState>, AppError> {
        let namesakes: Vec<UserIdentity> = self
            .core
            .users
            .users_by_username(username)
            .await
            .map_err(read_error)?
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        Ok(self
            .states(namesakes)
            .await?
            .into_iter()
            .filter(|s| s.status != UserStatus::Deleted)
            .collect())
    }

    /// Creates a user and an enrollment token. `Idempotency-Key` (in `request`) makes the user
    /// id deterministic; a replay returns the user without a new token.
    pub async fn create_user(
        &self,
        actor: &Principal,
        req: NewUser,
        request: &RequestContext,
        ctx: &AuditContext,
    ) -> Result<UserCreated, AppError> {
        actor.require(Scope::UsersWrite)?;
        let now = self.core.now();
        actor.require_minting(now, self.core.settings.recent_auth)?;
        let username = Username::parse(&req.username).map_err(|e| AppError::InvalidInput {
            field: "username",
            message: e.to_string(),
        })?;
        req.profile.validate().map_err(|e| profile_error(&e))?;
        let op = op_id(request);
        let keyed = keyed_user_id(request);
        // A retry racing its original, and two creates of one username, serialize here (always
        // in this order: key, then username).
        let _key_guard = match keyed {
            Some(id) => Some(self.core.locks.lock(&format!("user-key:{id}")).await),
            None => None,
        };
        let _name_guard = self
            .core
            .locks
            .lock(&format!("username:{}", username.as_str()))
            .await;
        if let Some(id) = keyed
            && let Some(identity) = self.core.identity(id).await?
        {
            let events = self.core.events(&[id]).await?;
            let state = UserState::reduce(identity, &events);
            if state.status == UserStatus::Deleted {
                return Err(AppError::UserDeleted);
            }
            if state.identity.username.as_ref() != Some(&username)
                || state.identity.created_op != op
            {
                return Err(AppError::IdempotencyKeyReused);
            }
            return Ok(UserCreated {
                user: UserView::of(&state),
                enrollment: None,
                created: false,
            });
        }
        if !self.live_namesakes(&username).await?.is_empty() {
            return Err(AppError::Conflict {
                code: "username-taken",
            });
        }
        let (user, enrollment) = self
            .insert_user(
                actor,
                Creation {
                    id: keyed.unwrap_or_else(|| UserId::from_uuid(Uuid::now_v7())),
                    username,
                    role: req.role,
                    profile: req.profile,
                    op,
                    retires: None,
                    via: None,
                },
                ctx,
            )
            .await?;
        Ok(UserCreated {
            user,
            enrollment: Some(enrollment),
            created: true,
        })
    }

    /// Writes a new user, its first events, its enrollment and their audit events in one batch.
    /// The caller has checked the actor, validated the input, holds the username's lock and
    /// found the username free.
    pub(crate) async fn insert_user(
        &self,
        actor: &Principal,
        c: Creation,
        ctx: &AuditContext,
    ) -> Result<(UserView, EnrollmentIssued), AppError> {
        let now = self.core.now();
        let id = c.id;
        let identity = UserIdentity {
            user_id: id,
            username: Some(c.username),
            created_at: now,
            created_by_node: self.core.node_id,
            created_by: actor.actor_id(),
            created_op: c.op,
        };
        let clock = next_user_clock(&[], now).map_err(clock_error)?;
        let mut events = vec![
            self.event(actor, id, clock, UserChange::Role(c.role)),
            self.event(actor, id, clock, UserChange::Status(UserStatus::Active)),
        ];
        if c.profile != Profile::default() {
            events.push(self.event(actor, id, clock, UserChange::Profile(c.profile)));
        }
        let (enrollment, issued) = self.enrollment(actor, id, c.retires);
        let mut fields = details([("role", Value::from(c.role.as_str()))]);
        if let Some(via) = c.via {
            fields.insert("via".into(), Value::from(via));
        }
        let created = self.core.audit(
            actor.actor_id(),
            AuditAction::UserCreated,
            (AuditTargetKind::User, id.to_string()),
            fields,
            ctx,
        );
        let enrolled = self.enrollment_audit(actor, &enrollment, ctx);
        let mut writes = vec![AuthWrite::InsertUser(identity.clone())];
        writes.extend(events.iter().cloned().map(AuthWrite::InsertUserEvent));
        writes.push(AuthWrite::InsertCredential(enrollment.clone()));
        writes.push(AuthWrite::InsertAudit(created));
        writes.push(AuthWrite::InsertAudit(enrolled));
        self.core.apply(&writes, id).await?;
        let state = UserState::reduce(identity, &events);
        Ok((
            UserView::of(&state),
            EnrollmentIssued {
                token: issued.plaintext,
                expires_at: enrollment.expires_at.unwrap_or(now),
            },
        ))
    }

    pub async fn get_user(&self, actor: &Principal, id: UserId) -> Result<UserView, AppError> {
        actor.require(Scope::UsersRead)?;
        Ok(UserView::of(&self.loaded(id).await?.0))
    }

    /// Non-deleted users named `username` (normally one; uniqueness is best-effort).
    pub async fn users_named(
        &self,
        actor: &Principal,
        username: &str,
    ) -> Result<Vec<UserView>, AppError> {
        actor.require(Scope::UsersRead)?;
        let username = Username::parse(username).map_err(|e| AppError::InvalidInput {
            field: "username",
            message: e.to_string(),
        })?;
        Ok(self
            .live_namesakes(&username)
            .await?
            .iter()
            .map(UserView::of)
            .collect())
    }

    /// A page of users in id order; deleted users are skipped unless asked for. The cursor
    /// follows the rows scanned, so a page can be shorter than `limit`.
    pub async fn list_users(
        &self,
        actor: &Principal,
        after: Option<String>,
        limit: u32,
        include_deleted: bool,
    ) -> Result<(Vec<UserView>, Option<String>), AppError> {
        actor.require(Scope::UsersRead)?;
        let page = self
            .core
            .users
            .list_users(after, limit)
            .await
            .map_err(read_error)?;
        let full = page.rows.len() == limit as usize;
        let identities: Vec<UserIdentity> = page.rows.into_iter().filter_map(Result::ok).collect();
        let views = self
            .states(identities)
            .await?
            .iter()
            .filter(|s| include_deleted || s.status != UserStatus::Deleted)
            .map(UserView::of)
            .collect();
        Ok((views, if full { page.last_key } else { None }))
    }

    pub async fn update_user(
        &self,
        actor: &Principal,
        id: UserId,
        patch: UserPatch,
        ctx: &AuditContext,
    ) -> Result<UserView, AppError> {
        actor.require(Scope::UsersWrite)?;
        let now = self.core.now();
        if patch.role.is_some() || patch.status.is_some() {
            actor.require_recent(now, self.core.settings.recent_auth)?;
        }
        if patch.status == Some(UserStatus::Deleted) {
            return Err(AppError::InvalidInput {
                field: "status",
                message: "must be active or disabled (delete the user instead)".into(),
            });
        }
        let (state, events) = self.loaded(id).await?;
        if state.status == UserStatus::Deleted {
            return Err(AppError::UserDeleted);
        }
        let edits_profile =
            patch.profile.is_some() || patch.display_name.is_some() || patch.email.is_some();
        let new_profile = if edits_profile {
            let mut p = patch
                .profile
                .clone()
                .unwrap_or_else(|| state.profile.clone());
            if let Some(display_name) = patch.display_name.clone() {
                p.display_name = display_name;
            }
            if let Some(email) = patch.email.clone() {
                p.email = email;
            }
            p.validate().map_err(|e| profile_error(&e))?;
            Some(p)
        } else {
            None
        };
        let demotes = state.is_active()
            && state.role == Some(Role::Admin)
            && (patch.role.is_some_and(|r| r != Role::Admin)
                || patch.status == Some(UserStatus::Disabled));
        if demotes && self.other_active_admins(id).await? == 0 {
            return Err(AppError::Conflict { code: "last-admin" });
        }
        let clock = next_user_clock(&events, now).map_err(clock_error)?;
        let disables =
            patch.status == Some(UserStatus::Disabled) && state.status != UserStatus::Disabled;
        let mut changes = Vec::new();
        let mut changed = Map::new();
        if let Some(role) = patch.role.filter(|r| Some(*r) != state.role) {
            changed.insert(
                "role".into(),
                serde_json::json!({"from": state.role.map(Role::as_str), "to": role.as_str()}),
            );
            changes.push(UserChange::Role(role));
        }
        if let Some(status) = patch.status.filter(|s| *s != state.status) {
            changed.insert(
                "status".into(),
                serde_json::json!({"from": state.status.as_str(), "to": status.as_str()}),
            );
            changes.push(UserChange::Status(status));
            if status == UserStatus::Disabled {
                changes.push(UserChange::CredentialsRevokedBefore(now));
            }
        }
        if let Some(profile) = new_profile.filter(|p| *p != state.profile) {
            let mut fields = Vec::new();
            if profile.display_name != state.profile.display_name {
                fields.push(Value::from("display_name"));
            }
            if profile.email != state.profile.email {
                fields.push(Value::from("email"));
            }
            changed.insert("profile".into(), Value::Array(fields));
            changes.push(UserChange::Profile(profile));
        }
        if changes.is_empty() {
            return Ok(UserView::of(&state));
        }
        let new_events: Vec<UserEvent> = changes
            .into_iter()
            .map(|c| self.event(actor, id, clock, c))
            .collect();
        let audit = self.core.audit(
            actor.actor_id(),
            AuditAction::UserUpdated,
            (AuditTargetKind::User, id.to_string()),
            changed,
            ctx,
        );
        let mut writes: Vec<AuthWrite> = new_events
            .iter()
            .cloned()
            .map(AuthWrite::InsertUserEvent)
            .collect();
        writes.push(AuthWrite::InsertAudit(audit));
        // Disabling also deletes every credential row this node can see: the cutoff alone
        // misses one minted by a node whose clock runs ahead, which re-enabling would restore.
        let mut deletes = Vec::new();
        if disables {
            for kind in CredentialKind::ALL {
                deletes.extend(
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
        }
        for batch in batches(writes, deletes) {
            self.core.apply(&batch, id).await?;
        }
        let mut all = events;
        all.extend(new_events);
        Ok(UserView::of(&UserState::reduce(state.identity, &all)))
    }

    /// Deletes a user for good: status `deleted`, every credential revoked, username scrubbed,
    /// profile events erased, credentials and passkeys deleted. Deleting twice is a no-op.
    pub async fn delete_user(
        &self,
        actor: &Principal,
        id: UserId,
        ctx: &AuditContext,
    ) -> Result<(), AppError> {
        actor.require(Scope::UsersWrite)?;
        let now = self.core.now();
        actor.require_recent(now, self.core.settings.recent_auth)?;
        let (state, events) = self.loaded(id).await?;
        if state.status == UserStatus::Deleted {
            return Ok(());
        }
        if state.is_active()
            && state.role == Some(Role::Admin)
            && self.other_active_admins(id).await? == 0
        {
            return Err(AppError::Conflict { code: "last-admin" });
        }
        let clock = next_user_clock(&events, now).map_err(clock_error)?;
        let audit = self.core.audit(
            actor.actor_id(),
            AuditAction::UserDeleted,
            (AuditTargetKind::User, id.to_string()),
            details([]),
            ctx,
        );
        let first = vec![
            AuthWrite::InsertUserEvent(self.event(
                actor,
                id,
                clock,
                UserChange::Status(UserStatus::Deleted),
            )),
            AuthWrite::InsertUserEvent(self.event(
                actor,
                id,
                clock,
                UserChange::CredentialsRevokedBefore(now),
            )),
            AuthWrite::ScrubUser(id),
            AuthWrite::InsertAudit(audit),
        ];
        let mut rest: Vec<AuthWrite> = events
            .iter()
            .filter(|e| matches!(e.change, UserChange::Profile(_)))
            .map(|e| AuthWrite::DeleteUserEvent(e.event_id))
            .collect();
        for kind in CredentialKind::ALL {
            rest.extend(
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
        rest.extend(
            self.core
                .users
                .passkeys_for_user(id)
                .await
                .map_err(read_error)?
                .into_iter()
                .filter_map(Result::ok)
                .map(|p| AuthWrite::DeletePasskey(p.passkey_id)),
        );
        for batch in batches(first, rest) {
            self.core.apply(&batch, id).await?;
        }
        Ok(())
    }

    /// A fresh enrollment token (recovery, or another device); older unused ones are revoked.
    pub async fn issue_enrollment(
        &self,
        actor: &Principal,
        id: UserId,
        ctx: &AuditContext,
    ) -> Result<EnrollmentIssued, AppError> {
        actor.require(Scope::UsersWrite)?;
        actor.require_minting(self.core.now(), self.core.settings.recent_auth)?;
        self.reissue_enrollment(actor, id, None, ctx).await
    }

    /// A fresh enrollment token for `id`, stamped with `retires` (the bootstrap credential that
    /// finishing it revokes; first-run setup only); older unused ones are deleted, with their
    /// marks. The caller has checked the actor.
    pub(crate) async fn reissue_enrollment(
        &self,
        actor: &Principal,
        id: UserId,
        retires: Option<CredentialId>,
        ctx: &AuditContext,
    ) -> Result<EnrollmentIssued, AppError> {
        let now = self.core.now();
        // Concurrent issues for one user leave one live link: the later one revokes the earlier.
        let _guard = self
            .core
            .locks
            .lock(&format!("enrollment-issue:{id}"))
            .await;
        let (state, _) = self.loaded(id).await?;
        if state.status == UserStatus::Deleted {
            return Err(AppError::UserDeleted);
        }
        let older: Vec<AuthWrite> = self
            .core
            .users
            .credentials_for_user(id, CredentialKind::Enrollment)
            .await
            .map_err(read_error)?
            .into_iter()
            .filter_map(Result::ok)
            .map(|c| AuthWrite::DeleteCredential(c.credential_id))
            .collect();
        let (record, issued) = self.enrollment(actor, id, retires);
        let audit = self.enrollment_audit(actor, &record, ctx);
        let first = vec![
            AuthWrite::InsertCredential(record.clone()),
            AuthWrite::InsertAudit(audit),
        ];
        for batch in batches(first, older) {
            self.core.apply(&batch, id).await?;
        }
        Ok(EnrollmentIssued {
            token: issued.plaintext,
            expires_at: record.expires_at.unwrap_or(now),
        })
    }

    /// API tokens of one kind, or with no `kind` cluster tokens first, then bootstrap tokens, then
    /// personal ones (metadata only). Revoked bootstrap rows are skipped. The cursor is
    /// `"<kind>:<last_key>"`.
    pub async fn admin_list_tokens(
        &self,
        actor: &Principal,
        kind: Option<TokenKind>,
        after: Option<String>,
        limit: u32,
    ) -> Result<(Vec<TokenView>, Option<String>), AppError> {
        actor.require(Scope::TokensRead)?;
        let now = self.core.now();
        let bad_cursor = || AppError::InvalidInput {
            field: "cursor",
            message: "not a cursor of this listing".to_string(),
        };
        let (mut current, mut key) = match after.as_deref() {
            None => (kind.unwrap_or(TokenKind::Cluster), None),
            Some(c) => {
                let (k, key) = parse_token_cursor(c).ok_or_else(bad_cursor)?;
                if kind.is_some_and(|wanted| wanted != k) {
                    return Err(bad_cursor());
                }
                (k, Some(key.to_string()))
            }
        };
        let mut views = Vec::new();
        let mut next = None;
        while views.len() < limit as usize {
            let want = limit as usize - views.len();
            let page = self
                .core
                .users
                .list_credentials(current.credential_kind(), key.take(), want as u32)
                .await
                .map_err(read_error)?;
            let full = page.rows.len() == want;
            views.extend(
                page.rows
                    .into_iter()
                    .filter_map(Result::ok)
                    .filter(|r| !r.is_revoked())
                    .map(|r| TokenView::of(&r, now)),
            );
            if full {
                // The storage page was full; revoked rows may have left room, so read on from
                // its last key. Once `views` is full the cursor names where to resume. A full
                // page without a last key cannot be read past: stop rather than start over.
                let Some(last) = page.last_key else { break };
                if views.len() == limit as usize {
                    next = Some(format!("{}:{last}", current.as_str()));
                }
                key = Some(last);
                continue;
            }
            // An unfiltered listing continues cluster, bootstrap, personal.
            let following = match (kind, current) {
                (None, TokenKind::Cluster) => Some(TokenKind::Bootstrap),
                (None, TokenKind::Bootstrap) => Some(TokenKind::Personal),
                _ => None,
            };
            match following {
                Some(k) => current = k,
                None => break,
            }
        }
        Ok((views, next))
    }

    /// One API token's metadata, of any kind; a revoked bootstrap token is gone.
    pub async fn admin_get_token(
        &self,
        actor: &Principal,
        id: CredentialId,
    ) -> Result<TokenView, AppError> {
        actor.require(Scope::TokensRead)?;
        match self
            .core
            .users
            .get_credential(id)
            .await
            .map_err(read_error)?
        {
            Some(Ok(r)) if TokenKind::of(r.kind).is_some() && !r.is_revoked() => {
                Ok(TokenView::of(&r, self.core.now()))
            }
            _ => Err(AppError::NotFound),
        }
    }

    /// The audit log, newest first.
    pub async fn list_audit(
        &self,
        actor: &Principal,
        before: Option<AuditKey>,
        limit: u32,
    ) -> Result<(Vec<AuditEvent>, Option<AuditKey>), AppError> {
        actor.require(Scope::AuditRead)?;
        let page = self
            .core
            .audit_log
            .list_audit(before, limit)
            .await
            .map_err(read_error)?;
        let full = page.rows.len() == limit as usize;
        let events = page.rows.into_iter().filter_map(Result::ok).collect();
        Ok((events, if full { page.last_key } else { None }))
    }

    /// Current labels for one page of audit events: the target's name (a user's username, a
    /// token's or passkey's name, a session's user's username) and the actor's username. One
    /// lookup per kind, however many events. Labels follow the read rules of the rest of the API:
    /// usernames, passkey names and session owners need `users:read`, token names need
    /// `tokens:read`; `audit:read` alone resolves nothing. A target that is gone, or a user whose
    /// name was erased, has no label.
    ///
    /// Labels are decoration: if a lookup fails the page is served without any, the failure is
    /// logged and counted.
    pub async fn audit_labels(
        &self,
        actor: &Principal,
        events: &[AuditEvent],
    ) -> Result<AuditLabels, AppError> {
        actor.require(Scope::AuditRead)?;
        let permissions = actor.permissions();
        let show_users = permissions.allows(Scope::UsersRead);
        let show_tokens = permissions.allows(Scope::TokensRead);
        match self.resolve_labels(events, show_users, show_tokens).await {
            Ok(labels) => Ok(labels),
            Err(e) => {
                tracing::warn!(error = %e, "audit labels unavailable; serving the page without them");
                metrics::counter!(AUDIT_LABEL_FAILURES_TOTAL).increment(1);
                Ok(AuditLabels::default())
            }
        }
    }

    /// Current usernames for a set of users, in one batched read. A user whose name was erased
    /// is left out, so a name is never empty.
    async fn usernames(
        &self,
        ids: BTreeSet<UserId>,
    ) -> Result<HashMap<UserId, String>, StorageError> {
        if ids.is_empty() {
            return Ok(HashMap::new());
        }
        let ids: Vec<UserId> = ids.into_iter().collect();
        Ok(self
            .core
            .users
            .users_by_ids(&ids)
            .await?
            .into_iter()
            .filter_map(Result::ok)
            .filter_map(|u| Some((u.user_id, u.username?.as_str().to_string())))
            .collect())
    }

    /// Current usernames of the owners of one page of the admin token list, by user id. One
    /// users read per page however many tokens; nothing is read unless the caller also holds
    /// `users:read`. An owner who is gone or erased has no entry. Labels are decoration: if the
    /// lookup fails the page is served without any, the failure is logged and counted.
    pub async fn token_owner_labels(
        &self,
        actor: &Principal,
        tokens: &[TokenView],
    ) -> Result<HashMap<UserId, String>, AppError> {
        actor.require(Scope::TokensRead)?;
        if !actor.permissions().allows(Scope::UsersRead) {
            return Ok(HashMap::new());
        }
        match self
            .usernames(tokens.iter().filter_map(|t| t.user_id).collect())
            .await
        {
            Ok(names) => Ok(names),
            Err(e) => {
                tracing::warn!(error = %e, "token owner labels unavailable; serving the page without them");
                metrics::counter!(AUDIT_LABEL_FAILURES_TOTAL).increment(1);
                Ok(HashMap::new())
            }
        }
    }

    async fn resolve_labels(
        &self,
        events: &[AuditEvent],
        show_users: bool,
        show_tokens: bool,
    ) -> Result<AuditLabels, StorageError> {
        let mut users = BTreeSet::new();
        let mut credentials = BTreeSet::new();
        let mut passkeys = BTreeSet::new();
        for e in events {
            let id = e.target_id.as_str();
            if e.target_kind == AuditTargetKind::User.as_str() {
                if show_users {
                    users.extend(id.parse::<UserId>());
                }
            } else if e.target_kind == AuditTargetKind::Credential.as_str() {
                if show_users || show_tokens {
                    credentials.extend(id.parse::<CredentialId>());
                }
            } else if e.target_kind == AuditTargetKind::Passkey.as_str() && show_users {
                passkeys.extend(id.parse::<PasskeyId>());
            }
            if show_users && let Some(user) = e.actor.as_str().strip_prefix("user:") {
                users.extend(user.parse::<UserId>());
            }
            if show_tokens && let Some(token) = e.actor.as_str().strip_prefix("token:") {
                credentials.extend(token.parse::<CredentialId>());
            }
        }
        let mut actors = HashMap::new();
        let mut targets = HashMap::new();
        let mut session_users = Vec::new();
        if !credentials.is_empty() {
            let ids: Vec<CredentialId> = credentials.into_iter().collect();
            for c in self
                .core
                .users
                .credentials_by_ids(&ids)
                .await?
                .into_iter()
                .filter_map(Result::ok)
            {
                let key = (
                    AuditTargetKind::Credential.as_str().to_string(),
                    c.credential_id.to_string(),
                );
                match (c.kind, c.user_id) {
                    (CredentialKind::ClusterToken, _) if show_tokens => {
                        actors.insert(
                            PrincipalId::token(c.credential_id).to_string(),
                            c.name.clone(),
                        );
                        targets.insert(key, c.name);
                    }
                    (CredentialKind::ApiToken, _) if show_tokens => {
                        targets.insert(key, c.name);
                    }
                    (CredentialKind::Session, Some(user)) if show_users => {
                        users.insert(user);
                        session_users.push((key, user));
                    }
                    _ => {}
                }
            }
        }
        if !passkeys.is_empty() {
            let ids: Vec<PasskeyId> = passkeys.into_iter().collect();
            for p in self
                .core
                .users
                .passkeys_by_ids(&ids)
                .await?
                .into_iter()
                .filter_map(Result::ok)
            {
                targets.insert(
                    (
                        AuditTargetKind::Passkey.as_str().to_string(),
                        p.passkey_id.to_string(),
                    ),
                    p.name,
                );
            }
        }
        // A revoked cluster token has no row left; its audit rows recorded its name (only a
        // cluster token's: a personal token's name may be personal data).
        if show_tokens {
            for e in events {
                let recorded = e.details.get("name").and_then(Value::as_str);
                let cluster = e.details.get("kind").and_then(Value::as_str) == Some("cluster");
                if e.target_kind == AuditTargetKind::Credential.as_str()
                    && e.action.starts_with("token.")
                    && cluster
                    && let Some(name) = recorded.filter(|n| !n.is_empty())
                {
                    targets
                        .entry((
                            AuditTargetKind::Credential.as_str().to_string(),
                            e.target_id.clone(),
                        ))
                        .or_insert_with(|| name.to_string());
                }
            }
        }
        let names = self.usernames(users).await?;
        for (id, name) in &names {
            targets.insert(
                (AuditTargetKind::User.as_str().to_string(), id.to_string()),
                name.clone(),
            );
            actors.insert(PrincipalId::for_user(*id).to_string(), name.clone());
        }
        for (key, user) in session_users {
            if let Some(name) = names.get(&user) {
                targets.insert(key, name.clone());
            }
        }
        Ok(AuditLabels { targets, actors })
    }
}
