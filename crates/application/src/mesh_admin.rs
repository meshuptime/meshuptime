//! Mesh administration (ADR-0017): admitting nodes with enrollment packages, revoking them,
//! and the membership view. Authorization lives here; the work is done through a port the
//! server implements with its mesh controller (absent when the node is not managed).

use crate::auth::Principal;
use crate::{AppError, Clock};
use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::NodeId;
use meshuptime_domain::membership::MeshRole;
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::async_trait;
use secrecy::SecretString;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// A package just created; `package` is shown once.
pub struct IssuedPackage {
    pub package: SecretString,
    pub enrollment_id: Uuid,
    pub expires_at: TimestampMs,
    pub endpoints: Vec<String>,
}

/// A member as the registry knows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberView {
    pub node_id: NodeId,
    pub name: String,
    pub role: MeshRole,
    pub revoked: bool,
}

/// A peer this node verified itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReachablePeer {
    pub node_id: NodeId,
    pub name: String,
    pub role: MeshRole,
    pub authority: bool,
    pub verified_at: TimestampMs,
}

/// The kinds of membership the spec keeps apart.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MembershipView {
    /// Enrolled and not revoked.
    pub authorized_members: Vec<MemberView>,
    pub revoked: Vec<NodeId>,
    /// Verified by this node recently.
    pub reachable_peers: Vec<ReachablePeer>,
    /// SWIM members this node's Corrosion agent knows (`None`: it could not be asked).
    pub database_members: Option<usize>,
    /// Authorized members that hold a database replica.
    pub replication_peers: Vec<NodeId>,
    pub api_replicas: Vec<NodeId>,
    pub workers: Vec<NodeId>,
    pub authority: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum MeshAdminError {
    #[error("invalid {field}: {message}")]
    Invalid {
        field: &'static str,
        message: String,
    },
    #[error("{0}")]
    Conflict(&'static str),
    #[error("unavailable: {0}")]
    Unavailable(String),
}

#[async_trait]
pub trait MeshAdmin: Send + Sync {
    async fn create_enrollment(
        &self,
        name: &str,
        role: MeshRole,
        ttl: Duration,
        node_id: Option<NodeId>,
    ) -> Result<IssuedPackage, MeshAdminError>;
    /// `true` when the revocation was new.
    async fn revoke(&self, node: NodeId, reason: &str) -> Result<bool, MeshAdminError>;
    async fn membership(&self) -> Result<MembershipView, MeshAdminError>;
}

pub struct MeshAdminService {
    port: Option<Arc<dyn MeshAdmin>>,
    clock: Arc<dyn Clock>,
    recent_auth: Duration,
}

impl From<MeshAdminError> for AppError {
    fn from(e: MeshAdminError) -> AppError {
        match e {
            MeshAdminError::Invalid { field, message } => AppError::InvalidInput { field, message },
            MeshAdminError::Conflict(code) => AppError::Conflict { code },
            MeshAdminError::Unavailable(m) => {
                tracing::warn!(error = %m, "mesh administration failed");
                AppError::StorageUnavailable
            }
        }
    }
}

/// Enrollment packages work at most a week.
pub const MAX_PACKAGE_TTL: Duration = Duration::from_secs(7 * 24 * 3600);

impl MeshAdminService {
    pub fn new(
        port: Option<Arc<dyn MeshAdmin>>,
        clock: Arc<dyn Clock>,
        recent_auth: Duration,
    ) -> MeshAdminService {
        MeshAdminService {
            port,
            clock,
            recent_auth,
        }
    }

    fn port(&self) -> Result<&Arc<dyn MeshAdmin>, AppError> {
        self.port.as_ref().ok_or(AppError::Conflict {
            code: "mesh-not-managed",
        })
    }

    /// Admitting a node mints a credential: a recent session, the bootstrap token or the CLI.
    pub async fn create_enrollment(
        &self,
        actor: &Principal,
        name: &str,
        role: MeshRole,
        ttl: Duration,
        node_id: Option<NodeId>,
    ) -> Result<IssuedPackage, AppError> {
        actor.require(Scope::MeshWrite)?;
        actor.require_minting(self.clock.now(), self.recent_auth)?;
        if ttl < Duration::from_secs(60) || ttl > MAX_PACKAGE_TTL {
            return Err(AppError::InvalidInput {
                field: "ttl_minutes",
                message: "must be between 1 minute and 7 days".into(),
            });
        }
        meshuptime_domain::membership::validate_name("name", name).map_err(|e| {
            AppError::InvalidInput {
                field: "name",
                message: e.message,
            }
        })?;
        Ok(self
            .port()?
            .create_enrollment(name, role, ttl, node_id)
            .await?)
    }

    /// Revoking is sensitive: sessions must be recent; tokens with `mesh:write` may revoke
    /// (incident response from automation).
    pub async fn revoke(
        &self,
        actor: &Principal,
        node: NodeId,
        reason: &str,
    ) -> Result<bool, AppError> {
        actor.require(Scope::MeshWrite)?;
        actor.require_recent(self.clock.now(), self.recent_auth)?;
        if reason.chars().count() > 200 || reason.chars().any(char::is_control) {
            return Err(AppError::InvalidInput {
                field: "reason",
                message: "at most 200 characters, no control characters".into(),
            });
        }
        Ok(self.port()?.revoke(node, reason).await?)
    }

    /// The membership view, when this node manages its mesh (`None` otherwise).
    pub async fn membership(&self, actor: &Principal) -> Result<Option<MembershipView>, AppError> {
        actor.require(Scope::MeshRead)?;
        match &self.port {
            Some(port) => Ok(Some(port.membership().await?)),
            None => Ok(None),
        }
    }
}
