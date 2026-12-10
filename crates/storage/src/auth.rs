//! Repository interfaces for accounts and access control (design § Data model).
//!
//! Every mutation goes through one atomic batch, [`UserRepository::apply`]: the services
//! compose the rows a use case touches (a user, its events, credentials, passkeys and the
//! matching audit events) and the store commits them together or not at all.

use crate::{KeysetPage, Loaded, StorageError, WriteReceipt};
use async_trait::async_trait;
use meshuptime_domain::auth::{
    AuditEvent, CredentialKind, CredentialRecord, PasskeyRecord, UserEvent, UserIdentity, Username,
    validate_audit, validate_credential, validate_passkey,
};
use meshuptime_domain::ids::{AuditEventId, CredentialId, PasskeyId, UserEventId, UserId};
use meshuptime_domain::time::TimestampMs;
use std::collections::{BTreeMap, BTreeSet};

/// One row change inside an atomic auth batch. Inserts are idempotent (`ON CONFLICT DO
/// NOTHING`), and deletes of absent rows and revokes of absent or revoked rows are no-ops, so
/// a whole batch may be retried.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthWrite {
    InsertUser(UserIdentity),
    /// Sets the stored username to `''` (user deletion erases personal data). Every writer
    /// writes the same value, so replicas converge on it whatever the merge order.
    ScrubUser(UserId),
    InsertUserEvent(UserEvent),
    DeleteUserEvent(UserEventId),
    /// Inserted live (`revoked_at` must be `None`). An enrollment's `retires` is stored as its
    /// mark, in the same batch.
    InsertCredential(CredentialRecord),
    /// Rejected for a bootstrap credential, which is revoked instead. Deleting an enrollment
    /// deletes its mark too; a revocation mark is never deleted.
    DeleteCredential(CredentialId),
    /// Marks a bootstrap credential revoked at `at`, unless it already is, so on one node a
    /// later revoke keeps the first timestamp; concurrent revokes on two nodes converge on the
    /// larger. Rejected for any other kind, which is revoked by deleting it. The mark is
    /// written even if the credential has not arrived yet, and applies when it does.
    /// Bootstrap credentials are never deleted: re-inserting a deleted key breaks Corrosion
    /// (#596). The tombstone is the mark row, which keeps an insert-if-absent from reviving one.
    RevokeCredential {
        id: CredentialId,
        at: TimestampMs,
    },
    InsertPasskey(PasskeyRecord),
    DeletePasskey(PasskeyId),
    InsertAudit(AuditEvent),
    DeleteAudit(AuditEventId),
}

/// The largest batch a store accepts (Corrosion transactions must stay one change chunk).
pub const MAX_AUTH_BATCH: usize = 64;

/// Validates every row of a batch before anything is written. Deleting a bootstrap credential
/// and revoking any other kind are rejected too, but only the store knows a stored row's kind:
/// it calls [`check_credential_kinds`] before writing.
pub fn validate_batch(writes: &[AuthWrite]) -> Result<(), StorageError> {
    if writes.len() > MAX_AUTH_BATCH {
        return Err(StorageError::Rejected(format!(
            "auth batch of {} writes exceeds {MAX_AUTH_BATCH}",
            writes.len()
        )));
    }
    let rejected = |e: &dyn std::fmt::Display| StorageError::Rejected(e.to_string());
    for w in writes {
        match w {
            AuthWrite::InsertUser(u) => {
                if u.username.is_none() {
                    return Err(StorageError::Rejected("a new user needs a username".into()));
                }
                if !u.created_at.0.is_positive() {
                    return Err(StorageError::Rejected("created_at must be positive".into()));
                }
            }
            AuthWrite::InsertUserEvent(e) => {
                if !e.clock.is_valid() {
                    return Err(StorageError::Rejected("event clock out of range".into()));
                }
                if let meshuptime_domain::auth::UserChange::Profile(p) = &e.change {
                    p.validate().map_err(|e| rejected(&e))?;
                }
            }
            AuthWrite::InsertCredential(c) => {
                validate_credential(c).map_err(|e| rejected(&e))?;
                if c.is_revoked() {
                    return Err(StorageError::Rejected(
                        "a credential is inserted live; revoke it with RevokeCredential".into(),
                    ));
                }
            }
            AuthWrite::InsertPasskey(p) => validate_passkey(p).map_err(|e| rejected(&e))?,
            AuthWrite::InsertAudit(a) => validate_audit(a).map_err(|e| rejected(&e))?,
            AuthWrite::ScrubUser(_)
            | AuthWrite::DeleteUserEvent(_)
            | AuthWrite::DeleteCredential(_)
            | AuthWrite::RevokeCredential { .. }
            | AuthWrite::DeletePasskey(_)
            | AuthWrite::DeleteAudit(_) => {}
        }
    }
    Ok(())
}

/// The credentials a batch deletes or revokes: the ids whose stored kind a store looks up for
/// [`check_credential_kinds`].
pub fn kind_checked_credentials(writes: &[AuthWrite]) -> Vec<CredentialId> {
    writes
        .iter()
        .filter_map(|w| match w {
            AuthWrite::DeleteCredential(id) | AuthWrite::RevokeCredential { id, .. } => Some(*id),
            _ => None,
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Rejects a batch that deletes a bootstrap credential or revokes a credential of any other
/// kind. A credential's kind is the stored one (`stored_kind`) or the one this batch inserts.
/// Revoking an id that is neither is allowed: the mark applies when the credential arrives.
pub fn check_credential_kinds(
    writes: &[AuthWrite],
    stored_kind: impl Fn(CredentialId) -> Option<CredentialKind>,
) -> Result<(), StorageError> {
    let inserted: BTreeMap<CredentialId, CredentialKind> = writes
        .iter()
        .filter_map(|w| match w {
            AuthWrite::InsertCredential(c) => Some((c.credential_id, c.kind)),
            _ => None,
        })
        .collect();
    let kinds = |id: CredentialId| {
        stored_kind(id)
            .into_iter()
            .chain(inserted.get(&id).copied())
    };
    for w in writes {
        match w {
            AuthWrite::DeleteCredential(id)
                if kinds(*id).any(|k| k == CredentialKind::Bootstrap) =>
            {
                return Err(StorageError::Rejected(format!(
                    "credential {id} is a bootstrap credential: it is revoked, never deleted"
                )));
            }
            AuthWrite::RevokeCredential { id, .. }
                if kinds(*id).any(|k| k != CredentialKind::Bootstrap) =>
            {
                return Err(StorageError::Rejected(format!(
                    "credential {id} is not a bootstrap credential: delete it to revoke it"
                )));
            }
            _ => {}
        }
    }
    Ok(())
}

#[async_trait]
pub trait UserRepository: Send + Sync + 'static {
    /// Commits every write atomically; `Rejected` (nothing written) when a row is invalid.
    /// `applied` reports whether any row changed.
    async fn apply(&self, writes: &[AuthWrite]) -> Result<WriteReceipt, StorageError>;
    async fn get_user(&self, id: UserId) -> Result<Option<Loaded<UserIdentity>>, StorageError>;
    /// Every identity holding this (unscrubbed) username; usernames are unique best-effort only.
    async fn users_by_username(
        &self,
        username: &Username,
    ) -> Result<Vec<Loaded<UserIdentity>>, StorageError>;
    /// The identities among `ids` that exist (a scrubbed user is returned without a username).
    /// One read for the whole set; unordered.
    async fn users_by_ids(&self, ids: &[UserId])
    -> Result<Vec<Loaded<UserIdentity>>, StorageError>;
    /// Identities in ascending raw `user_id` order, strictly after `after`.
    async fn list_users(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<UserIdentity, String>, StorageError>;
    async fn count_users(&self) -> Result<u64, StorageError>;
    /// Every event of these users, ordered by user, clock, event id.
    async fn user_events(&self, users: &[UserId]) -> Result<Vec<Loaded<UserEvent>>, StorageError>;
    async fn get_credential(
        &self,
        id: CredentialId,
    ) -> Result<Option<Loaded<CredentialRecord>>, StorageError>;
    /// The credentials among `ids` that exist. One read for the whole set; unordered.
    async fn credentials_by_ids(
        &self,
        ids: &[CredentialId],
    ) -> Result<Vec<Loaded<CredentialRecord>>, StorageError>;
    /// One user's credentials of one kind, by credential id.
    async fn credentials_for_user(
        &self,
        user: UserId,
        kind: CredentialKind,
    ) -> Result<Vec<Loaded<CredentialRecord>>, StorageError>;
    /// Credentials of one kind (all users) in ascending raw id order, strictly after `after`.
    async fn list_credentials(
        &self,
        kind: CredentialKind,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<CredentialRecord, String>, StorageError>;
    /// Ids of credentials that expired strictly before `before` (never tokens without expiry,
    /// never bootstrap credentials).
    async fn expired_credentials(
        &self,
        before: TimestampMs,
        limit: u32,
    ) -> Result<Vec<CredentialId>, StorageError>;
    async fn get_passkey(
        &self,
        id: PasskeyId,
    ) -> Result<Option<Loaded<PasskeyRecord>>, StorageError>;
    /// The passkeys among `ids` that exist. One read for the whole set; unordered.
    async fn passkeys_by_ids(
        &self,
        ids: &[PasskeyId],
    ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError>;
    async fn passkeys_for_user(
        &self,
        user: UserId,
    ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError>;
    /// Passkeys with this WebAuthn credential id (more than one means a forged or raced row).
    async fn passkeys_by_credential(
        &self,
        credential_id: &str,
    ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError>;
    /// Whether any passkey row exists, whoever owns it and whether or not it is valid here
    /// (first-run setup stays open until one does).
    async fn any_passkey(&self) -> Result<bool, StorageError>;
}

#[async_trait]
pub trait AuditRepository: Send + Sync + 'static {
    /// Newest first by `(occurred_at, event id)`, strictly before `before`.
    async fn list_audit(
        &self,
        before: Option<crate::AuditKey>,
        limit: u32,
    ) -> Result<KeysetPage<AuditEvent, crate::AuditKey>, StorageError>;
    /// Ids of events that occurred strictly before `before`, oldest first.
    async fn audit_before(
        &self,
        before: TimestampMs,
        limit: u32,
    ) -> Result<Vec<AuditEventId>, StorageError>;
}
