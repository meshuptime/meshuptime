//! The certificate authority role: a designated duty, not a runtime leader. Any full node can
//! hold it (the init node does; `authority export`/`import` copies it). It accepts
//! enrollments, renews members' certificates and issues revocation lists. Everything it decides
//! is written to the replicated registry, so the rest of the mesh needs no authority to keep
//! running: only new enrollments and renewals wait for one.

use crate::MemberRole;
use crate::identity_uri;
use crate::package::{PACKAGE_VERSION, Package, new_token, token_enrollment_id, token_hash};
use crate::protocol::{
    EnrollRequest, EnrollResponse, Issued, PROTOCOL_VERSION, ProtocolError, RenewRequest,
    RenewResponse, check_version,
};
use crate::state::{Endpoints, MeshPaths, PeerHint, write_atomic};
use crate::transport::split_host_port;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use meshuptime_domain::ids::NodeId;
use meshuptime_domain::membership::{
    CertificateRecord, CrlRecord, EnrollmentRecord, EnrollmentUse, MemberRecord, RevocationRecord,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_pqtls::certinfo::{inspect, spki};
use meshuptime_pqtls::gate::{CrlContents, verify_crl};
use meshuptime_pqtls::pki::{
    CertificateAuthority, EndEntitySpec, IssuedCertificate, KeyKind, PkiError, Validity,
};
use meshuptime_pqtls::policy::TransportPolicy;
use meshuptime_storage::{MeshRegistry, MeshWrite, StorageError};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::Path;
use std::sync::Arc;
use subtle::ConstantTimeEq as _;
use time::OffsetDateTime;
use uuid::Uuid;

/// Node certificates last this long unless configured otherwise; renewal starts at two thirds.
pub const DEFAULT_CERT_VALIDITY_MS: i64 = 30 * 24 * 3600 * 1000;
/// Revocation lists stay valid a year: revocations are permanent, so an old list is still
/// right about everything it names, and an authority outage must not stop nodes restarting.
pub const CRL_VALIDITY_MS: i64 = 365 * 24 * 3600 * 1000;
/// Re-issue a list this long before it expires even when nothing changed.
pub const CRL_REFRESH_BEFORE_MS: i64 = 30 * 24 * 3600 * 1000;
pub const MAX_ENROLLMENT_TTL_MS: i64 = 7 * 24 * 3600 * 1000;
/// Certificates start this far in the past, to tolerate clock skew between nodes.
pub const SKEW_ALLOWANCE_MS: i64 = 5 * 60 * 1000;
const MAX_SAN_IPS: usize = 8;
const MAX_SAN_NAMES: usize = 8;
const MAX_HINTS: usize = 16;

#[derive(Debug, thiserror::Error)]
pub enum AuthorityError {
    /// One answer for unknown, expired and used enrollments, so the endpoint is no oracle.
    #[error("the enrollment is unknown, expired or already used")]
    EnrollmentInvalid,
    #[error("node {0} is revoked")]
    Revoked(NodeId),
    #[error("node {0} is already enrolled")]
    AlreadyEnrolled(NodeId),
    #[error("node {0} is not a member")]
    NotMember(NodeId),
    /// Too many certificates for this member recently (each one may end up on every future
    /// revocation list).
    #[error("this node renewed too recently; try again later")]
    TooSoon,
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    #[error("storage: {0}")]
    Storage(#[from] StorageError),
    #[error("certificate: {0}")]
    Pki(#[from] PkiError),
    #[error("{0}")]
    Io(String),
}

impl AuthorityError {
    /// A stable code for peer-protocol problems.
    pub fn code(&self) -> &'static str {
        match self {
            AuthorityError::EnrollmentInvalid => "enrollment-invalid",
            AuthorityError::Revoked(_) => "revoked",
            AuthorityError::AlreadyEnrolled(_) => "already-enrolled",
            AuthorityError::NotMember(_) => "not-a-member",
            AuthorityError::TooSoon => "too-soon",
            AuthorityError::Invalid(_) => "invalid-request",
            AuthorityError::Protocol(_) => "protocol-version",
            AuthorityError::Storage(_) => "unavailable",
            AuthorityError::Pki(_) => "invalid-public-key",
            AuthorityError::Io(_) => "unavailable",
        }
    }

    /// The HTTP status the peer protocol answers with.
    pub fn status(&self) -> u16 {
        match self {
            AuthorityError::EnrollmentInvalid | AuthorityError::Revoked(_) => 403,
            AuthorityError::NotMember(_) => 403,
            AuthorityError::AlreadyEnrolled(_) => 409,
            AuthorityError::TooSoon => 429,
            AuthorityError::Invalid(_) | AuthorityError::Pki(_) => 400,
            AuthorityError::Protocol(_) => 400,
            AuthorityError::Storage(_) | AuthorityError::Io(_) => 503,
        }
    }
}

/// A registry that is not there yet (at `init`, before the database runs): every call fails.
pub struct NoRegistry;

#[meshuptime_storage::async_trait]
impl MeshRegistry for NoRegistry {
    async fn apply_mesh(
        &self,
        _: &[MeshWrite],
    ) -> Result<meshuptime_storage::WriteReceipt, StorageError> {
        Err(StorageError::Unavailable("no registry yet".into()))
    }
    async fn mesh_members(
        &self,
    ) -> Result<Vec<meshuptime_storage::Loaded<MemberRecord>>, StorageError> {
        Err(StorageError::Unavailable("no registry yet".into()))
    }
    async fn mesh_certificates(
        &self,
        _: NodeId,
    ) -> Result<Vec<meshuptime_storage::Loaded<CertificateRecord>>, StorageError> {
        Err(StorageError::Unavailable("no registry yet".into()))
    }
    async fn mesh_revoked_certificates(
        &self,
    ) -> Result<Vec<meshuptime_storage::Loaded<CertificateRecord>>, StorageError> {
        Err(StorageError::Unavailable("no registry yet".into()))
    }
    async fn mesh_revocations(
        &self,
    ) -> Result<Vec<meshuptime_storage::Loaded<RevocationRecord>>, StorageError> {
        Err(StorageError::Unavailable("no registry yet".into()))
    }
    async fn mesh_crls(&self) -> Result<Vec<meshuptime_storage::Loaded<CrlRecord>>, StorageError> {
        Err(StorageError::Unavailable("no registry yet".into()))
    }
    async fn mesh_enrollment(
        &self,
        _: Uuid,
    ) -> Result<Option<meshuptime_storage::Loaded<EnrollmentRecord>>, StorageError> {
        Err(StorageError::Unavailable("no registry yet".into()))
    }
    async fn mesh_enrollment_use(
        &self,
        _: Uuid,
    ) -> Result<Option<meshuptime_storage::Loaded<EnrollmentUse>>, StorageError> {
        Err(StorageError::Unavailable("no registry yet".into()))
    }
    async fn mesh_endpoints(
        &self,
    ) -> Result<
        Vec<meshuptime_storage::Loaded<meshuptime_domain::membership::EndpointRecord>>,
        StorageError,
    > {
        Err(StorageError::Unavailable("no registry yet".into()))
    }
}

/// What `authority export` writes: the CA certificate and its private key. Whoever holds it
/// can admit nodes to the mesh: keep it like a root password (mode 0600).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthorityBundle {
    pub version: u32,
    pub cluster_id: Uuid,
    pub ca_cert_pem: String,
    pub ca_key_pem: String,
}

impl std::fmt::Debug for AuthorityBundle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthorityBundle")
            .field("cluster_id", &self.cluster_id)
            .field("ca_key_pem", &"<redacted>")
            .finish_non_exhaustive()
    }
}

fn io_error(path: &Path, e: impl std::fmt::Display) -> AuthorityError {
    AuthorityError::Io(format!("{}: {e}", path.display()))
}

impl AuthorityBundle {
    pub fn write(&self, path: &Path) -> Result<(), AuthorityError> {
        let json = serde_json::to_vec_pretty(self).map_err(|e| io_error(path, e))?;
        write_atomic(path, &json, 0o600).map_err(|e| io_error(path, e))
    }

    pub fn read(path: &Path) -> Result<AuthorityBundle, AuthorityError> {
        let bytes = std::fs::read(path).map_err(|e| io_error(path, e))?;
        let bundle: AuthorityBundle =
            serde_json::from_slice(&bytes).map_err(|e| io_error(path, e))?;
        if bundle.version != 1 {
            return Err(io_error(path, "unsupported authority bundle version"));
        }
        Ok(bundle)
    }
}

/// Settings an authority issues with.
#[derive(Clone, Copy, Debug)]
pub struct AuthoritySettings {
    pub policy_version: u32,
    pub cert_validity_ms: i64,
    /// How long an enrollment unknown here is waited for before it is refused: a package
    /// written on another node reaches this authority by replication, usually within seconds.
    /// The refusal stays the same answer as for a forged, used or expired token.
    pub enrollment_wait_ms: i64,
}

/// See [`AuthoritySettings::enrollment_wait_ms`].
pub const DEFAULT_ENROLLMENT_WAIT_MS: i64 = 10_000;

impl Default for AuthoritySettings {
    fn default() -> Self {
        AuthoritySettings {
            policy_version: 1,
            cert_validity_ms: DEFAULT_CERT_VALIDITY_MS,
            enrollment_wait_ms: DEFAULT_ENROLLMENT_WAIT_MS,
        }
    }
}

/// An authority keeps the certificate it issued for an enrollment this long after the
/// consumption (or until the enrollment expires, if sooner), so that the joiner can have it
/// again when the answer was lost (see [`Authority::enroll`]). It covers `join`'s 60 s window
/// and auto-join's default 15-minute deadline.
pub const REDELIVERY_WINDOW_MS: i64 = 15 * 60 * 1000;

/// An authority keeps the certificates it issued for at most this many enrollments. Past
/// that, the oldest consumption is forgotten first.
pub const MAX_REDELIVERABLE: usize = 256;

/// Whether an enrollment's answer was given for the first time, or again to the joiner that
/// lost it (see [`Authority::enroll`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    First,
    Again,
}

/// What this authority issued for an enrollment it consumed: public material only, kept in
/// memory until `until_ms`.
struct Consumed {
    node: NodeId,
    endpoints: Endpoints,
    issued: IssuedCertificate,
    generation: u64,
    consumed_at_ms: i64,
    until_ms: i64,
}

pub struct Authority {
    ca: CertificateAuthority,
    cluster_id: Uuid,
    id: NodeId,
    registry: Arc<dyn MeshRegistry>,
    settings: AuthoritySettings,
    /// Serializes consumption, so this authority accepts each enrollment once. Holds what each
    /// recent consumption issued, by enrollment id, for its own joiner only.
    consume: tokio::sync::Mutex<BTreeMap<Uuid, Consumed>>,
}

impl std::fmt::Debug for Authority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Authority")
            .field("cluster_id", &self.cluster_id)
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// The shortest time between renewals a member may ask for: an hour, or a twentieth of the
/// certificate's validity when that is shorter.
pub fn renewal_interval_ms(validity_ms: i64) -> i64 {
    (validity_ms / 20).min(3_600_000)
}

fn validity_at(now_ms: i64, length_ms: i64) -> Validity {
    let at = |ms: i64| {
        OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
            .unwrap_or(OffsetDateTime::UNIX_EPOCH)
    };
    Validity {
        not_before: at(now_ms - SKEW_ALLOWANCE_MS),
        not_after: at(now_ms + length_ms),
    }
}

impl Authority {
    pub fn new(
        ca: CertificateAuthority,
        cluster_id: Uuid,
        id: NodeId,
        registry: Arc<dyn MeshRegistry>,
        settings: AuthoritySettings,
    ) -> Authority {
        Authority {
            ca,
            cluster_id,
            id,
            registry,
            settings,
            consume: tokio::sync::Mutex::new(BTreeMap::new()),
        }
    }

    /// A new ML-DSA-65 CA for a new mesh, valid ten years.
    pub fn generate_ca(cluster_id: Uuid) -> Result<CertificateAuthority, AuthorityError> {
        Ok(CertificateAuthority::generate(
            &format!("meshuptime mesh {cluster_id}"),
            KeyKind::MlDsa65,
            Validity::days(3650),
        )?)
    }

    /// The authority held under `paths`, if this node holds one.
    pub fn load(
        paths: &MeshPaths,
        cluster_id: Uuid,
        id: NodeId,
        registry: Arc<dyn MeshRegistry>,
        settings: AuthoritySettings,
    ) -> Result<Option<Authority>, AuthorityError> {
        let key_path = paths.authority_key();
        if !key_path.exists() {
            return Ok(None);
        }
        let read = |p: &Path| std::fs::read_to_string(p).map_err(|e| io_error(p, e));
        let ca = CertificateAuthority::load(&read(&paths.authority_cert())?, &read(&key_path)?)?;
        Ok(Some(Authority::new(ca, cluster_id, id, registry, settings)))
    }

    /// Writes the CA certificate and key under `paths` (key mode 0600).
    pub fn save(&self, paths: &MeshPaths) -> Result<(), AuthorityError> {
        let cert = paths.authority_cert();
        let key = paths.authority_key();
        write_atomic(&cert, self.ca.certificate_pem().as_bytes(), 0o644)
            .map_err(|e| io_error(&cert, e))?;
        write_atomic(&key, self.ca.key_pem().as_bytes(), 0o600).map_err(|e| io_error(&key, e))
    }

    pub fn bundle(&self) -> AuthorityBundle {
        AuthorityBundle {
            version: 1,
            cluster_id: self.cluster_id,
            ca_cert_pem: self.ca.certificate_pem(),
            ca_key_pem: self.ca.key_pem(),
        }
    }

    pub fn ca_pem(&self) -> String {
        self.ca.certificate_pem()
    }

    pub fn id(&self) -> NodeId {
        self.id
    }

    fn issue(
        &self,
        node: NodeId,
        name: &str,
        public_key_b64: &str,
        endpoints: &Endpoints,
        now_ms: i64,
    ) -> Result<IssuedCertificate, AuthorityError> {
        let spki = STANDARD
            .decode(public_key_b64.trim())
            .map_err(|_| AuthorityError::Invalid("public_key is not base64".into()))?;
        let (ips, dns_names) = sans_for(endpoints)?;
        Ok(self.ca.issue_node(
            &spki,
            &EndEntitySpec {
                common_name: name.to_string(),
                ips,
                dns_names,
                uris: vec![
                    identity_uri::node(node.as_uuid()),
                    identity_uri::cluster(self.cluster_id),
                ],
                server_auth: true,
                client_auth: true,
            },
            validity_at(now_ms, self.settings.cert_validity_ms),
        )?)
    }

    fn certificate_record(
        &self,
        node: NodeId,
        issued: &IssuedCertificate,
        generation: u64,
    ) -> Result<CertificateRecord, AuthorityError> {
        let info = inspect(&issued.der).map_err(|e| AuthorityError::Invalid(e.to_string()))?;
        Ok(CertificateRecord {
            serial: hex::encode(&issued.serial),
            node_id: node,
            generation,
            not_before: TimestampMs(info.not_before * 1000),
            not_after: TimestampMs(info.not_after * 1000),
            issued_by: self.id,
        })
    }

    async fn issued(
        &self,
        issued: &IssuedCertificate,
        generation: u64,
    ) -> Result<Issued, AuthorityError> {
        let crl = self.newest_verified_crl().await?;
        let info = inspect(&issued.der).map_err(|e| AuthorityError::Invalid(e.to_string()))?;
        Ok(Issued {
            certificate_pem: issued.pem.clone(),
            ca_pem: self.ca.certificate_pem(),
            crl_number: crl.as_ref().map(|(c, _)| c.number),
            crl_pem: crl.map(|(_, pem)| pem),
            credential_generation: generation,
            not_after: info.not_after,
        })
    }

    /// What a list says, if this mesh's CA signed it.
    pub fn verify_crl(&self, crl_pem: &str) -> Option<CrlContents> {
        verify_crl(
            &TransportPolicy::approved(),
            &[self.ca.certificate()],
            crl_pem,
        )
        .ok()
    }

    /// The registry's newest list by its signed number, among those the CA signed. The number
    /// stored beside a list is never trusted.
    pub async fn newest_verified_crl(
        &self,
    ) -> Result<Option<(CrlContents, String)>, AuthorityError> {
        Ok(self
            .registry
            .mesh_crls()
            .await?
            .into_iter()
            .filter_map(Result::ok)
            .filter_map(|row| self.verify_crl(&row.crl_pem).map(|c| (c, row.crl_pem)))
            .max_by_key(|(c, _)| c.number))
    }

    async fn revoked_nodes(&self) -> Result<BTreeSet<NodeId>, AuthorityError> {
        Ok(self
            .registry
            .mesh_revocations()
            .await?
            .into_iter()
            .filter_map(Result::ok)
            .map(|r| r.node_id)
            .collect())
    }

    async fn next_generation(&self, node: NodeId) -> Result<u64, AuthorityError> {
        Ok(self
            .registry
            .mesh_certificates(node)
            .await?
            .into_iter()
            .filter_map(Result::ok)
            .map(|c| c.generation)
            .max()
            .unwrap_or(0)
            + 1)
    }

    /// The certificate for this authority's own node, issued without the registry: at `init`
    /// the database is not running yet. [`Authority::ensure_self_registered`] records it later.
    pub fn issue_own(
        &self,
        name: &str,
        public_key_b64: &str,
        endpoints: &Endpoints,
        now_ms: i64,
    ) -> Result<IssuedCertificate, AuthorityError> {
        self.issue(self.id, name, public_key_b64, endpoints, now_ms)
    }

    /// Records this node as a member, and `certificate_pem` as its certificate of `generation`,
    /// when they are missing. Idempotent; `true` when something was written.
    pub async fn ensure_self_registered(
        &self,
        name: &str,
        certificate_pem: &str,
        generation: u64,
        now_ms: i64,
    ) -> Result<bool, AuthorityError> {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject as _;
        let der = CertificateDer::from_pem_slice(certificate_pem.as_bytes())
            .map_err(|e| AuthorityError::Invalid(e.to_string()))?;
        let info = inspect(&der).map_err(|e| AuthorityError::Invalid(e.to_string()))?;
        let record = CertificateRecord {
            serial: hex::encode(&info.serial),
            node_id: self.id,
            generation,
            not_before: TimestampMs(info.not_before * 1000),
            not_after: TimestampMs(info.not_after * 1000),
            issued_by: self.id,
        };
        let member = MemberRecord {
            node_id: self.id,
            cluster_id: self.cluster_id,
            name: name.to_string(),
            role: MemberRole::Full,
            enrollment_id: Uuid::nil(),
            enrolled_at: TimestampMs(now_ms),
            enrolled_by: self.id,
        };
        let receipt = self
            .registry
            .apply_mesh(&[
                MeshWrite::InsertMember(member),
                MeshWrite::InsertCertificate(record),
            ])
            .await?;
        Ok(receipt.applied)
    }

    /// Enrolls this authority's own node (at `init`): a member row and a first certificate.
    pub async fn enroll_self(
        &self,
        name: &str,
        public_key_b64: &str,
        endpoints: &Endpoints,
        now_ms: i64,
    ) -> Result<Issued, AuthorityError> {
        let issued = self.issue(self.id, name, public_key_b64, endpoints, now_ms)?;
        let generation = self.next_generation(self.id).await?;
        let member = MemberRecord {
            node_id: self.id,
            cluster_id: self.cluster_id,
            name: name.to_string(),
            role: MemberRole::Full,
            enrollment_id: Uuid::nil(),
            enrolled_at: TimestampMs(now_ms),
            enrolled_by: self.id,
        };
        self.registry
            .apply_mesh(&[
                MeshWrite::InsertMember(member),
                MeshWrite::InsertCertificate(
                    self.certificate_record(self.id, &issued, generation)?,
                ),
            ])
            .await?;
        self.issued(&issued, generation).await
    }

    /// Waits up to `enrollment_wait_ms` for an enrollment this node doesn't know yet (it may
    /// still be replicating from the node that wrote it). Returns either way; the caller's
    /// lookup then decides, so nothing about the enrollment is revealed by the wait.
    async fn await_enrollment(&self, id: Uuid) -> Result<(), AuthorityError> {
        let wait = std::time::Duration::from_millis(
            u64::try_from(self.settings.enrollment_wait_ms).unwrap_or(0),
        );
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            if self.registry.mesh_enrollment(id).await?.is_some() {
                return Ok(());
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return Ok(());
            }
            tokio::time::sleep((deadline - now).min(std::time::Duration::from_millis(200))).await;
        }
    }

    /// Accepts a joining node: checks the one-time token, issues its certificate, and records
    /// the member, the certificate and the consumption in one transaction.
    ///
    /// Once its consumption is recorded, a token is refused with the same answer as an unknown
    /// or expired one, with one exception. The joiner that spent it may lose the answer after
    /// the consumption committed: the write's outcome was unknown, the store failed while the
    /// answer was built, or the reply never arrived. When that joiner asks again, it gets the
    /// certificate already issued for it, never a new one. Its request must carry:
    /// - the same token, still unexpired;
    /// - the same node id;
    /// - the same public key, so only the holder of its private key can use the answer;
    /// - the same addresses.
    ///
    /// The certificate must still be the node's newest, and the node must not be revoked. Only
    /// this authority gives it again, from memory, for [`REDELIVERY_WINDOW_MS`] after the
    /// consumption (see also [`MAX_REDELIVERABLE`]). After a restart, or at another authority,
    /// the token is refused as before. In practice only the same `join` run can ask again: a
    /// new run generates a new key.
    pub async fn enroll(
        &self,
        request: &EnrollRequest,
        now_ms: i64,
    ) -> Result<EnrollResponse, AuthorityError> {
        self.enroll_with_delivery(request, now_ms)
            .await
            .map(|(response, _)| response)
    }

    /// [`Authority::enroll`], saying whether the answer was given before.
    pub async fn enroll_with_delivery(
        &self,
        request: &EnrollRequest,
        now_ms: i64,
    ) -> Result<(EnrollResponse, Delivery), AuthorityError> {
        check_version(request.protocol)?;
        if request.policy_version != self.settings.policy_version {
            return Err(AuthorityError::Invalid(format!(
                "policy version {} (this mesh enforces {})",
                request.policy_version, self.settings.policy_version
            )));
        }
        if token_enrollment_id(&request.token) != Some(request.enrollment_id) {
            return Err(AuthorityError::EnrollmentInvalid);
        }
        self.await_enrollment(request.enrollment_id).await?;
        let mut consumed = self.consume.lock().await;
        consumed.retain(|_, c| now_ms < c.until_ms);
        let enrollment = match self.registry.mesh_enrollment(request.enrollment_id).await? {
            Some(Ok(enrollment)) => enrollment,
            _ => return Err(AuthorityError::EnrollmentInvalid),
        };
        let presented = token_hash(&request.token);
        let matches: bool = presented
            .as_bytes()
            .ct_eq(enrollment.token_hash.as_bytes())
            .into();
        if !matches || now_ms >= enrollment.expires_at.0 {
            return Err(AuthorityError::EnrollmentInvalid);
        }
        if let Some(used) = self
            .registry
            .mesh_enrollment_use(request.enrollment_id)
            .await?
        {
            return match (used, consumed.get(&request.enrollment_id)) {
                (Ok(used), Some(earlier)) if used.node_id == request.node_id => self
                    .redeliver(request, &enrollment, earlier)
                    .await
                    .map(|response| (response, Delivery::Again)),
                _ => Err(AuthorityError::EnrollmentInvalid),
            };
        }
        let node = request.node_id;
        if self.revoked_nodes().await?.contains(&node) {
            return Err(AuthorityError::Revoked(node));
        }
        let members: BTreeMap<NodeId, MemberRecord> = self
            .registry
            .mesh_members()
            .await?
            .into_iter()
            .filter_map(Result::ok)
            .map(|m| (m.node_id, m))
            .collect();
        match enrollment.node_id {
            Some(bound) if bound != node => return Err(AuthorityError::EnrollmentInvalid),
            None if members.contains_key(&node) => {
                return Err(AuthorityError::AlreadyEnrolled(node));
            }
            _ => {}
        }
        let issued = self.issue(
            node,
            &enrollment.name,
            &request.public_key,
            &request.endpoints,
            now_ms,
        )?;
        let generation = self.next_generation(node).await?;
        let mut writes = Vec::new();
        if !members.contains_key(&node) {
            writes.push(MeshWrite::InsertMember(MemberRecord {
                node_id: node,
                cluster_id: self.cluster_id,
                name: enrollment.name.clone(),
                role: enrollment.role,
                enrollment_id: enrollment.enrollment_id,
                enrolled_at: TimestampMs(now_ms),
                enrolled_by: self.id,
            }));
        }
        writes.push(MeshWrite::InsertCertificate(
            self.certificate_record(node, &issued, generation)?,
        ));
        writes.push(MeshWrite::InsertEnrollmentUse(EnrollmentUse {
            enrollment_id: enrollment.enrollment_id,
            node_id: node,
            used_at: TimestampMs(now_ms),
            used_by: self.id,
        }));
        // Kept before the write: if its outcome is unknown, it may have committed. Room is made
        // first, so this entry is never the one forgotten.
        if !consumed.contains_key(&enrollment.enrollment_id)
            && consumed.len() >= MAX_REDELIVERABLE
            && let Some(oldest) = consumed
                .iter()
                .min_by_key(|(_, c)| c.consumed_at_ms)
                .map(|(id, _)| *id)
        {
            consumed.remove(&oldest);
        }
        consumed.insert(
            enrollment.enrollment_id,
            Consumed {
                node,
                endpoints: request.endpoints.clone(),
                issued: issued.clone(),
                generation,
                consumed_at_ms: now_ms,
                until_ms: enrollment
                    .expires_at
                    .0
                    .min(now_ms.saturating_add(REDELIVERY_WINDOW_MS)),
            },
        );
        self.registry.apply_mesh(&writes).await?;
        self.enroll_response(node, &enrollment, &issued, generation)
            .await
            .map(|response| (response, Delivery::First))
    }

    /// The certificate an earlier consumption issued, again, when `request` comes from the same
    /// joiner (see [`Authority::enroll`]); otherwise the usual refusal.
    async fn redeliver(
        &self,
        request: &EnrollRequest,
        enrollment: &EnrollmentRecord,
        earlier: &Consumed,
    ) -> Result<EnrollResponse, AuthorityError> {
        let node = request.node_id;
        let same_key = match (
            STANDARD.decode(request.public_key.trim()),
            spki(&earlier.issued.der),
        ) {
            (Ok(requested), Ok(issued)) => requested == issued,
            _ => false,
        };
        // Defence in depth: `earlier.node != node` cannot decide alone. The key check and the
        // recorded-certificate check below already refuse every request it would.
        if earlier.node != node || !same_key || earlier.endpoints != request.endpoints {
            return Err(AuthorityError::EnrollmentInvalid);
        }
        if self.revoked_nodes().await?.contains(&node) {
            return Err(AuthorityError::EnrollmentInvalid);
        }
        // Still the node's newest certificate, as recorded with the consumption.
        let serial = hex::encode(&earlier.issued.serial);
        let certificates: Vec<CertificateRecord> = self
            .registry
            .mesh_certificates(node)
            .await?
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        let recorded = certificates
            .iter()
            .any(|c| c.serial == serial && c.generation == earlier.generation);
        let superseded = certificates
            .iter()
            .any(|c| c.serial != serial && c.generation >= earlier.generation);
        if !recorded || superseded {
            return Err(AuthorityError::EnrollmentInvalid);
        }
        self.enroll_response(node, enrollment, &earlier.issued, earlier.generation)
            .await
    }

    async fn enroll_response(
        &self,
        node: NodeId,
        enrollment: &EnrollmentRecord,
        issued: &IssuedCertificate,
        generation: u64,
    ) -> Result<EnrollResponse, AuthorityError> {
        Ok(EnrollResponse {
            protocol: PROTOCOL_VERSION,
            cluster_id: self.cluster_id,
            node_id: node,
            name: enrollment.name.clone(),
            role: enrollment.role,
            policy_version: self.settings.policy_version,
            issued: self.issued(issued, generation).await?,
            bootstrap: bootstrap_hints(&*self.registry, node).await?,
        })
    }

    /// Renews a member's certificate for a key and addresses of its own choosing. The new
    /// certificate always names the caller (`peer`, from its verified certificate), never
    /// anyone else.
    pub async fn renew(
        &self,
        peer: NodeId,
        request: &RenewRequest,
        now_ms: i64,
    ) -> Result<RenewResponse, AuthorityError> {
        check_version(request.protocol)?;
        if self.revoked_nodes().await?.contains(&peer) {
            return Err(AuthorityError::Revoked(peer));
        }
        let member = self
            .registry
            .mesh_members()
            .await?
            .into_iter()
            .filter_map(Result::ok)
            .find(|m| m.node_id == peer)
            .ok_or(AuthorityError::NotMember(peer))?;
        // At most two certificates per interval: enrollment and a renewal right after it (an
        // address that changed on start), or two renewals.
        let since = now_ms - renewal_interval_ms(self.settings.cert_validity_ms);
        let recent = self
            .registry
            .mesh_certificates(peer)
            .await?
            .into_iter()
            .filter_map(Result::ok)
            .filter(|c| c.not_before.0 + SKEW_ALLOWANCE_MS > since)
            .count();
        if recent >= 2 {
            return Err(AuthorityError::TooSoon);
        }
        let issued = self.issue(
            peer,
            &member.name,
            &request.public_key,
            &request.endpoints,
            now_ms,
        )?;
        let generation = self.next_generation(peer).await?;
        self.registry
            .apply_mesh(&[MeshWrite::InsertCertificate(
                self.certificate_record(peer, &issued, generation)?,
            )])
            .await?;
        Ok(RenewResponse {
            protocol: PROTOCOL_VERSION,
            issued: self.issued(&issued, generation).await?,
        })
    }

    /// Issues a new revocation list when the newest verified one misses a revoked certificate,
    /// or is close to expiring. The new list keeps every serial the newest list revoked (this
    /// authority's view of the registry may lag another's), plus every certificate of a revoked
    /// member, except certificates the registry shows expired more than a day ago: they are
    /// refused anyway, and dropping them bounds the list. Returns the list stored, if any.
    pub async fn refresh_crl(&self, now_ms: i64) -> Result<Option<CrlRecord>, AuthorityError> {
        let expired_before = now_ms - 24 * 3600 * 1000;
        let revoked_certs: Vec<CertificateRecord> = self
            .registry
            .mesh_revoked_certificates()
            .await?
            .into_iter()
            .filter_map(Result::ok)
            .collect();
        let long_expired: BTreeSet<&str> = revoked_certs
            .iter()
            .filter(|c| c.not_after.0 < expired_before)
            .map(|c| c.serial.as_str())
            .collect();
        let newest = self.newest_verified_crl().await?;
        let mut desired: BTreeSet<String> = revoked_certs
            .iter()
            .filter(|c| c.not_after.0 >= expired_before)
            .map(|c| c.serial.clone())
            .collect();
        if let Some((contents, _)) = &newest {
            desired.extend(
                contents
                    .serials
                    .iter()
                    .filter(|s| !long_expired.contains(s.as_str()))
                    .cloned(),
            );
        }
        if let Some((contents, _)) = &newest {
            let fresh = contents
                .next_update
                .is_some_and(|t| t * 1000 - now_ms > CRL_REFRESH_BEFORE_MS);
            if contents.serials == desired && fresh {
                return Ok(None);
            }
        }
        let number = newest.as_ref().map_or(0, |(c, _)| c.number) + 1;
        let serials: Vec<Vec<u8>> = desired.iter().filter_map(|s| hex::decode(s).ok()).collect();
        let crl_pem = self
            .ca
            .crl(number, &serials, validity_at(now_ms, CRL_VALIDITY_MS))?;
        let record = CrlRecord {
            authority_id: self.id,
            number,
            crl_pem,
            revoked_count: u32::try_from(serials.len()).unwrap_or(u32::MAX),
            issued_at: TimestampMs(now_ms),
        };
        self.registry
            .apply_mesh(&[MeshWrite::PutCrl(record.clone())])
            .await?;
        Ok(Some(record))
    }
}

/// The registry's newest list by the number signed inside it (read, not verified: callers
/// that act on a list verify it). Unparseable lists are skipped.
pub fn newest_signed_crl(crls: &[CrlRecord]) -> Option<(u64, String)> {
    crls.iter()
        .filter_map(|c| parse_crl(&c.crl_pem).map(|(_, _, n)| (n, c.crl_pem.clone())))
        .max_by_key(|(n, _)| *n)
}

/// The serials (lowercase hex) a PEM revocation list revokes; empty when it does not parse.
pub fn crl_serials(crl_pem: &str) -> BTreeSet<String> {
    parse_crl(crl_pem)
        .map(|(serials, _, _)| serials)
        .unwrap_or_default()
}

fn parse_crl(crl_pem: &str) -> Option<(BTreeSet<String>, Option<i64>, u64)> {
    use rustls::pki_types::CertificateRevocationListDer;
    use rustls::pki_types::pem::PemObject as _;
    use x509_parser::prelude::FromDer as _;
    let der = CertificateRevocationListDer::from_pem_slice(crl_pem.as_bytes()).ok()?;
    let (_, crl) = x509_parser::revocation_list::CertificateRevocationList::from_der(&der).ok()?;
    let serials = crl
        .iter_revoked_certificates()
        .map(|r| hex::encode(r.user_certificate.to_bytes_be()))
        .collect();
    let next = crl.next_update().map(|t| t.timestamp() * 1000);
    let number = match crl.crl_number()?.to_u64_digits().as_slice() {
        [] => 0,
        [n] => *n,
        _ => return None,
    };
    Some((serials, next, number))
}

/// The subject alternative names a node's certificate carries for its advertised endpoints:
/// IP addresses as IP SANs, host names as DNS SANs.
pub fn sans_for(endpoints: &Endpoints) -> Result<(Vec<IpAddr>, Vec<String>), AuthorityError> {
    let mut ips = BTreeSet::new();
    let mut names = BTreeSet::new();
    if let Some(gossip) = endpoints.gossip {
        ips.insert(gossip.ip());
    }
    for addr in [&endpoints.peer, &endpoints.enroll].into_iter().flatten() {
        let (host, _) = split_host_port(addr)
            .ok_or_else(|| AuthorityError::Invalid(format!("{addr:?} is not host:port")))?;
        match host.parse::<IpAddr>() {
            Ok(ip) => {
                ips.insert(ip);
            }
            Err(_) => {
                if !valid_dns_name(host) {
                    return Err(AuthorityError::Invalid(format!(
                        "{host:?} is not a host name"
                    )));
                }
                names.insert(host.to_ascii_lowercase());
            }
        }
    }
    if let Some(ip) = ips
        .iter()
        .find(|ip| ip.is_unspecified() || ip.is_multicast())
    {
        return Err(AuthorityError::Invalid(format!(
            "{ip} cannot be an advertised address"
        )));
    }
    if ips.is_empty() && names.is_empty() {
        return Err(AuthorityError::Invalid("no advertised address".into()));
    }
    if ips.len() > MAX_SAN_IPS || names.len() > MAX_SAN_NAMES {
        return Err(AuthorityError::Invalid(
            "too many advertised addresses".into(),
        ));
    }
    Ok((ips.into_iter().collect(), names.into_iter().collect()))
}

fn valid_dns_name(host: &str) -> bool {
    host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// Authorized full members to bootstrap from: enrolled, not revoked, with advertised gossip
/// endpoints, other than `exclude`. Ordered by node id; at most 16.
pub async fn bootstrap_hints(
    registry: &dyn MeshRegistry,
    exclude: NodeId,
) -> Result<Vec<PeerHint>, AuthorityError> {
    let revoked: BTreeSet<NodeId> = registry
        .mesh_revocations()
        .await?
        .into_iter()
        .filter_map(Result::ok)
        .map(|r| r.node_id)
        .collect();
    let members: BTreeMap<NodeId, MemberRecord> = registry
        .mesh_members()
        .await?
        .into_iter()
        .filter_map(Result::ok)
        .filter(|m| m.role.replicates() && m.node_id != exclude && !revoked.contains(&m.node_id))
        .map(|m| (m.node_id, m))
        .collect();
    let mut hints = Vec::new();
    for record in registry
        .mesh_endpoints()
        .await?
        .into_iter()
        .filter_map(Result::ok)
    {
        let Some(member) = members.get(&record.node_id) else {
            continue;
        };
        let Ok(endpoints) = serde_json::from_str::<Endpoints>(&record.endpoints_json) else {
            continue;
        };
        if endpoints.gossip.is_none() {
            continue;
        }
        hints.push(PeerHint {
            node_id: member.node_id,
            name: member.name.clone(),
            role: member.role,
            endpoints,
            region: record.region,
            zone: (!record.zone.is_empty()).then_some(record.zone),
            verified_at_ms: 0,
            authority: false,
        });
        if hints.len() == MAX_HINTS {
            break;
        }
    }
    Ok(hints)
}

/// Records a new one-time enrollment and returns the package to hand to the joining node.
/// Any member can create one: it only needs the trust bundle, not the CA key.
#[allow(clippy::too_many_arguments)]
pub async fn create_enrollment(
    registry: &dyn MeshRegistry,
    cluster_id: Uuid,
    ca_pem: &str,
    endpoints: Vec<String>,
    name: &str,
    role: MemberRole,
    node_id: Option<NodeId>,
    ttl_ms: i64,
    created_by: NodeId,
    now_ms: i64,
) -> Result<Package, AuthorityError> {
    if endpoints.is_empty() {
        return Err(AuthorityError::Invalid(
            "no enrollment endpoint to put in the package".into(),
        ));
    }
    if !(60_000..=MAX_ENROLLMENT_TTL_MS).contains(&ttl_ms) {
        return Err(AuthorityError::Invalid(
            "the enrollment lifetime must be between 1 minute and 7 days".into(),
        ));
    }
    let enrollment_id = Uuid::now_v7();
    let token = new_token(enrollment_id);
    let record = EnrollmentRecord {
        enrollment_id,
        token_hash: token_hash(&token),
        name: name.to_string(),
        role,
        node_id,
        expires_at: TimestampMs(now_ms + ttl_ms),
        created_at: TimestampMs(now_ms),
        created_by,
    };
    registry
        .apply_mesh(&[MeshWrite::InsertEnrollment(record)])
        .await
        .map_err(|e| match e {
            StorageError::Rejected(m) => AuthorityError::Invalid(m),
            other => AuthorityError::Storage(other),
        })?;
    Ok(Package {
        version: PACKAGE_VERSION,
        cluster_id,
        enrollment_id,
        token,
        ca_pem: ca_pem.to_string(),
        endpoints,
        name: name.to_string(),
        role,
        node_id,
        expires_at_ms: now_ms + ttl_ms,
        policy_version: 1,
    })
}

/// Revokes a node permanently. Takes effect at once in the peer protocol; authorities then
/// issue a list that Corrosion enforces after its next restart.
/// Whether `node` has held this mesh's certificate authority: it enrolled a member (itself
/// included) or published a revocation list. Revoking such a node does not take the CA key
/// from it; only a CA rotation does.
pub async fn has_acted_as_authority(
    registry: &dyn MeshRegistry,
    node: NodeId,
) -> Result<bool, AuthorityError> {
    let enrolled = registry
        .mesh_members()
        .await?
        .into_iter()
        .filter_map(Result::ok)
        .any(|m| m.enrolled_by == node);
    if enrolled {
        return Ok(true);
    }
    Ok(registry
        .mesh_crls()
        .await?
        .into_iter()
        .filter_map(Result::ok)
        .any(|c| c.authority_id == node))
}

pub async fn revoke(
    registry: &dyn MeshRegistry,
    node: NodeId,
    by: NodeId,
    reason: &str,
    now_ms: i64,
) -> Result<bool, AuthorityError> {
    let receipt = registry
        .apply_mesh(&[MeshWrite::InsertRevocation(RevocationRecord {
            node_id: node,
            revoked_at: TimestampMs(now_ms),
            revoked_by: by,
            reason: reason.to_string(),
        })])
        .await?;
    Ok(receipt.applied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshuptime_pqtls::pki::NodeKey;
    use meshuptime_storage::memory::MemoryStore;

    const NOW: i64 = 1_765_000_000_000;

    struct Fixture {
        store: Arc<MemoryStore>,
        authority: Authority,
        cluster: Uuid,
    }

    fn node() -> NodeId {
        NodeId::from_uuid(Uuid::now_v7())
    }

    fn fixture() -> Fixture {
        fixture_with(AuthoritySettings::default())
    }

    fn fixture_with(settings: AuthoritySettings) -> Fixture {
        let store = Arc::new(MemoryStore::new());
        let cluster = Uuid::now_v7();
        let authority = Authority::new(
            Authority::generate_ca(cluster).unwrap(),
            cluster,
            node(),
            store.clone(),
            settings,
        );
        Fixture {
            store,
            authority,
            cluster,
        }
    }

    fn endpoints(ip: &str) -> Endpoints {
        Endpoints {
            peer: Some(format!("{ip}:8790")),
            enroll: Some(format!("{ip}:8791")),
            gossip: Some(format!("{ip}:8787").parse().unwrap()),
            api: None,
        }
    }

    fn public_key() -> String {
        STANDARD.encode(NodeKey::generate().unwrap().spki_der())
    }

    impl Fixture {
        async fn package(&self, name: &str, node_id: Option<NodeId>) -> Package {
            create_enrollment(
                &*self.store,
                self.cluster,
                &self.authority.ca_pem(),
                vec!["10.0.0.1:8791".into()],
                name,
                MemberRole::Full,
                node_id,
                3_600_000,
                self.authority.id(),
                NOW,
            )
            .await
            .unwrap()
        }

        fn request(&self, package: &Package, node: NodeId) -> EnrollRequest {
            EnrollRequest {
                protocol: PROTOCOL_VERSION,
                enrollment_id: package.enrollment_id,
                token: package.token.clone(),
                node_id: node,
                public_key: public_key(),
                name: package.name.clone(),
                region: "eu".into(),
                zone: None,
                endpoints: endpoints("10.0.0.2"),
                policy_version: 1,
            }
        }

        /// Enrolls `request`'s node but loses the answer after the consumption committed:
        /// the store goes away right after the write (or, with `lose_the_answer`, the write's
        /// own answer is lost too). Then the store comes back.
        async fn enroll_losing_the_answer(
            &self,
            request: &EnrollRequest,
            lose_the_answer: bool,
            now_ms: i64,
        ) {
            let failure = if lose_the_answer {
                StorageError::AmbiguousWrite("timed out after sending".into())
            } else {
                StorageError::Unavailable("restarting".into())
            };
            self.store
                .fail_after_next_mesh_write(failure, lose_the_answer);
            let lost = self.authority.enroll(request, now_ms).await;
            assert!(matches!(lost, Err(AuthorityError::Storage(_))), "{lost:?}");
            self.store.set_failure(None);
            let used = self
                .store
                .mesh_enrollment_use(request.enrollment_id)
                .await
                .unwrap()
                .expect("the enrollment was not consumed")
                .unwrap();
            assert_eq!(used.node_id, request.node_id);
        }
    }

    #[tokio::test]
    async fn a_joiner_whose_answer_was_lost_after_the_consumption_gets_it_again() {
        for lose_the_answer in [false, true] {
            let f = fixture();
            let package = f.package("node-b", None).await;
            let joiner = node();
            let request = f.request(&package, joiner);
            f.enroll_losing_the_answer(&request, lose_the_answer, NOW + 1)
                .await;
            // The same joiner asks again: its certificate, not a refusal, and said to be a
            // second delivery.
            let (again, delivery) = f
                .authority
                .enroll_with_delivery(&request, NOW + 2)
                .await
                .unwrap_or_else(|e| panic!("lose_the_answer = {lose_the_answer}: {e:?}"));
            assert_eq!(delivery, Delivery::Again);
            assert_eq!(again.node_id, joiner);
            assert_eq!(again.name, "node-b");
            assert_eq!(again.issued.credential_generation, 1);
            let der = rustls::pki_types::CertificateDer::from_pem_slice(
                again.issued.certificate_pem.as_bytes(),
            )
            .unwrap();
            assert_eq!(
                spki(&der).unwrap(),
                STANDARD.decode(&request.public_key).unwrap(),
                "a certificate for another key"
            );
            let info = inspect(&der).unwrap();
            assert_eq!(
                identity_uri::parse(&info.uris),
                Some((joiner.as_uuid(), f.cluster))
            );
            // It is the certificate the consumption recorded: nothing new was issued.
            let certs = f.store.mesh_certificates(joiner).await.unwrap();
            assert_eq!(certs.len(), 1);
            assert_eq!(hex::encode(&info.serial), certs[0].clone().unwrap().serial);
            // Asking once more gives the same answer.
            let third = f.authority.enroll(&request, NOW + 3).await.unwrap();
            assert_eq!(third.issued.certificate_pem, again.issued.certificate_pem);
            // An enrollment answered the first time is a first delivery.
            let fresh = f.request(&f.package("node-c", None).await, node());
            let (_, delivery) = f
                .authority
                .enroll_with_delivery(&fresh, NOW + 4)
                .await
                .unwrap();
            assert_eq!(delivery, Delivery::First);
        }
    }

    fn refused(result: Result<EnrollResponse, AuthorityError>) -> bool {
        matches!(result, Err(AuthorityError::EnrollmentInvalid))
    }

    #[tokio::test]
    async fn after_a_lost_answer_the_token_stays_spent_for_any_other_node_key_or_address() {
        let f = fixture();
        let package = f.package("node-b", None).await;
        let joiner = node();
        let request = f.request(&package, joiner);
        f.enroll_losing_the_answer(&request, false, NOW + 1).await;
        let mut same_key_other_node = request.clone();
        same_key_other_node.node_id = node();
        let mut other_addresses = request.clone();
        other_addresses.endpoints = endpoints("10.0.0.3");
        let mut forged = request.clone();
        forged.token = new_token(package.enrollment_id);
        for (what, attempt) in [
            ("another node", f.request(&package, node())),
            ("another node with the joiner's key", same_key_other_node),
            (
                "the joiner's node with another key",
                f.request(&package, joiner),
            ),
            ("other addresses", other_addresses),
            ("a forged token", forged),
        ] {
            assert!(
                refused(f.authority.enroll(&attempt, NOW + 2).await),
                "{what}"
            );
        }
        // Nothing was issued to them, and the joiner itself still gets its answer.
        assert_eq!(f.store.mesh_certificates(joiner).await.unwrap().len(), 1);
        f.authority.enroll(&request, NOW + 3).await.unwrap();
    }

    #[tokio::test]
    async fn a_lost_answer_is_not_given_again_once_the_token_expired() {
        let f = fixture();
        let package = f.package("node-b", None).await;
        let expires = package.expires_at_ms;
        let request = f.request(&package, node());
        f.enroll_losing_the_answer(&request, false, expires - 2)
            .await;
        f.authority.enroll(&request, expires - 1).await.unwrap();
        assert!(refused(f.authority.enroll(&request, expires).await));
    }

    #[tokio::test]
    async fn a_lost_answer_is_not_given_again_to_a_revoked_node() {
        let f = fixture();
        let joiner = node();
        let request = f.request(&f.package("node-b", None).await, joiner);
        f.enroll_losing_the_answer(&request, false, NOW + 1).await;
        revoke(&*f.store, joiner, f.authority.id(), "lost laptop", NOW + 2)
            .await
            .unwrap();
        assert!(refused(f.authority.enroll(&request, NOW + 3).await));
    }

    /// A package created at NOW that expires `ttl_ms` later.
    async fn package_expiring(f: &Fixture, name: &str, ttl_ms: i64) -> Package {
        create_enrollment(
            &*f.store,
            f.cluster,
            &f.authority.ca_pem(),
            vec!["10.0.0.1:8791".into()],
            name,
            MemberRole::Full,
            None,
            ttl_ms,
            f.authority.id(),
            NOW,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_lost_answer_is_given_again_for_fifteen_minutes_after_the_consumption_at_most() {
        const FIFTEEN_MINUTES: i64 = 15 * 60 * 1000;
        let f = fixture();
        // The package lasts an hour.
        let request = f.request(&f.package("node-b", None).await, node());
        f.enroll_losing_the_answer(&request, false, NOW + 1).await;
        f.authority
            .enroll(&request, NOW + 1 + FIFTEEN_MINUTES - 1)
            .await
            .unwrap();
        assert!(refused(
            f.authority
                .enroll(&request, NOW + 1 + FIFTEEN_MINUTES)
                .await
        ));
        // An enrollment that expires sooner than that is held only until it expires.
        let f = fixture();
        let package = package_expiring(&f, "node-c", 600_000).await;
        let request = f.request(&package, node());
        f.enroll_losing_the_answer(&request, false, NOW + 1).await;
        f.authority.enroll(&request, NOW + 599_999).await.unwrap();
        assert!(refused(f.authority.enroll(&request, NOW + 600_000).await));
    }

    #[tokio::test]
    async fn past_the_bound_the_oldest_consumption_is_forgotten_first() {
        let f = fixture();
        // The oldest consumption lasts longest; a later one expires first. Both lost their
        // answers.
        let oldest = f.request(&f.package("node-oldest", None).await, node());
        f.enroll_losing_the_answer(&oldest, false, NOW + 1).await;
        let soon = f.request(&package_expiring(&f, "node-soon", 600_000).await, node());
        f.enroll_losing_the_answer(&soon, false, NOW + 2).await;
        // Enough other enrollments to go past the bound by one.
        for i in 0..MAX_REDELIVERABLE - 1 {
            let package = f.package(&format!("node-{i}"), None).await;
            f.authority
                .enroll(&f.request(&package, node()), NOW + 3)
                .await
                .unwrap();
        }
        // The oldest consumption was forgotten: its token is simply spent now.
        assert!(refused(f.authority.enroll(&oldest, NOW + 4).await));
        f.authority.enroll(&soon, NOW + 4).await.unwrap();
    }

    #[tokio::test]
    async fn a_new_consumption_is_never_forgotten_before_its_own_write() {
        let f = fixture();
        for i in 0..MAX_REDELIVERABLE {
            let package = f.package(&format!("node-{i}"), None).await;
            f.authority
                .enroll(&f.request(&package, node()), NOW + 10)
                .await
                .unwrap();
        }
        // With every place taken, a consumption that expires first and carries the earliest
        // time (this authority's clock stepped back) still keeps its own answer.
        let late = f.request(&package_expiring(&f, "node-late", 600_000).await, node());
        f.enroll_losing_the_answer(&late, false, NOW + 5).await;
        f.authority.enroll(&late, NOW + 6).await.unwrap();
    }

    #[tokio::test]
    async fn a_certificate_is_given_again_only_as_the_registry_recorded_its_consumption() {
        // This authority's write was refused, so its certificate was never recorded (it would
        // be on no revocation list). A use row for the joiner shows up anyway: another
        // authority's consumption, still replicating, or a forged row. Nothing is given.
        let f = fixture();
        let package = f.package("node-b", None).await;
        let joiner = node();
        let request = f.request(&package, joiner);
        f.store
            .set_write_failure(Some(StorageError::Unavailable("restarting".into())));
        assert!(matches!(
            f.authority.enroll(&request, NOW + 1).await,
            Err(AuthorityError::Storage(_))
        ));
        f.store.set_write_failure(None);
        let used = MeshWrite::InsertEnrollmentUse(EnrollmentUse {
            enrollment_id: package.enrollment_id,
            node_id: joiner,
            used_at: TimestampMs(NOW + 1),
            used_by: node(),
        });
        f.store.apply_mesh(&[used]).await.unwrap();
        assert!(refused(f.authority.enroll(&request, NOW + 2).await));

        // The certificate is recorded, but the token was used by another node (the use row
        // that won is not the joiner's): the token is spent for the joiner too.
        let f = fixture();
        let package = f.package("node-b", None).await;
        let joiner = node();
        let request = f.request(&package, joiner);
        f.store
            .set_write_failure(Some(StorageError::Unavailable("restarting".into())));
        assert!(f.authority.enroll(&request, NOW + 1).await.is_err());
        f.store.set_write_failure(None);
        let serial = {
            let consumed = f.authority.consume.lock().await;
            hex::encode(&consumed[&package.enrollment_id].issued.serial)
        };
        let recorded = CertificateRecord {
            serial,
            node_id: joiner,
            generation: 1,
            not_before: TimestampMs(NOW),
            not_after: TimestampMs(NOW + DEFAULT_CERT_VALIDITY_MS),
            issued_by: f.authority.id(),
        };
        let used = MeshWrite::InsertEnrollmentUse(EnrollmentUse {
            enrollment_id: package.enrollment_id,
            node_id: node(),
            used_at: TimestampMs(NOW + 1),
            used_by: node(),
        });
        f.store
            .apply_mesh(&[MeshWrite::InsertCertificate(recorded), used])
            .await
            .unwrap();
        assert!(refused(f.authority.enroll(&request, NOW + 2).await));
    }

    #[tokio::test]
    async fn a_lost_answer_is_given_again_only_here_and_only_while_current() {
        // Another authority over the same registry (or this one, restarted) has nothing to give.
        let f = fixture();
        let request = f.request(&f.package("node-b", None).await, node());
        f.enroll_losing_the_answer(&request, false, NOW + 1).await;
        let restarted = Authority::new(
            CertificateAuthority::load(&f.authority.ca_pem(), &f.authority.ca.key_pem()).unwrap(),
            f.cluster,
            f.authority.id(),
            f.store.clone(),
            AuthoritySettings::default(),
        );
        assert!(refused(restarted.enroll(&request, NOW + 2).await));

        // A node that holds a newer certificate got its answer after all: never the old one.
        let f = fixture();
        let joiner = node();
        let request = f.request(&f.package("node-b", None).await, joiner);
        f.enroll_losing_the_answer(&request, false, NOW + 1).await;
        let renewal = RenewRequest {
            protocol: PROTOCOL_VERSION,
            public_key: request.public_key.clone(),
            endpoints: request.endpoints.clone(),
        };
        f.authority.renew(joiner, &renewal, NOW + 2).await.unwrap();
        assert!(refused(f.authority.enroll(&request, NOW + 3).await));

        // Nor when another certificate of the same generation shows up (another authority
        // issued one at the same time): which one is the node's newest is unclear.
        let f = fixture();
        let joiner = node();
        let request = f.request(&f.package("node-b", None).await, joiner);
        f.enroll_losing_the_answer(&request, false, NOW + 1).await;
        let twin = CertificateRecord {
            serial: "4b22".into(),
            node_id: joiner,
            generation: 1,
            not_before: TimestampMs(NOW),
            not_after: TimestampMs(NOW + DEFAULT_CERT_VALIDITY_MS),
            issued_by: node(),
        };
        f.store
            .apply_mesh(&[MeshWrite::InsertCertificate(twin)])
            .await
            .unwrap();
        assert!(refused(f.authority.enroll(&request, NOW + 2).await));
    }

    #[tokio::test]
    async fn token_is_single_use_and_expires() {
        let f = fixture();
        let package = f.package("node-b", None).await;
        let request = f.request(&package, node());
        f.authority.enroll(&request, NOW + 1).await.unwrap();
        // The same package again, for any node, is refused with the same answer as a forgery.
        let again = f.request(&package, node());
        assert!(matches!(
            f.authority.enroll(&again, NOW + 2).await,
            Err(AuthorityError::EnrollmentInvalid)
        ));
        let mut forged = f.request(&f.package("node-c", None).await, node());
        forged.token = new_token(forged.enrollment_id);
        assert!(matches!(
            f.authority.enroll(&forged, NOW + 3).await,
            Err(AuthorityError::EnrollmentInvalid)
        ));
        // An expired package is refused.
        let late = f.package("node-d", None).await;
        assert!(matches!(
            f.authority
                .enroll(&f.request(&late, node()), NOW + 3_600_000)
                .await,
            Err(AuthorityError::EnrollmentInvalid)
        ));
    }

    #[tokio::test]
    async fn an_enrollment_written_elsewhere_is_waited_for_until_it_replicates() {
        let f = fixture_with(AuthoritySettings {
            enrollment_wait_ms: 3_000,
            ..AuthoritySettings::default()
        });
        // The package is created on another node; its row reaches this authority later.
        let elsewhere = Arc::new(MemoryStore::new());
        let package = create_enrollment(
            &*elsewhere,
            f.cluster,
            &f.authority.ca_pem(),
            vec!["10.0.0.1:8791".into()],
            "node-b",
            MemberRole::Full,
            None,
            3_600_000,
            f.authority.id(),
            NOW,
        )
        .await
        .unwrap();
        let replicate = {
            let (from, to) = (elsewhere.clone(), f.store.clone());
            let id = package.enrollment_id;
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(400)).await;
                let record = from.mesh_enrollment(id).await.unwrap().unwrap().unwrap();
                to.apply_mesh(&[MeshWrite::InsertEnrollment(record)])
                    .await
                    .unwrap();
            })
        };
        let joiner = node();
        let response = f
            .authority
            .enroll(&f.request(&package, joiner), NOW + 1)
            .await;
        assert!(response.is_ok(), "{response:?}");
        replicate.await.unwrap();

        // One that never arrives is refused, after the wait, with the usual answer.
        let f = fixture_with(AuthoritySettings {
            enrollment_wait_ms: 300,
            ..AuthoritySettings::default()
        });
        let never = create_enrollment(
            &*Arc::new(MemoryStore::new()),
            f.cluster,
            &f.authority.ca_pem(),
            vec!["10.0.0.1:8791".into()],
            "node-c",
            MemberRole::Full,
            None,
            3_600_000,
            f.authority.id(),
            NOW,
        )
        .await
        .unwrap();
        let started = std::time::Instant::now();
        assert!(matches!(
            f.authority
                .enroll(&f.request(&never, node()), NOW + 1)
                .await,
            Err(AuthorityError::EnrollmentInvalid)
        ));
        assert!(started.elapsed() >= std::time::Duration::from_millis(300));
    }

    #[tokio::test]
    async fn enrollment_writes_member_certificate_and_consumption_together() {
        let f = fixture();
        let package = f.package("node-b", None).await;
        let joiner = node();
        let response = f
            .authority
            .enroll(&f.request(&package, joiner), NOW + 1)
            .await
            .unwrap();
        assert_eq!(response.node_id, joiner);
        assert_eq!(response.cluster_id, f.cluster);
        assert_eq!(response.issued.credential_generation, 1);
        let members: Vec<MemberRecord> = f
            .store
            .mesh_members()
            .await
            .unwrap()
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].name, "node-b");
        assert_eq!(members[0].enrolled_by, f.authority.id());
        let certs = f.store.mesh_certificates(joiner).await.unwrap();
        assert_eq!(certs.len(), 1);
        let use_row = f
            .store
            .mesh_enrollment_use(package.enrollment_id)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(use_row.node_id, joiner);
        // The certificate names the joiner and the cluster, for its advertised addresses.
        let der = rustls::pki_types::CertificateDer::from_pem_slice(
            response.issued.certificate_pem.as_bytes(),
        )
        .unwrap();
        let info = inspect(&der).unwrap();
        assert_eq!(
            identity_uri::parse(&info.uris),
            Some((joiner.as_uuid(), f.cluster))
        );
        assert_eq!(
            info.ip_addresses,
            vec!["10.0.0.2".parse::<IpAddr>().unwrap()]
        );
        assert_eq!(hex::encode(&info.serial), certs[0].clone().unwrap().serial);
    }

    use rustls::pki_types::pem::PemObject as _;

    #[tokio::test]
    async fn reenrollment_keeps_the_node_id_and_increments_the_generation() {
        let f = fixture();
        let joiner = node();
        f.authority
            .enroll(&f.request(&f.package("node-b", None).await, joiner), NOW)
            .await
            .unwrap();
        // A plain package cannot re-enroll an existing member…
        assert!(matches!(
            f.authority
                .enroll(&f.request(&f.package("node-b", None).await, joiner), NOW)
                .await,
            Err(AuthorityError::AlreadyEnrolled(_))
        ));
        // …a package bound to that node can, and only for that node.
        let bound = f.package("node-b", Some(joiner)).await;
        assert!(matches!(
            f.authority.enroll(&f.request(&bound, node()), NOW).await,
            Err(AuthorityError::EnrollmentInvalid)
        ));
        let bound = f.package("node-b", Some(joiner)).await;
        let response = f
            .authority
            .enroll(&f.request(&bound, joiner), NOW)
            .await
            .unwrap();
        assert_eq!(response.issued.credential_generation, 2);
        assert_eq!(f.store.mesh_members().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn revoked_nodes_cannot_enroll_or_renew() {
        let f = fixture();
        let joiner = node();
        f.authority
            .enroll(&f.request(&f.package("node-b", None).await, joiner), NOW)
            .await
            .unwrap();
        assert!(
            revoke(&*f.store, joiner, f.authority.id(), "lost laptop", NOW)
                .await
                .unwrap()
        );
        let renew = RenewRequest {
            protocol: PROTOCOL_VERSION,
            public_key: public_key(),
            endpoints: endpoints("10.0.0.2"),
        };
        assert!(matches!(
            f.authority.renew(joiner, &renew, NOW).await,
            Err(AuthorityError::Revoked(_))
        ));
        let bound = f.package("node-b", Some(joiner)).await;
        assert!(matches!(
            f.authority.enroll(&f.request(&bound, joiner), NOW).await,
            Err(AuthorityError::Revoked(_))
        ));
        // Strangers cannot renew either.
        assert!(matches!(
            f.authority.renew(node(), &renew, NOW).await,
            Err(AuthorityError::NotMember(_))
        ));
    }

    #[tokio::test]
    async fn renewals_are_rate_limited_per_member() {
        let f = fixture();
        let joiner = node();
        f.authority
            .enroll(&f.request(&f.package("node-b", None).await, joiner), NOW)
            .await
            .unwrap();
        let request = RenewRequest {
            protocol: PROTOCOL_VERSION,
            public_key: public_key(),
            endpoints: endpoints("10.0.0.2"),
        };
        // One renewal right after enrolling is fine (an address may have changed)…
        f.authority.renew(joiner, &request, NOW + 1).await.unwrap();
        // …but not a stream of them: each one adds to every future revocation list.
        assert!(matches!(
            f.authority.renew(joiner, &request, NOW + 2).await,
            Err(AuthorityError::TooSoon)
        ));
        let interval = renewal_interval_ms(DEFAULT_CERT_VALIDITY_MS);
        assert_eq!(interval, 3_600_000);
        f.authority
            .renew(joiner, &request, NOW + 1 + interval)
            .await
            .unwrap();
        assert_eq!(renewal_interval_ms(600_000), 30_000);
    }

    #[tokio::test]
    async fn nodes_that_enrolled_members_or_issued_lists_have_acted_as_authorities() {
        let f = fixture();
        let joiner = node();
        f.authority
            .enroll(&f.request(&f.package("node-b", None).await, joiner), NOW)
            .await
            .unwrap();
        assert!(
            has_acted_as_authority(&*f.store, f.authority.id())
                .await
                .unwrap()
        );
        assert!(!has_acted_as_authority(&*f.store, joiner).await.unwrap());
        // A list's author counts too, even if it enrolled no one.
        let other = node();
        let list = CrlRecord {
            authority_id: other,
            number: 1,
            crl_pem: f
                .authority
                .ca
                .crl(1, &[], validity_at(NOW, CRL_VALIDITY_MS))
                .unwrap(),
            revoked_count: 0,
            issued_at: TimestampMs(NOW),
        };
        f.store
            .apply_mesh(&[MeshWrite::PutCrl(list)])
            .await
            .unwrap();
        assert!(has_acted_as_authority(&*f.store, other).await.unwrap());
    }

    #[tokio::test]
    async fn renewal_names_only_the_caller_for_its_new_addresses() {
        let f = fixture();
        let joiner = node();
        f.authority
            .enroll(&f.request(&f.package("node-b", None).await, joiner), NOW)
            .await
            .unwrap();
        let renewed = f
            .authority
            .renew(
                joiner,
                &RenewRequest {
                    protocol: PROTOCOL_VERSION,
                    public_key: public_key(),
                    endpoints: endpoints("10.0.0.9"),
                },
                NOW + 10,
            )
            .await
            .unwrap();
        let der = rustls::pki_types::CertificateDer::from_pem_slice(
            renewed.issued.certificate_pem.as_bytes(),
        )
        .unwrap();
        let info = inspect(&der).unwrap();
        assert_eq!(
            identity_uri::parse(&info.uris),
            Some((joiner.as_uuid(), f.cluster))
        );
        assert_eq!(
            info.ip_addresses,
            vec!["10.0.0.9".parse::<IpAddr>().unwrap()]
        );
        assert_eq!(renewed.issued.credential_generation, 2);
    }

    #[tokio::test]
    async fn crl_covers_every_serial_of_revoked_members_and_increments() {
        let f = fixture();
        // An empty list first, so revocation checking can be on from the start.
        let first = f.authority.refresh_crl(NOW).await.unwrap().unwrap();
        assert_eq!(first.number, 1);
        assert!(crl_serials(&first.crl_pem).is_empty());
        assert_eq!(f.authority.refresh_crl(NOW + 1).await.unwrap(), None);

        let joiner = node();
        f.authority
            .enroll(&f.request(&f.package("node-b", None).await, joiner), NOW)
            .await
            .unwrap();
        f.authority
            .renew(
                joiner,
                &RenewRequest {
                    protocol: PROTOCOL_VERSION,
                    public_key: public_key(),
                    endpoints: endpoints("10.0.0.2"),
                },
                NOW,
            )
            .await
            .unwrap();
        revoke(&*f.store, joiner, f.authority.id(), "", NOW)
            .await
            .unwrap();
        let second = f.authority.refresh_crl(NOW + 2).await.unwrap().unwrap();
        assert_eq!(second.number, 2);
        let serials: BTreeSet<String> = f
            .store
            .mesh_certificates(joiner)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.unwrap().serial)
            .collect();
        assert_eq!(serials.len(), 2);
        assert_eq!(crl_serials(&second.crl_pem), serials);
        assert_eq!(f.authority.refresh_crl(NOW + 3).await.unwrap(), None);
        // Close to expiry, the list is re-issued even with nothing new.
        let late = NOW + CRL_VALIDITY_MS - CRL_REFRESH_BEFORE_MS + 1;
        assert_eq!(
            f.authority
                .refresh_crl(late)
                .await
                .unwrap()
                .map(|c| c.number),
            Some(3)
        );
    }

    #[tokio::test]
    async fn crl_numbers_come_only_from_signed_lists() {
        let f = fixture();
        let first = f.authority.refresh_crl(NOW).await.unwrap().unwrap();
        assert_eq!(first.number, 1);
        // A member forges a row claiming a huge number around a genuine (older) list.
        let forged = CrlRecord {
            authority_id: node(),
            number: u64::MAX / 2,
            crl_pem: first.crl_pem.clone(),
            revoked_count: 0,
            issued_at: TimestampMs(NOW),
        };
        f.store
            .apply_mesh(&[MeshWrite::PutCrl(forged)])
            .await
            .unwrap();
        // And a row whose list does not verify at all.
        let garbage = CrlRecord {
            authority_id: node(),
            number: u64::MAX / 2,
            crl_pem: "-----BEGIN X509 CRL-----\nAAAA\n-----END X509 CRL-----\n".into(),
            revoked_count: 0,
            issued_at: TimestampMs(NOW),
        };
        f.store
            .apply_mesh(&[MeshWrite::PutCrl(garbage)])
            .await
            .unwrap();
        let joiner = node();
        f.authority
            .enroll(&f.request(&f.package("node-b", None).await, joiner), NOW)
            .await
            .unwrap();
        revoke(&*f.store, joiner, f.authority.id(), "", NOW)
            .await
            .unwrap();
        let next = f.authority.refresh_crl(NOW + 1).await.unwrap().unwrap();
        assert_eq!(next.number, 2, "the forged number was trusted");
        // Joiners get the newest verified list, never the forged label.
        let package = f.package("node-c", None).await;
        let response = f
            .authority
            .enroll(&f.request(&package, node()), NOW + 2)
            .await
            .unwrap();
        assert_eq!(response.issued.crl_number, Some(2));
    }

    #[tokio::test]
    async fn a_new_list_keeps_what_the_newest_list_revoked_and_drops_long_expired_certificates() {
        let f = fixture();
        // Another authority's newest list revoked a serial this registry has not seen yet.
        let unknown = vec![0x4a, 0x11];
        let theirs = CrlRecord {
            authority_id: node(),
            number: 5,
            crl_pem: f
                .authority
                .ca
                .crl(
                    5,
                    std::slice::from_ref(&unknown),
                    validity_at(NOW, CRL_VALIDITY_MS),
                )
                .unwrap(),
            revoked_count: 1,
            issued_at: TimestampMs(NOW),
        };
        f.store
            .apply_mesh(&[MeshWrite::PutCrl(theirs)])
            .await
            .unwrap();
        // A revoked member with one current and one long-expired certificate.
        let joiner = node();
        f.authority
            .enroll(&f.request(&f.package("node-b", None).await, joiner), NOW)
            .await
            .unwrap();
        let old = CertificateRecord {
            serial: "4b22".into(),
            node_id: joiner,
            generation: 0,
            not_before: TimestampMs(NOW - 90 * 24 * 3600 * 1000),
            not_after: TimestampMs(NOW - 60 * 24 * 3600 * 1000),
            issued_by: f.authority.id(),
        };
        f.store
            .apply_mesh(&[MeshWrite::InsertCertificate(old)])
            .await
            .unwrap();
        revoke(&*f.store, joiner, f.authority.id(), "", NOW)
            .await
            .unwrap();
        let issued = f.authority.refresh_crl(NOW + 1).await.unwrap().unwrap();
        assert_eq!(issued.number, 6);
        let serials = crl_serials(&issued.crl_pem);
        assert!(
            serials.contains("4a11"),
            "lost a revocation the newest list had"
        );
        assert!(
            !serials.contains("4b22"),
            "kept a certificate expired for two months"
        );
        let current: Vec<String> = f
            .store
            .mesh_certificates(joiner)
            .await
            .unwrap()
            .into_iter()
            .map(|c| c.unwrap().serial)
            .filter(|s| s != "4b22")
            .collect();
        assert!(current.iter().all(|s| serials.contains(s)));
    }

    #[tokio::test]
    async fn bootstrap_hints_are_authorized_full_members_with_gossip_endpoints() {
        let f = fixture();
        let (b, c, w) = (node(), node(), node());
        for (n, name, role) in [
            (b, "b", MemberRole::Full),
            (c, "c", MemberRole::Full),
            (w, "w", MemberRole::Worker),
        ] {
            let mut package = f.package(name, None).await;
            package.role = role;
            f.store
                .apply_mesh(&[MeshWrite::InsertMember(MemberRecord {
                    node_id: n,
                    cluster_id: f.cluster,
                    name: name.into(),
                    role,
                    enrollment_id: package.enrollment_id,
                    enrolled_at: TimestampMs(NOW),
                    enrolled_by: f.authority.id(),
                })])
                .await
                .unwrap();
            f.store
                .apply_mesh(&[MeshWrite::PutEndpoints(
                    meshuptime_domain::membership::EndpointRecord {
                        node_id: n,
                        endpoints_json: serde_json::to_string(&endpoints("10.0.0.5")).unwrap(),
                        region: "eu".into(),
                        zone: String::new(),
                        updated_at: TimestampMs(NOW),
                    },
                )])
                .await
                .unwrap();
        }
        revoke(&*f.store, c, f.authority.id(), "", NOW)
            .await
            .unwrap();
        let hints = bootstrap_hints(&*f.store, node()).await.unwrap();
        assert_eq!(hints.iter().map(|h| h.node_id).collect::<Vec<_>>(), vec![b]);
        assert!(bootstrap_hints(&*f.store, b).await.unwrap().is_empty());
    }

    #[test]
    fn sans_come_from_advertised_endpoints_and_refuse_wildcards() {
        let (ips, names) = sans_for(&Endpoints {
            peer: Some("node-b.mesh.example:8790".into()),
            enroll: Some("10.0.0.2:8791".into()),
            gossip: Some("10.0.0.2:8787".parse().unwrap()),
            api: None,
        })
        .unwrap();
        assert_eq!(ips, vec!["10.0.0.2".parse::<IpAddr>().unwrap()]);
        assert_eq!(names, vec!["node-b.mesh.example".to_string()]);
        for bad in ["0.0.0.0:1", "bad_host:1", "nohost"] {
            let result = sans_for(&Endpoints {
                peer: Some(bad.into()),
                ..Endpoints::default()
            });
            assert!(result.is_err(), "{bad}");
        }
        assert!(sans_for(&Endpoints::default()).is_err());
    }

    #[test]
    fn authority_bundles_round_trip_privately() {
        let f = fixture();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("authority.json");
        f.authority.bundle().write(&path).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let read = AuthorityBundle::read(&path).unwrap();
        assert_eq!(read, f.authority.bundle());
        assert!(!format!("{read:?}").contains("PRIVATE"));
        let ca = CertificateAuthority::load(&read.ca_cert_pem, &read.ca_key_pem).unwrap();
        assert_eq!(ca.certificate_pem(), f.authority.ca_pem());
    }
}
