//! The caller's own API tokens (account self-service) and token revocation.

use super::core::details;
use super::{AuditContext, AuthService, Principal, UserPrincipal};
use crate::AppError;
use crate::errors::read_error;
use meshuptime_auth::token;
use meshuptime_domain::auth::{
    AuditAction, AuditTargetKind, CredentialKind, CredentialRecord, MAX_API_TOKENS_PER_USER,
    MAX_AUDIT_DETAILS_BYTES, MAX_CLUSTER_TOKENS, MAX_TOKEN_EXPIRY_DAYS, MAX_TOKEN_NAME_CHARS,
    Scope,
};
use meshuptime_domain::ids::{CredentialId, PrincipalId, UserId};
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::AuthWrite;
use secrecy::SecretString;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewToken {
    pub name: String,
    pub scopes: Vec<Scope>,
    /// `None`: the token never expires.
    pub expires_in_days: Option<u32>,
}

/// Which tokens: a user's personal access tokens, cluster tokens (no owning user), or the
/// operator's bootstrap tokens (no owning user; revoked, never deleted).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Personal,
    Cluster,
    Bootstrap,
}

impl TokenKind {
    pub fn as_str(self) -> &'static str {
        match self {
            TokenKind::Personal => "personal",
            TokenKind::Cluster => "cluster",
            TokenKind::Bootstrap => "bootstrap",
        }
    }

    pub fn parse(s: &str) -> Option<TokenKind> {
        match s {
            "personal" => Some(TokenKind::Personal),
            "cluster" => Some(TokenKind::Cluster),
            "bootstrap" => Some(TokenKind::Bootstrap),
            _ => None,
        }
    }

    pub(crate) fn credential_kind(self) -> CredentialKind {
        match self {
            TokenKind::Personal => CredentialKind::ApiToken,
            TokenKind::Cluster => CredentialKind::ClusterToken,
            TokenKind::Bootstrap => CredentialKind::Bootstrap,
        }
    }

    pub(crate) fn of(kind: CredentialKind) -> Option<TokenKind> {
        match kind {
            CredentialKind::ApiToken => Some(TokenKind::Personal),
            CredentialKind::ClusterToken => Some(TokenKind::Cluster),
            CredentialKind::Bootstrap => Some(TokenKind::Bootstrap),
            _ => None,
        }
    }
}

/// Splits an admin token-list cursor, `"<kind>:<last_key>"`.
pub fn parse_token_cursor(cursor: &str) -> Option<(TokenKind, &str)> {
    let (kind, key) = cursor.split_once(':')?;
    Some((TokenKind::parse(kind)?, key))
}

/// Token metadata; the secret itself is only ever returned by `create_token` and
/// `create_cluster_token`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenView {
    pub id: CredentialId,
    pub kind: TokenKind,
    /// The owning user; `None` for cluster and bootstrap tokens.
    pub user_id: Option<UserId>,
    pub created_by: PrincipalId,
    pub name: String,
    pub scopes: Vec<Scope>,
    pub created_at: TimestampMs,
    pub expires_at: Option<TimestampMs>,
    pub expired: bool,
}

impl TokenView {
    pub(crate) fn of(r: &CredentialRecord, now: TimestampMs) -> TokenView {
        TokenView {
            id: r.credential_id,
            kind: TokenKind::of(r.kind).unwrap_or(TokenKind::Personal),
            user_id: r.user_id,
            created_by: r.created_by.clone(),
            name: r.name.clone(),
            scopes: r.scopes.clone(),
            created_at: r.created_at,
            expires_at: r.expires_at,
            expired: r.is_expired(now),
        }
    }
}

/// Adds a cluster token's name to its audit details, so a revoked cluster token stays nameable
/// (revoking deletes the credential, so a read-time label has nothing left to read). A cluster
/// token belongs to no one, so its name is not personal data; a personal token's name may be, and
/// audit rows are insert-only, so it is never written there (it is resolved while the token
/// exists, ADR-0015). A name that would push the details past their limit (every scope, and many
/// multi-byte characters) is shortened there; the token itself keeps its whole name.
fn with_name(mut details: Map<String, Value>, kind: TokenKind, name: &str) -> Map<String, Value> {
    if kind != TokenKind::Cluster {
        return details;
    }
    let used = serde_json::to_string(&details).map_or(0, |s| s.len());
    // `,"name":""` around the escaped name.
    let mut room = MAX_AUDIT_DETAILS_BYTES.saturating_sub(used + 10);
    let mut kept = String::new();
    for c in name.chars() {
        let cost = match c {
            '"' | '\\' => 2,
            c if c.is_control() => 6,
            c => c.len_utf8(),
        };
        if cost > room {
            break;
        }
        room -= cost;
        kept.push(c);
    }
    details.insert("name".to_string(), Value::from(kept));
    details
}

fn invalid(field: &'static str, message: &str) -> AppError {
    AppError::InvalidInput {
        field,
        message: message.to_string(),
    }
}

/// Checks a new token's name, scopes (non-empty, distinct) and expiry; returns the expiry.
fn validate_new_token(req: &NewToken, now: TimestampMs) -> Result<Option<TimestampMs>, AppError> {
    let name = &req.name;
    if name.trim().is_empty()
        || name.chars().count() > MAX_TOKEN_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(invalid("name", "must be 1-64 characters"));
    }
    if req.scopes.is_empty() {
        return Err(invalid("scopes", "at least one scope is required"));
    }
    if req.scopes.iter().collect::<BTreeSet<_>>().len() != req.scopes.len() {
        return Err(invalid("scopes", "scopes must be distinct"));
    }
    match req.expires_in_days {
        None => Ok(None),
        Some(days @ 1..=MAX_TOKEN_EXPIRY_DAYS) => Ok(Some(TimestampMs(
            now.0.saturating_add(i64::from(days) * 86_400_000),
        ))),
        Some(_) => Err(invalid("expires_in_days", "must be between 1 and 3650")),
    }
}

impl AuthService {
    /// Mints an API token for the signed-in user. Needs a recent session; every scope must be
    /// within the user's role. Returns the secret once.
    pub async fn create_token(
        &self,
        caller: &UserPrincipal,
        req: NewToken,
        ctx: &AuditContext,
    ) -> Result<(TokenView, SecretString), AppError> {
        let now = self.core.now();
        Principal::User(caller.clone()).require_minting(now, self.core.settings.recent_auth)?;
        let expires_at = validate_new_token(&req, now)?;
        if let Some(&scope) = req.scopes.iter().find(|s| !caller.permissions.allows(**s)) {
            return Err(AppError::Forbidden { scope });
        }
        let existing = self
            .core
            .users
            .credentials_for_user(caller.user_id, CredentialKind::ApiToken)
            .await
            .map_err(read_error)?;
        if existing.len() >= MAX_API_TOKENS_PER_USER {
            return Err(AppError::LimitReached {
                what: "API tokens",
                limit: MAX_API_TOKENS_PER_USER,
            });
        }
        self.insert_token(
            CredentialKind::ApiToken,
            Some(caller.user_id),
            caller.principal_id(),
            req,
            expires_at,
            ctx,
        )
        .await
    }

    /// Mints a cluster token: an API token with no owning user, for automation. Needs
    /// `tokens:write` and a recent session (or the bootstrap token); an API token or a cluster
    /// token cannot mint. Every scope must be within the caller's own. Returns the secret once.
    pub async fn create_cluster_token(
        &self,
        caller: &Principal,
        req: NewToken,
        ctx: &AuditContext,
    ) -> Result<(TokenView, SecretString), AppError> {
        caller.require(Scope::TokensWrite)?;
        let now = self.core.now();
        caller.require_minting(now, self.core.settings.recent_auth)?;
        let expires_at = validate_new_token(&req, now)?;
        let held = caller.permissions();
        if let Some(&scope) = req.scopes.iter().find(|s| !held.allows(**s)) {
            return Err(AppError::Forbidden { scope });
        }
        let existing = self
            .core
            .users
            .list_credentials(
                CredentialKind::ClusterToken,
                None,
                MAX_CLUSTER_TOKENS as u32 + 1,
            )
            .await
            .map_err(read_error)?;
        if existing.rows.len() >= MAX_CLUSTER_TOKENS {
            return Err(AppError::LimitReached {
                what: "cluster tokens",
                limit: MAX_CLUSTER_TOKENS,
            });
        }
        self.insert_token(
            CredentialKind::ClusterToken,
            None,
            caller.actor_id(),
            req,
            expires_at,
            ctx,
        )
        .await
    }

    /// Writes a validated new token and its `token.created` audit row atomically.
    async fn insert_token(
        &self,
        kind: CredentialKind,
        owner: Option<UserId>,
        created_by: PrincipalId,
        req: NewToken,
        expires_at: Option<TimestampMs>,
        ctx: &AuditContext,
    ) -> Result<(TokenView, SecretString), AppError> {
        let now = self.core.now();
        let id = CredentialId::from_uuid(Uuid::now_v7());
        let issued = token::issue(kind, id);
        let record = CredentialRecord {
            credential_id: id,
            user_id: owner,
            kind,
            name: req.name,
            secret_hash: issued.hash,
            scopes: req.scopes,
            created_at: now,
            expires_at,
            revoked_at: None,
            retires: None,
            created_by_node: self.core.node_id,
            created_by: created_by.clone(),
        };
        let scopes: Vec<Value> = record
            .scopes
            .iter()
            .map(|s| Value::from(s.as_str()))
            .collect();
        let token_kind = TokenKind::of(kind).unwrap_or(TokenKind::Personal);
        let audit = self.core.audit(
            created_by,
            AuditAction::TokenCreated,
            (AuditTargetKind::Credential, id.to_string()),
            with_name(
                details([
                    ("kind", Value::from(token_kind.as_str())),
                    ("scopes", Value::Array(scopes)),
                    (
                        "expires_at",
                        expires_at.map_or(Value::Null, |t| Value::from(t.0)),
                    ),
                ]),
                token_kind,
                &record.name,
            ),
            ctx,
        );
        self.core
            .apply(
                &[
                    AuthWrite::InsertCredential(record.clone()),
                    AuthWrite::InsertAudit(audit),
                ],
                id,
            )
            .await?;
        Ok((TokenView::of(&record, now), issued.plaintext))
    }

    /// A user's API tokens (expired ones included and flagged).
    pub async fn list_tokens(&self, user: UserId) -> Result<Vec<TokenView>, AppError> {
        let now = self.core.now();
        Ok(self
            .core
            .users
            .credentials_for_user(user, CredentialKind::ApiToken)
            .await
            .map_err(read_error)?
            .into_iter()
            .filter_map(Result::ok)
            .map(|r| TokenView::of(&r, now))
            .collect())
    }

    /// Revokes an API token: a personal or cluster token is deleted, a bootstrap token is marked
    /// revoked (never deleted). `owner: Some(u)` restricts it to `u`'s personal tokens
    /// (self-service); `None` is the administrator's view, of any kind, and needs `tokens:write`.
    pub async fn revoke_token(
        &self,
        actor: &Principal,
        owner: Option<UserId>,
        id: CredentialId,
        ctx: &AuditContext,
    ) -> Result<(), AppError> {
        if owner.is_none() {
            actor.require(Scope::TokensWrite)?;
        }
        let record = match self
            .core
            .users
            .get_credential(id)
            .await
            .map_err(read_error)?
        {
            // Self-service revokes only the caller's personal tokens; administrators any kind.
            // A bootstrap row that is already revoked is gone as far as callers can tell.
            Some(Ok(r))
                if r.kind == CredentialKind::ApiToken
                    || (owner.is_none()
                        && match r.kind {
                            CredentialKind::ClusterToken => true,
                            CredentialKind::Bootstrap => !r.is_revoked(),
                            _ => false,
                        }) =>
            {
                r
            }
            _ => return Err(AppError::NotFound),
        };
        if owner.is_some_and(|u| Some(u) != record.user_id) {
            return Err(AppError::NotFound);
        }
        let audit = self.core.audit(
            actor.actor_id(),
            AuditAction::TokenRevoked,
            (AuditTargetKind::Credential, id.to_string()),
            with_name(
                details([
                    (
                        "kind",
                        Value::from(TokenKind::of(record.kind).map_or("", TokenKind::as_str)),
                    ),
                    (
                        "user_id",
                        record
                            .user_id
                            .map_or(Value::Null, |u| Value::from(u.to_string())),
                    ),
                ]),
                TokenKind::of(record.kind).unwrap_or(TokenKind::Personal),
                &record.name,
            ),
            ctx,
        );
        // Bootstrap rows are tombstones once revoked (insert-if-absent keeps a restart from
        // reviving them): they are marked, never deleted. The revoke write is used only here and
        // when a setup enrollment finishes (it revokes the credential it retires).
        let removal = if record.kind == CredentialKind::Bootstrap {
            AuthWrite::RevokeCredential {
                id,
                at: self.core.now(),
            }
        } else {
            AuthWrite::DeleteCredential(id)
        };
        self.core
            .apply(&[removal, AuthWrite::InsertAudit(audit)], id)
            .await
    }
}
