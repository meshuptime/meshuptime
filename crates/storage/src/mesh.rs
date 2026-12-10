//! The replicated mesh registry (ADR-0017): members, issued certificates, revocations,
//! revocation lists, enrollment secrets and advertised endpoints.
//!
//! Writes go through one atomic batch, [`MeshRegistry::apply_mesh`]. Inserts are idempotent
//! (`ON CONFLICT DO NOTHING`). Endpoints only move forward (a newer document); a CRL row is
//! its authority's latest write, and readers trust only the number signed inside the list.

use crate::{Loaded, StorageError, WriteReceipt};
use async_trait::async_trait;
use meshuptime_domain::ids::NodeId;
use meshuptime_domain::membership::{
    CertificateRecord, CrlRecord, EndpointRecord, EnrollmentRecord, EnrollmentUse, MemberRecord,
    RevocationRecord, validate_certificate, validate_crl, validate_endpoints, validate_enrollment,
    validate_enrollment_use, validate_member, validate_revocation,
};
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MeshWrite {
    InsertMember(MemberRecord),
    InsertCertificate(CertificateRecord),
    InsertRevocation(RevocationRecord),
    /// The authority's own row, replaced by its every write (lists are ordered by the number
    /// signed inside them, never by the stored one).
    PutCrl(CrlRecord),
    InsertEnrollment(EnrollmentRecord),
    InsertEnrollmentUse(EnrollmentUse),
    /// The node's own row; replaced only by a newer document.
    PutEndpoints(EndpointRecord),
}

/// The largest mesh batch a store accepts.
pub const MAX_MESH_BATCH: usize = 16;
/// Rows a registry read returns at most; meshes are far smaller.
pub const MAX_MESH_ROWS: u32 = 10_000;

/// Validates every row of a batch before anything is written.
pub fn validate_mesh_batch(writes: &[MeshWrite]) -> Result<(), StorageError> {
    if writes.len() > MAX_MESH_BATCH {
        return Err(StorageError::Rejected(format!(
            "mesh batch of {} writes exceeds {MAX_MESH_BATCH}",
            writes.len()
        )));
    }
    for w in writes {
        match w {
            MeshWrite::InsertMember(r) => validate_member(r),
            MeshWrite::InsertCertificate(r) => validate_certificate(r),
            MeshWrite::InsertRevocation(r) => validate_revocation(r),
            MeshWrite::PutCrl(r) => validate_crl(r),
            MeshWrite::InsertEnrollment(r) => validate_enrollment(r),
            MeshWrite::InsertEnrollmentUse(r) => validate_enrollment_use(r),
            MeshWrite::PutEndpoints(r) => validate_endpoints(r),
        }
        .map_err(|e| StorageError::Rejected(e.to_string()))?;
    }
    Ok(())
}

#[async_trait]
pub trait MeshRegistry: Send + Sync + 'static {
    /// Commits every write atomically; `Rejected` (nothing written) when a row is invalid.
    async fn apply_mesh(&self, writes: &[MeshWrite]) -> Result<WriteReceipt, StorageError>;
    /// Every enrolled member, by node id.
    async fn mesh_members(&self) -> Result<Vec<Loaded<MemberRecord>>, StorageError>;
    /// The certificates issued to one node, by generation.
    async fn mesh_certificates(
        &self,
        node: NodeId,
    ) -> Result<Vec<Loaded<CertificateRecord>>, StorageError>;
    /// Every certificate issued to a revoked node, by serial: what a revocation list covers.
    async fn mesh_revoked_certificates(
        &self,
    ) -> Result<Vec<Loaded<CertificateRecord>>, StorageError>;
    /// Every revocation, by node id.
    async fn mesh_revocations(&self) -> Result<Vec<Loaded<RevocationRecord>>, StorageError>;
    /// Each authority's newest revocation list, by authority id.
    async fn mesh_crls(&self) -> Result<Vec<Loaded<CrlRecord>>, StorageError>;
    async fn mesh_enrollment(
        &self,
        id: Uuid,
    ) -> Result<Option<Loaded<EnrollmentRecord>>, StorageError>;
    async fn mesh_enrollment_use(
        &self,
        id: Uuid,
    ) -> Result<Option<Loaded<EnrollmentUse>>, StorageError>;
    /// Every member's advertised endpoints, by node id.
    async fn mesh_endpoints(&self) -> Result<Vec<Loaded<EndpointRecord>>, StorageError>;
}
