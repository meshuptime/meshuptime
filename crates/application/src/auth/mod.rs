//! Accounts and access control.

mod authenticate;
mod compaction;
mod core;
mod enrollment;
mod passkeys;
mod principal;
mod sessions;
mod setup;
mod tokens;
mod users;

pub use self::core::{
    AuditContext, AuthCore, AuthDeps, AuthSettings, CEREMONY_CAPACITY, CEREMONY_TTL,
};
pub use compaction::{
    AUTH_COMPACTION_BUDGET, AuthCompactionReport, AuthCompactor, spawn_auth_compaction,
};
pub use enrollment::EnrollmentStart;
pub use passkeys::{CeremonyStart, PasskeyView, SessionIssued};
pub use principal::{AuthVia, Principal, TokenPrincipal, UserPrincipal};
pub use setup::{SetupOutcome, SetupService};
pub use tokens::{NewToken, TokenKind, TokenView, parse_token_cursor};
pub use users::{
    AuditLabels, EnrollmentIssued, NewUser, UserCreated, UserPatch, UserService, UserView,
};

use std::sync::Arc;

/// Authentication, sessions, passkeys and the caller's own API tokens.
pub struct AuthService {
    pub(crate) core: Arc<AuthCore>,
}

impl AuthService {
    pub fn new(core: Arc<AuthCore>) -> AuthService {
        AuthService { core }
    }

    pub fn core(&self) -> &Arc<AuthCore> {
        &self.core
    }
}
