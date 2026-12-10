//! `meshuptime tokens`: create cluster tokens, and list and revoke API tokens of any kind
//! (personal, cluster and bootstrap), from the node's own shell, for headless installs and
//! Terraform. Like `users`, the commands act as principal `cli` against the local Corrosion
//! agent.

use crate::wiring;
use anyhow::{Result, anyhow};
use meshuptime_application::{AppError, AuditContext, NewToken, Principal, TokenKind, TokenView};
use meshuptime_config::Config;
use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::CredentialId;
use secrecy::SecretString;
use std::fmt::Write as _;

/// Errors as an operator should read them.
fn explain(e: AppError) -> anyhow::Error {
    match e {
        AppError::InvalidInput { field, message } => anyhow!("{field}: {message}"),
        AppError::NotFound => anyhow!("no such token"),
        AppError::LimitReached { .. } => anyhow!("too many cluster tokens; revoke one first"),
        other => anyhow!("{other}"),
    }
}

/// Creates a cluster token; returns its view and the secret (shown once).
pub async fn create(
    config: &Config,
    name: String,
    scopes: &[String],
    expires_in_days: Option<u32>,
) -> Result<(TokenView, SecretString)> {
    let scopes = scopes
        .iter()
        .map(|s| Scope::parse(s).map_err(|_| anyhow!("unknown scope: {s}")))
        .collect::<Result<Vec<_>>>()?;
    let (auth, _, _) = wiring::auth_admin(config)?;
    auth.create_cluster_token(
        &Principal::Cli,
        NewToken {
            name,
            scopes,
            expires_in_days,
        },
        &AuditContext::default(),
    )
    .await
    .map_err(explain)
}

/// A table of tokens: id, kind, name, scopes and expiry.
pub async fn list(config: &Config, kind: Option<&str>) -> Result<String> {
    let kind = kind
        .map(|k| {
            TokenKind::parse(k)
                .ok_or_else(|| anyhow!("kind must be personal, cluster or bootstrap"))
        })
        .transpose()?;
    let (_, users, _) = wiring::auth_admin(config)?;
    let mut table = String::new();
    let mut after = None;
    loop {
        let (page, next) = users
            .admin_list_tokens(&Principal::Cli, kind, after, 100)
            .await
            .map_err(explain)?;
        for t in &page {
            let scopes = t
                .scopes
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let expires = match (t.expires_at, t.expired) {
                (None, _) => "never".to_string(),
                (Some(at), true) => format!("{} (expired)", at.to_rfc3339()),
                (Some(at), false) => at.to_rfc3339(),
            };
            let _ = writeln!(
                table,
                "{}\t{}\t{}\t{}\t{}",
                t.id,
                t.kind.as_str(),
                t.name,
                scopes,
                expires
            );
        }
        match next {
            Some(cursor) => after = Some(cursor),
            None => break,
        }
    }
    Ok(table)
}

/// Revokes a personal, cluster or bootstrap token.
pub async fn revoke(config: &Config, id: &str) -> Result<()> {
    let id: CredentialId = id.parse().map_err(|_| anyhow!("not a token id: {id}"))?;
    let (auth, _, _) = wiring::auth_admin(config)?;
    auth.revoke_token(&Principal::Cli, None, id, &AuditContext::default())
        .await
        .map_err(explain)
}
