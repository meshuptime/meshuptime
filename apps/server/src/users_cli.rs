//! `meshuptime users`: create the first administrator, or issue an enrollment link, from the
//! node's own shell. No bootstrap token or browser session is involved: the commands act as
//! principal `cli` against the local Corrosion agent, and only print the token.

use crate::wiring;
use anyhow::{Result, anyhow, bail};
use meshuptime_application::{
    AppError, AuditContext, EnrollmentIssued, NewUser, Principal, RequestContext,
};
use meshuptime_config::Config;
use meshuptime_domain::auth::{Profile, Role};
use meshuptime_domain::ids::PrincipalId;

/// Errors as an operator should read them.
fn explain(e: AppError) -> anyhow::Error {
    match e {
        AppError::Conflict {
            code: "username-taken",
        } => anyhow!("username already exists"),
        AppError::InvalidInput { field, message } => anyhow!("{field}: {message}"),
        AppError::UserDeleted => anyhow!("the user is deleted"),
        other => anyhow!("{other}"),
    }
}

/// Creates an administrator; returns their first enrollment link.
pub async fn create_admin(
    config: &Config,
    username: &str,
    display_name: Option<String>,
) -> Result<EnrollmentIssued> {
    let (users, node_id) = wiring::user_admin(config)?;
    let created = users
        .create_user(
            &Principal::Cli,
            NewUser {
                username: username.to_string(),
                role: Role::Admin,
                profile: Profile {
                    display_name,
                    email: None,
                },
            },
            &RequestContext {
                principal: PrincipalId::cli(),
                node_id,
                idempotency_key: None,
                method: "CLI",
                route: "users create-admin",
            },
            &AuditContext::default(),
        )
        .await
        .map_err(explain)?;
    created
        .enrollment
        .ok_or_else(|| anyhow!("the user was created earlier; use `meshuptime users enroll`"))
}

/// A new enrollment link for an existing user; earlier unused links stop working.
pub async fn enroll(config: &Config, username: &str) -> Result<EnrollmentIssued> {
    let (users, _) = wiring::user_admin(config)?;
    let matches = users
        .users_named(&Principal::Cli, username)
        .await
        .map_err(explain)?;
    let [user] = matches.as_slice() else {
        if matches.is_empty() {
            bail!("no such user: {username}");
        }
        bail!("{} users are named {username}; use the API", matches.len());
    };
    users
        .issue_enrollment(&Principal::Cli, user.id, &AuditContext::default())
        .await
        .map_err(explain)
}
