//! In-memory store for unit tests (feature `memory`). It follows the same contract as the
//! Corrosion store (see `contract`), including idempotent inserts and the heartbeat guard.
//!
//! Every call yields to the scheduler once before touching state, as a real network store
//! would, so tests that `join!` concurrent operations really interleave them.

use crate::{
    AlertingState, AlertingWrite, DocCounts, DocHead, MAX_ALERTING_ROWS, validate_alerting_batch,
};
use crate::{
    AuditKey, AuditRepository, AuthWrite, HistoryKey, InsertOutcome, InvalidRow, KeysetPage,
    Loaded, MeshRegistry, MeshWrite, MonitorIdentity, MonitorRepository, MonitorRevisionRepository,
    MonitoringState, MonitoringWrite, NodeRepository, ReplicationSignals, SchemaStatus,
    StorageError, StorageHealth, UserRepository, WriteReceipt, check_credential_kinds,
    validate_batch, validate_mesh_batch, validate_monitoring_batch,
};
use async_trait::async_trait;
use meshuptime_domain::auth::{
    AuditEvent, CredentialKind, CredentialRecord, PasskeyRecord, UserEvent, UserIdentity, Username,
};
use meshuptime_domain::config_doc::{ConfigDocEvent, ConfigDocIdentity, DocChange, DocType};
use meshuptime_domain::ids::{ActorId, MonitorId, NodeId, OperationId, RevisionId};
use meshuptime_domain::ids::{
    AttemptId, ConfigDocEventId, ConfigDocId, IncidentEventId, IncidentId, NotificationId,
};
use meshuptime_domain::ids::{AuditEventId, CredentialId, PasskeyId, UserEventId, UserId};
use meshuptime_domain::incident::{IncidentEvent, IncidentIdentity};
use meshuptime_domain::membership::{
    CertificateRecord, CrlRecord, EndpointRecord, EnrollmentRecord, EnrollmentUse, MemberRecord,
    RevocationRecord,
};
use meshuptime_domain::monitor::{HeartbeatPing, HeartbeatToken, MonitorRevision, ProbeState};
use meshuptime_domain::node::{NodeHeartbeat, NodeRegistration, validate_registration};
use meshuptime_domain::notify::{Attempt, NodeNotifiers, Notification};
use meshuptime_domain::time::TimestampMs;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

/// A `credential_marks` row: a bootstrap credential's revocation, or the credential a setup
/// enrollment retires. It may exist before its credential does.
#[derive(Clone, Copy, Default)]
struct CredentialMark {
    revoked_at: Option<TimestampMs>,
    retires: Option<CredentialId>,
}

/// A stored credential as read: the row joined with its mark.
fn marked(
    marks: &BTreeMap<CredentialId, CredentialMark>,
    c: &CredentialRecord,
) -> CredentialRecord {
    let mark = marks.get(&c.credential_id).copied().unwrap_or_default();
    CredentialRecord {
        revoked_at: mark.revoked_at,
        retires: mark.retires,
        ..c.clone()
    }
}

#[derive(Default)]
struct State {
    monitors: BTreeMap<MonitorId, MonitorIdentity>,
    revisions: BTreeMap<RevisionId, MonitorRevision>,
    nodes: BTreeMap<NodeId, NodeRegistration>,
    heartbeats: BTreeMap<NodeId, NodeHeartbeat>,
    failure: Option<StorageError>,
    write_failure: Option<StorageError>,
    version: u64,
    /// Test support: identity rows that fail validation, by raw key.
    invalid_identities: BTreeMap<String, ()>,
    /// Test support: revision rows that fail validation, by monitor and raw history key.
    invalid_revisions: BTreeMap<(MonitorId, HistoryKey), ()>,
    users: BTreeMap<UserId, UserIdentity>,
    user_events: BTreeMap<UserEventId, UserEvent>,
    /// Stored without their marks, which live apart as in Corrosion (`credential_marks`).
    credentials: BTreeMap<CredentialId, CredentialRecord>,
    credential_marks: BTreeMap<CredentialId, CredentialMark>,
    passkeys: BTreeMap<PasskeyId, PasskeyRecord>,
    audit: BTreeMap<AuditEventId, AuditEvent>,
    /// Test support: credential rows that fail validation, by raw key.
    invalid_credentials: BTreeMap<String, ()>,
    mesh_members: BTreeMap<NodeId, MemberRecord>,
    mesh_certificates: BTreeMap<String, CertificateRecord>,
    mesh_revocations: BTreeMap<NodeId, RevocationRecord>,
    mesh_crls: BTreeMap<NodeId, CrlRecord>,
    mesh_enrollments: BTreeMap<uuid::Uuid, EnrollmentRecord>,
    mesh_enrollment_uses: BTreeMap<uuid::Uuid, EnrollmentUse>,
    mesh_endpoints: BTreeMap<NodeId, EndpointRecord>,
    probe_states: BTreeMap<(MonitorId, NodeId), ProbeState>,
    /// Rows withdrawn rather than removed (the real store keeps the row, verdict `withdrawn`).
    withdrawn_probes: std::collections::BTreeSet<(MonitorId, NodeId)>,
    heartbeat_tokens: BTreeMap<String, HeartbeatToken>,
    heartbeat_pings: BTreeMap<(MonitorId, NodeId), HeartbeatPing>,
    incidents: BTreeMap<IncidentId, IncidentIdentity>,
    incident_events: BTreeMap<IncidentEventId, IncidentEvent>,
    config_docs: BTreeMap<ConfigDocId, ConfigDocIdentity>,
    config_doc_events: BTreeMap<ConfigDocEventId, ConfigDocEvent>,
    notifications: BTreeMap<NotificationId, Notification>,
    attempts: BTreeMap<AttemptId, Attempt>,
    node_notifiers: BTreeMap<NodeId, NodeNotifiers>,
    /// Test support: incident rows that fail validation, by raw key.
    invalid_incidents: BTreeMap<String, ()>,
    /// Test support: see [`MemoryStore::fail_after_next_mesh_write`].
    fail_after_mesh_write: Option<(StorageError, bool)>,
}

pub struct MemoryStore {
    state: Mutex<State>,
    actor: Option<ActorId>,
}

impl Default for MemoryStore {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    Write,
}

impl MemoryStore {
    pub fn new() -> Self {
        MemoryStore {
            state: Mutex::new(State::default()),
            actor: ActorId::parse("00000000000000000000000000000001").ok(),
        }
    }

    /// Make every subsequent call fail with `failure` (or succeed again with `None`).
    pub fn set_failure(&self, failure: Option<StorageError>) {
        self.lock_unchecked().failure = failure;
    }

    /// Test support: listings return an identity row at `raw_key` that fails validation.
    pub fn inject_invalid_identity(&self, raw_key: &str) {
        self.lock_unchecked()
            .invalid_identities
            .insert(raw_key.to_string(), ());
    }

    /// Test support: `history` of `monitor` returns a revision row that fails validation.
    pub fn inject_invalid_revision(&self, monitor: MonitorId, clock_ms: i64, raw_id: &str) {
        let key = HistoryKey {
            clock_ms,
            revision_id: raw_id.to_string(),
        };
        self.lock_unchecked()
            .invalid_revisions
            .insert((monitor, key), ());
    }

    /// Test support: `get_credential` returns a row at `raw_key` that fails validation.
    pub fn inject_invalid_credential(&self, raw_key: &str) {
        self.lock_unchecked()
            .invalid_credentials
            .insert(raw_key.to_string(), ());
    }

    /// Test support: `incident` returns a row at `raw_key` that fails validation.
    pub fn inject_invalid_incident(&self, raw_key: &str) {
        self.lock_unchecked()
            .invalid_incidents
            .insert(raw_key.to_string(), ());
    }

    /// Make every subsequent write fail with `failure` without applying it; reads still work.
    pub fn set_write_failure(&self, failure: Option<StorageError>) {
        self.lock_unchecked().write_failure = failure;
    }

    /// Test support: the next mesh write is applied, then every call after it fails with
    /// `failure` until `set_failure(None)`: a store that went away right after a commit. With
    /// `lose_the_answer`, that write reports `failure` too, as a write whose answer was lost.
    pub fn fail_after_next_mesh_write(&self, failure: StorageError, lose_the_answer: bool) {
        self.lock_unchecked().fail_after_mesh_write = Some((failure, lose_the_answer));
    }

    fn lock_unchecked(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Yield once, then lock the state unless a failure is injected for this kind of call.
    /// The guard is never held across an await.
    async fn enter(&self, access: Access) -> Result<MutexGuard<'_, State>, StorageError> {
        tokio::task::yield_now().await;
        let guard = self.lock_unchecked();
        if let Some(e) = &guard.failure {
            return Err(e.clone());
        }
        if access == Access::Write
            && let Some(e) = &guard.write_failure
        {
            return Err(e.clone());
        }
        Ok(guard)
    }

    fn receipt(&self, state: &mut State, changed: bool, applied: bool) -> WriteReceipt {
        let version = changed.then(|| {
            state.version += 1;
            state.version
        });
        WriteReceipt {
            actor_id: self.actor.clone(),
            version,
            applied,
        }
    }
}

#[async_trait]
impl MonitorRepository for MemoryStore {
    async fn create(
        &self,
        identity: &MonitorIdentity,
        first: &MonitorRevision,
    ) -> Result<InsertOutcome, StorageError> {
        let mut s = self.enter(Access::Write).await?;
        s.monitors
            .entry(identity.monitor_id)
            .or_insert_with(|| identity.clone());
        if s.revisions.contains_key(&first.revision_id) {
            return Ok(InsertOutcome::AlreadyExisted);
        }
        s.revisions.insert(first.revision_id, first.clone());
        Ok(InsertOutcome::Inserted)
    }

    async fn get_identity(
        &self,
        id: MonitorId,
    ) -> Result<Option<Loaded<MonitorIdentity>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .monitors
            .get(&id)
            .cloned()
            .map(Ok))
    }

    async fn list_identities(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<MonitorIdentity, String>, StorageError> {
        let s = self.enter(Access::Read).await?;
        // Raw-text order over valid and injected invalid rows, as SQL would page them.
        let mut rows: BTreeMap<String, Loaded<MonitorIdentity>> = s
            .monitors
            .values()
            .map(|i| (i.monitor_id.to_string(), Ok(i.clone())))
            .collect();
        for raw in s.invalid_identities.keys() {
            let bad = InvalidRow {
                table: "monitors",
                key: raw.clone(),
                reason: "injected".into(),
            };
            rows.insert(raw.clone(), Err(bad));
        }
        let page: Vec<(String, Loaded<MonitorIdentity>)> = rows
            .into_iter()
            .filter(|(k, _)| after.as_ref().is_none_or(|a| k > a))
            .take(limit as usize)
            .collect();
        let last_key = page.last().map(|(k, _)| k.clone());
        Ok(KeysetPage {
            rows: page.into_iter().map(|(_, r)| r).collect(),
            last_key,
        })
    }

    async fn identities_for(
        &self,
        ids: &[MonitorId],
    ) -> Result<Vec<Loaded<MonitorIdentity>>, StorageError> {
        let state = self.enter(Access::Read).await?;
        Ok(ids
            .iter()
            .filter_map(|id| state.monitors.get(id).cloned().map(Ok))
            .collect())
    }

    async fn count_monitors(&self) -> Result<u64, StorageError> {
        Ok(self.enter(Access::Read).await?.monitors.len() as u64)
    }
}

#[async_trait]
impl MonitorRevisionRepository for MemoryStore {
    async fn append(&self, revision: &MonitorRevision) -> Result<InsertOutcome, StorageError> {
        let mut s = self.enter(Access::Write).await?;
        if s.revisions.contains_key(&revision.revision_id) {
            return Ok(InsertOutcome::AlreadyExisted);
        }
        s.revisions.insert(revision.revision_id, revision.clone());
        Ok(InsertOutcome::Inserted)
    }

    async fn get(&self, id: RevisionId) -> Result<Option<Loaded<MonitorRevision>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .revisions
            .get(&id)
            .cloned()
            .map(Ok))
    }

    async fn find_by_op(
        &self,
        op: &OperationId,
    ) -> Result<Vec<Loaded<MonitorRevision>>, StorageError> {
        let s = self.enter(Access::Read).await?;
        Ok(s.revisions
            .values()
            .filter(|r| r.op_id.as_ref() == Some(op))
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn revisions_for(
        &self,
        monitors: &[MonitorId],
    ) -> Result<Vec<Loaded<MonitorRevision>>, StorageError> {
        let s = self.enter(Access::Read).await?;
        Ok(s.revisions
            .values()
            .filter(|r| monitors.contains(&r.monitor_id))
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn history(
        &self,
        monitor: MonitorId,
        before: Option<HistoryKey>,
        limit: u32,
    ) -> Result<KeysetPage<MonitorRevision, HistoryKey>, StorageError> {
        let s = self.enter(Access::Read).await?;
        let mut rows: BTreeMap<HistoryKey, Loaded<MonitorRevision>> = s
            .revisions
            .values()
            .filter(|r| r.monitor_id == monitor)
            .map(|r| {
                let key = HistoryKey {
                    clock_ms: r.clock.0,
                    revision_id: r.revision_id.to_string(),
                };
                (key, Ok(r.clone()))
            })
            .collect();
        for (m, key) in s.invalid_revisions.keys() {
            if *m == monitor {
                let bad = InvalidRow {
                    table: "monitor_revisions",
                    key: key.revision_id.clone(),
                    reason: "injected".into(),
                };
                rows.insert(key.clone(), Err(bad));
            }
        }
        let page: Vec<(HistoryKey, Loaded<MonitorRevision>)> = rows
            .into_iter()
            .rev()
            .filter(|(k, _)| before.as_ref().is_none_or(|b| k < b))
            .take(limit as usize)
            .collect();
        let last_key = page.last().map(|(k, _)| k.clone());
        Ok(KeysetPage {
            rows: page.into_iter().map(|(_, r)| r).collect(),
            last_key,
        })
    }

    async fn delete(&self, ids: &[RevisionId]) -> Result<u64, StorageError> {
        let mut s = self.enter(Access::Write).await?;
        Ok(ids
            .iter()
            .filter(|id| s.revisions.remove(id).is_some())
            .count() as u64)
    }

    async fn count_revisions(&self) -> Result<u64, StorageError> {
        Ok(self.enter(Access::Read).await?.revisions.len() as u64)
    }
}

#[async_trait]
impl NodeRepository for MemoryStore {
    async fn upsert_registration(
        &self,
        registration: &NodeRegistration,
    ) -> Result<WriteReceipt, StorageError> {
        validate_registration(registration).map_err(StorageError::Rejected)?;
        let mut s = self.enter(Access::Write).await?;
        let changed = s.nodes.get(&registration.node_id) != Some(registration);
        s.nodes.insert(registration.node_id, registration.clone());
        Ok(self.receipt(&mut s, changed, true))
    }

    async fn write_heartbeat(
        &self,
        heartbeat: &NodeHeartbeat,
    ) -> Result<WriteReceipt, StorageError> {
        let mut s = self.enter(Access::Write).await?;
        // `seq` never moves backwards, whatever the boot (see UPSERT_HEARTBEAT).
        let apply = s
            .heartbeats
            .get(&heartbeat.node_id)
            .is_none_or(|current| heartbeat.seq > current.seq);
        if apply {
            s.heartbeats.insert(heartbeat.node_id, heartbeat.clone());
        }
        Ok(self.receipt(&mut s, apply, apply))
    }

    async fn registrations(&self) -> Result<Vec<Loaded<NodeRegistration>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .nodes
            .values()
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn registration(
        &self,
        id: NodeId,
    ) -> Result<Option<Loaded<NodeRegistration>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .nodes
            .get(&id)
            .cloned()
            .map(Ok))
    }

    async fn heartbeats(&self) -> Result<Vec<Loaded<NodeHeartbeat>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .heartbeats
            .values()
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn count_nodes(&self) -> Result<u64, StorageError> {
        Ok(self.enter(Access::Read).await?.nodes.len() as u64)
    }
}

#[async_trait]
impl StorageHealth for MemoryStore {
    async fn ping(&self) -> Result<Duration, StorageError> {
        self.enter(Access::Read).await.map(|_| Duration::ZERO)
    }

    async fn schema_status(&self) -> Result<SchemaStatus, StorageError> {
        self.enter(Access::Read).await.map(|_| SchemaStatus {
            compatible: true,
            missing: vec![],
        })
    }

    async fn replication(&self) -> Result<Option<ReplicationSignals>, StorageError> {
        self.enter(Access::Read).await.map(|_| None)
    }
}

#[async_trait]
impl MeshRegistry for MemoryStore {
    async fn apply_mesh(&self, writes: &[MeshWrite]) -> Result<WriteReceipt, StorageError> {
        validate_mesh_batch(writes)?;
        let mut guard = self.enter(Access::Write).await?;
        let s = &mut *guard;
        let mut changed = false;
        for w in writes {
            changed |= match w {
                MeshWrite::InsertMember(r) => {
                    insert_absent(&mut s.mesh_members, r.node_id, r.clone())
                }
                MeshWrite::InsertCertificate(r) => {
                    insert_absent(&mut s.mesh_certificates, r.serial.clone(), r.clone())
                }
                MeshWrite::InsertRevocation(r) => {
                    insert_absent(&mut s.mesh_revocations, r.node_id, r.clone())
                }
                MeshWrite::PutCrl(r) => {
                    s.mesh_crls.insert(r.authority_id, r.clone()).as_ref() != Some(r)
                }
                MeshWrite::InsertEnrollment(r) => {
                    insert_absent(&mut s.mesh_enrollments, r.enrollment_id, r.clone())
                }
                MeshWrite::InsertEnrollmentUse(r) => {
                    insert_absent(&mut s.mesh_enrollment_uses, r.enrollment_id, r.clone())
                }
                MeshWrite::PutEndpoints(r) => match s.mesh_endpoints.get(&r.node_id) {
                    Some(old) if old.updated_at >= r.updated_at => false,
                    _ => {
                        s.mesh_endpoints.insert(r.node_id, r.clone());
                        true
                    }
                },
            };
        }
        let receipt = self.receipt(s, changed, changed);
        if let Some((failure, lose_the_answer)) = s.fail_after_mesh_write.take() {
            s.failure = Some(failure.clone());
            if lose_the_answer {
                return Err(failure);
            }
        }
        Ok(receipt)
    }

    async fn mesh_members(&self) -> Result<Vec<Loaded<MemberRecord>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .mesh_members
            .values()
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn mesh_certificates(
        &self,
        node: NodeId,
    ) -> Result<Vec<Loaded<CertificateRecord>>, StorageError> {
        let mut rows: Vec<CertificateRecord> = self
            .enter(Access::Read)
            .await?
            .mesh_certificates
            .values()
            .filter(|c| c.node_id == node)
            .cloned()
            .collect();
        rows.sort_by(|a, b| (a.generation, &a.serial).cmp(&(b.generation, &b.serial)));
        Ok(rows.into_iter().map(Ok).collect())
    }

    async fn mesh_revoked_certificates(
        &self,
    ) -> Result<Vec<Loaded<CertificateRecord>>, StorageError> {
        let s = self.enter(Access::Read).await?;
        Ok(s.mesh_certificates
            .values()
            .filter(|c| s.mesh_revocations.contains_key(&c.node_id))
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn mesh_revocations(&self) -> Result<Vec<Loaded<RevocationRecord>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .mesh_revocations
            .values()
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn mesh_crls(&self) -> Result<Vec<Loaded<CrlRecord>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .mesh_crls
            .values()
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn mesh_enrollment(
        &self,
        id: uuid::Uuid,
    ) -> Result<Option<Loaded<EnrollmentRecord>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .mesh_enrollments
            .get(&id)
            .cloned()
            .map(Ok))
    }

    async fn mesh_enrollment_use(
        &self,
        id: uuid::Uuid,
    ) -> Result<Option<Loaded<EnrollmentUse>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .mesh_enrollment_uses
            .get(&id)
            .cloned()
            .map(Ok))
    }

    async fn mesh_endpoints(&self) -> Result<Vec<Loaded<EndpointRecord>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .mesh_endpoints
            .values()
            .cloned()
            .map(Ok)
            .collect())
    }
}

#[async_trait]
impl MonitoringState for MemoryStore {
    async fn apply_monitoring(
        &self,
        writes: &[MonitoringWrite],
    ) -> Result<WriteReceipt, StorageError> {
        validate_monitoring_batch(writes)?;
        let mut guard = self.enter(Access::Write).await?;
        let s = &mut *guard;
        let mut changed = false;
        for w in writes {
            changed |= match w {
                MonitoringWrite::PutProbeState(r) => {
                    let revived = s.withdrawn_probes.remove(&(r.monitor_id, r.node_id));
                    s.probe_states
                        .insert((r.monitor_id, r.node_id), r.clone())
                        .as_ref()
                        != Some(r)
                        || revived
                }
                MonitoringWrite::PutProbeVerdict(r) => {
                    let key = (r.monitor_id, r.node_id);
                    let revived = s.withdrawn_probes.remove(&key);
                    // The streak columns are not written: they keep what is stored (a
                    // withdrawn row included), or their defaults on a new row.
                    let row = match s.probe_states.get(&key) {
                        Some(old) => ProbeState {
                            window_start_ms: old.window_start_ms,
                            failures: old.failures,
                            successes: old.successes,
                            errors: old.errors,
                            target: old.target,
                            ..r.clone()
                        },
                        None => ProbeState {
                            window_start_ms: 0,
                            failures: 0,
                            successes: 0,
                            errors: 0,
                            target: None,
                            ..r.clone()
                        },
                    };
                    s.probe_states.insert(key, row.clone()).as_ref() != Some(&row) || revived
                }
                MonitoringWrite::WithdrawProbeState {
                    monitor_id,
                    node_id,
                    ..
                } => {
                    let key = (*monitor_id, *node_id);
                    s.probe_states.contains_key(&key) && s.withdrawn_probes.insert(key)
                }
                MonitoringWrite::InsertHeartbeatToken(t) => {
                    insert_absent(&mut s.heartbeat_tokens, t.token_hash.clone(), t.clone())
                }
                MonitoringWrite::PutHeartbeatPing(p) => {
                    match s.heartbeat_pings.get(&(p.monitor_id, p.node_id)) {
                        Some(old) if old.last_ping_at_ms >= p.last_ping_at_ms => false,
                        _ => {
                            s.heartbeat_pings
                                .insert((p.monitor_id, p.node_id), p.clone());
                            true
                        }
                    }
                }
            };
        }
        Ok(self.receipt(s, changed, changed))
    }

    async fn probe_states(
        &self,
        monitor: MonitorId,
    ) -> Result<Vec<Loaded<ProbeState>>, StorageError> {
        let guard = self.enter(Access::Read).await?;
        Ok(guard
            .probe_states
            .range((monitor, NodeId::from_uuid(uuid::Uuid::nil()))..)
            .take_while(|((m, _), _)| *m == monitor)
            .filter(|(k, _)| !guard.withdrawn_probes.contains(k))
            .map(|(_, r)| Ok(r.clone()))
            .collect())
    }

    async fn all_probe_states(&self) -> Result<Vec<Loaded<ProbeState>>, StorageError> {
        let guard = self.enter(Access::Read).await?;
        Ok(guard
            .probe_states
            .iter()
            .filter(|(k, _)| !guard.withdrawn_probes.contains(k))
            .map(|(_, r)| Ok(r.clone()))
            .collect())
    }

    async fn heartbeat_token(
        &self,
        token_hash: &str,
    ) -> Result<Option<Loaded<HeartbeatToken>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .heartbeat_tokens
            .get(token_hash)
            .cloned()
            .map(Ok))
    }

    async fn heartbeat_tokens(
        &self,
        monitor: MonitorId,
    ) -> Result<Vec<Loaded<HeartbeatToken>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .heartbeat_tokens
            .values()
            .filter(|t| t.monitor_id == monitor)
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn heartbeat_pings(
        &self,
        monitor: MonitorId,
    ) -> Result<Vec<Loaded<HeartbeatPing>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .heartbeat_pings
            .range((monitor, NodeId::from_uuid(uuid::Uuid::nil()))..)
            .take_while(|((m, _), _)| *m == monitor)
            .map(|(_, r)| Ok(r.clone()))
            .collect())
    }

    async fn all_heartbeat_pings(&self) -> Result<Vec<Loaded<HeartbeatPing>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .heartbeat_pings
            .values()
            .cloned()
            .map(Ok)
            .collect())
    }
}

#[async_trait]
impl AlertingState for MemoryStore {
    async fn apply_alerting(&self, writes: &[AlertingWrite]) -> Result<WriteReceipt, StorageError> {
        validate_alerting_batch(writes)?;
        let mut guard = self.enter(Access::Write).await?;
        let s = &mut *guard;
        let mut changed = false;
        for w in writes {
            changed |= match w {
                AlertingWrite::InsertIncident(r) => {
                    insert_absent(&mut s.incidents, r.incident_id, r.clone())
                }
                AlertingWrite::InsertIncidentEvent(r) => {
                    insert_absent(&mut s.incident_events, r.event_id, r.clone())
                }
                AlertingWrite::InsertDoc(r) => {
                    insert_absent(&mut s.config_docs, r.doc_id, r.clone())
                }
                AlertingWrite::InsertDocEvent(r) => {
                    insert_absent(&mut s.config_doc_events, r.event_id, r.clone())
                }
                AlertingWrite::InsertNotification(r) => {
                    insert_absent(&mut s.notifications, r.notification_id.clone(), r.clone())
                }
                AlertingWrite::InsertAttempt(r) => {
                    insert_absent(&mut s.attempts, r.attempt_id, r.clone())
                }
                AlertingWrite::PutNodeNotifiers(r) => {
                    s.node_notifiers.insert(r.node_id, r.clone()).as_ref() != Some(r)
                }
            };
        }
        Ok(self.receipt(s, changed, changed))
    }

    async fn incident(
        &self,
        id: IncidentId,
    ) -> Result<Option<Loaded<IncidentIdentity>>, StorageError> {
        let guard = self.enter(Access::Read).await?;
        if guard.invalid_incidents.contains_key(&id.to_string()) {
            return Ok(Some(Err(InvalidRow {
                table: "incidents",
                key: id.to_string(),
                reason: "injected".to_string(),
            })));
        }
        Ok(guard.incidents.get(&id).cloned().map(Ok))
    }

    async fn incidents(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<IncidentIdentity, String>, StorageError> {
        let guard = self.enter(Access::Read).await?;
        let rows = guard
            .incidents
            .iter()
            .map(|(id, r)| (id.to_string(), r.clone()))
            .collect();
        Ok(page_after(rows, after, limit.min(MAX_ALERTING_ROWS)))
    }

    async fn incident_events(
        &self,
        incidents: &[IncidentId],
    ) -> Result<Vec<Loaded<IncidentEvent>>, StorageError> {
        let wanted: BTreeSet<IncidentId> = incidents.iter().copied().collect();
        let guard = self.enter(Access::Read).await?;
        let mut rows: Vec<&IncidentEvent> = guard
            .incident_events
            .values()
            .filter(|e| wanted.contains(&e.incident_id))
            .collect();
        rows.sort_by_key(|e| (e.incident_id, e.clock, e.event_id));
        Ok(rows.into_iter().cloned().map(Ok).collect())
    }

    async fn incident_events_since(
        &self,
        after: Option<(i64, IncidentEventId)>,
        limit: u32,
    ) -> Result<Vec<Loaded<IncidentEvent>>, StorageError> {
        let guard = self.enter(Access::Read).await?;
        let mut rows: Vec<&IncidentEvent> = guard
            .incident_events
            .values()
            .filter(|e| after.is_none_or(|a| (e.created_at.0, e.event_id) > a))
            .collect();
        rows.sort_by_key(|e| (e.created_at, e.event_id));
        Ok(rows
            .into_iter()
            .take(limit.min(MAX_ALERTING_ROWS) as usize)
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn config_docs(
        &self,
        doc_type: DocType,
    ) -> Result<Vec<Loaded<ConfigDocIdentity>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .config_docs
            .values()
            .filter(|d| d.doc_type == doc_type)
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn config_doc_events(
        &self,
        docs: &[ConfigDocId],
    ) -> Result<Vec<Loaded<ConfigDocEvent>>, StorageError> {
        let wanted: BTreeSet<ConfigDocId> = docs.iter().copied().collect();
        let guard = self.enter(Access::Read).await?;
        let mut rows: Vec<&ConfigDocEvent> = guard
            .config_doc_events
            .values()
            .filter(|e| wanted.contains(&e.doc_id))
            .collect();
        rows.sort_by_key(|e| (e.doc_id, e.clock, e.event_id));
        Ok(rows.into_iter().cloned().map(Ok).collect())
    }

    async fn config_doc_heads(
        &self,
        doc_type: DocType,
    ) -> Result<Vec<Loaded<DocHead>>, StorageError> {
        let guard = self.enter(Access::Read).await?;
        Ok(guard
            .config_docs
            .values()
            .filter(|d| d.doc_type == doc_type)
            .map(|d| Ok(doc_head(&guard, d)))
            .collect())
    }

    async fn config_doc_head(
        &self,
        doc_type: DocType,
        id: ConfigDocId,
    ) -> Result<Option<Loaded<DocHead>>, StorageError> {
        let guard = self.enter(Access::Read).await?;
        Ok(guard
            .config_docs
            .get(&id)
            .filter(|d| d.doc_type == doc_type)
            .map(|d| Ok(doc_head(&guard, d))))
    }

    async fn config_doc_counts(&self, doc_type: DocType) -> Result<DocCounts, StorageError> {
        let guard = self.enter(Access::Read).await?;
        let docs: BTreeSet<ConfigDocId> = guard
            .config_docs
            .values()
            .filter(|d| d.doc_type == doc_type)
            .map(|d| d.doc_id)
            .collect();
        let events = guard
            .config_doc_events
            .values()
            .filter(|e| docs.contains(&e.doc_id))
            .count();
        Ok(DocCounts {
            docs: docs.len() as u64,
            events: events as u64,
        })
    }

    async fn notifications_since(
        &self,
        after: Option<(i64, NotificationId)>,
        limit: u32,
    ) -> Result<Vec<Loaded<Notification>>, StorageError> {
        let guard = self.enter(Access::Read).await?;
        let mut rows: Vec<&Notification> = guard
            .notifications
            .values()
            .filter(|n| {
                after
                    .as_ref()
                    .is_none_or(|(t, id)| (n.created_at.0, &n.notification_id) > (*t, id))
            })
            .collect();
        rows.sort_by_key(|n| (n.created_at, n.notification_id.clone()));
        Ok(rows
            .into_iter()
            .take(limit.min(MAX_ALERTING_ROWS) as usize)
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn notifications_before(
        &self,
        before: Option<(i64, NotificationId)>,
        limit: u32,
    ) -> Result<Vec<Loaded<Notification>>, StorageError> {
        let guard = self.enter(Access::Read).await?;
        let mut rows: Vec<&Notification> = guard
            .notifications
            .values()
            .filter(|n| {
                before
                    .as_ref()
                    .is_none_or(|(t, id)| (n.created_at.0, &n.notification_id) < (*t, id))
            })
            .collect();
        rows.sort_by_key(|n| std::cmp::Reverse((n.created_at, n.notification_id.clone())));
        Ok(rows
            .into_iter()
            .take(limit.min(MAX_ALERTING_ROWS) as usize)
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn notification(
        &self,
        id: &NotificationId,
    ) -> Result<Option<Loaded<Notification>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .notifications
            .get(id)
            .cloned()
            .map(Ok))
    }

    async fn attempts(&self, ids: &[NotificationId]) -> Result<Vec<Loaded<Attempt>>, StorageError> {
        let wanted: BTreeSet<&NotificationId> = ids.iter().collect();
        let guard = self.enter(Access::Read).await?;
        let mut rows: Vec<&Attempt> = guard
            .attempts
            .values()
            .filter(|a| wanted.contains(&a.notification_id))
            .collect();
        rows.sort_by_key(|a| (a.notification_id.clone(), a.at, a.attempt_id));
        Ok(rows.into_iter().cloned().map(Ok).collect())
    }

    async fn node_notifiers(&self) -> Result<Vec<Loaded<NodeNotifiers>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .node_notifiers
            .values()
            .cloned()
            .map(Ok)
            .collect())
    }
}

/// The document's head as the Corrosion store's SQL computes it: deleted when any event is a
/// deletion; otherwise the `set` with the greatest `(clock, event_id)`.
fn doc_head(state: &State, identity: &ConfigDocIdentity) -> DocHead {
    let events: Vec<&ConfigDocEvent> = state
        .config_doc_events
        .values()
        .filter(|e| e.doc_id == identity.doc_id)
        .collect();
    let deleted = events.iter().any(|e| e.change == DocChange::Deleted);
    let head = if deleted {
        None
    } else {
        events
            .into_iter()
            .filter(|e| matches!(e.change, DocChange::Set(_)))
            .max_by_key(|e| (e.clock, e.event_id))
            .cloned()
    };
    DocHead {
        identity: identity.clone(),
        head,
        deleted,
    }
}

fn insert_absent<K: Ord, V>(map: &mut BTreeMap<K, V>, key: K, value: V) -> bool {
    if map.contains_key(&key) {
        return false;
    }
    map.insert(key, value);
    true
}

/// A keyset page over rows already sorted by their raw key.
fn page_after<T>(
    rows: Vec<(String, T)>,
    after: Option<String>,
    limit: u32,
) -> KeysetPage<T, String> {
    let page: Vec<(String, T)> = rows
        .into_iter()
        .filter(|(k, _)| after.as_ref().is_none_or(|a| k > a))
        .take(limit as usize)
        .collect();
    let last_key = page.last().map(|(k, _)| k.clone());
    KeysetPage {
        rows: page.into_iter().map(|(_, r)| Ok(r)).collect(),
        last_key,
    }
}

#[async_trait]
impl UserRepository for MemoryStore {
    async fn apply(&self, writes: &[AuthWrite]) -> Result<WriteReceipt, StorageError> {
        validate_batch(writes)?;
        let mut guard = self.enter(Access::Write).await?;
        let s = &mut *guard;
        check_credential_kinds(writes, |id| s.credentials.get(&id).map(|c| c.kind))?;
        let mut changed = false;
        for w in writes {
            changed |= match w {
                AuthWrite::InsertUser(u) => insert_absent(&mut s.users, u.user_id, u.clone()),
                AuthWrite::ScrubUser(id) => match s.users.get_mut(id) {
                    Some(u) if u.username.is_some() => {
                        u.username = None;
                        true
                    }
                    _ => false,
                },
                AuthWrite::InsertUserEvent(e) => {
                    insert_absent(&mut s.user_events, e.event_id, e.clone())
                }
                AuthWrite::DeleteUserEvent(id) => s.user_events.remove(id).is_some(),
                AuthWrite::InsertCredential(c) => {
                    let row = CredentialRecord {
                        revoked_at: None,
                        retires: None,
                        ..c.clone()
                    };
                    let inserted = insert_absent(&mut s.credentials, c.credential_id, row);
                    let marked = c.retires.is_some_and(|retires| {
                        let mark = CredentialMark {
                            revoked_at: None,
                            retires: Some(retires),
                        };
                        insert_absent(&mut s.credential_marks, c.credential_id, mark)
                    });
                    inserted || marked
                }
                AuthWrite::DeleteCredential(id) => {
                    let removed = s.credentials.remove(id);
                    // An enrollment's mark goes with it; a revocation mark never does.
                    let unmarked = removed
                        .as_ref()
                        .is_some_and(|c| c.kind == CredentialKind::Enrollment)
                        && s.credential_marks
                            .get(id)
                            .is_some_and(|m| m.revoked_at.is_none())
                        && s.credential_marks.remove(id).is_some();
                    removed.is_some() || unmarked
                }
                AuthWrite::RevokeCredential { id, at } => {
                    let mark = s.credential_marks.entry(*id).or_default();
                    mark.revoked_at.is_none() && {
                        mark.revoked_at = Some(*at);
                        true
                    }
                }
                AuthWrite::InsertPasskey(p) => {
                    insert_absent(&mut s.passkeys, p.passkey_id, p.clone())
                }
                AuthWrite::DeletePasskey(id) => s.passkeys.remove(id).is_some(),
                AuthWrite::InsertAudit(a) => insert_absent(&mut s.audit, a.event_id, a.clone()),
                AuthWrite::DeleteAudit(id) => s.audit.remove(id).is_some(),
            };
        }
        Ok(self.receipt(s, changed, changed))
    }

    async fn get_user(&self, id: UserId) -> Result<Option<Loaded<UserIdentity>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .users
            .get(&id)
            .cloned()
            .map(Ok))
    }

    async fn users_by_username(
        &self,
        username: &Username,
    ) -> Result<Vec<Loaded<UserIdentity>>, StorageError> {
        let s = self.enter(Access::Read).await?;
        Ok(s.users
            .values()
            .filter(|u| u.username.as_ref() == Some(username))
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn users_by_ids(
        &self,
        ids: &[UserId],
    ) -> Result<Vec<Loaded<UserIdentity>>, StorageError> {
        let s = self.enter(Access::Read).await?;
        let unique: BTreeSet<UserId> = ids.iter().copied().collect();
        Ok(unique
            .iter()
            .filter_map(|id| s.users.get(id).cloned())
            .map(Ok)
            .collect())
    }

    async fn list_users(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<UserIdentity, String>, StorageError> {
        let s = self.enter(Access::Read).await?;
        let mut rows: Vec<(String, UserIdentity)> = s
            .users
            .values()
            .map(|u| (u.user_id.to_string(), u.clone()))
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(page_after(rows, after, limit))
    }

    async fn count_users(&self) -> Result<u64, StorageError> {
        Ok(self.enter(Access::Read).await?.users.len() as u64)
    }

    async fn user_events(&self, users: &[UserId]) -> Result<Vec<Loaded<UserEvent>>, StorageError> {
        let s = self.enter(Access::Read).await?;
        let mut rows: Vec<UserEvent> = s
            .user_events
            .values()
            .filter(|e| users.contains(&e.user_id))
            .cloned()
            .collect();
        rows.sort_by_key(|e| (e.user_id.to_string(), e.clock, e.event_id.to_string()));
        Ok(rows.into_iter().map(Ok).collect())
    }

    async fn get_credential(
        &self,
        id: CredentialId,
    ) -> Result<Option<Loaded<CredentialRecord>>, StorageError> {
        let s = self.enter(Access::Read).await?;
        let raw = id.to_string();
        if s.invalid_credentials.contains_key(&raw) {
            return Ok(Some(Err(InvalidRow {
                table: "credentials",
                key: raw,
                reason: "injected".into(),
            })));
        }
        Ok(s.credentials
            .get(&id)
            .map(|c| Ok(marked(&s.credential_marks, c))))
    }

    async fn credentials_by_ids(
        &self,
        ids: &[CredentialId],
    ) -> Result<Vec<Loaded<CredentialRecord>>, StorageError> {
        let s = self.enter(Access::Read).await?;
        let unique: BTreeSet<CredentialId> = ids.iter().copied().collect();
        Ok(unique
            .iter()
            .filter_map(|id| s.credentials.get(id))
            .map(|c| Ok(marked(&s.credential_marks, c)))
            .collect())
    }

    async fn credentials_for_user(
        &self,
        user: UserId,
        kind: CredentialKind,
    ) -> Result<Vec<Loaded<CredentialRecord>>, StorageError> {
        let s = self.enter(Access::Read).await?;
        let mut rows: Vec<CredentialRecord> = s
            .credentials
            .values()
            .filter(|c| c.user_id == Some(user) && c.kind == kind)
            .map(|c| marked(&s.credential_marks, c))
            .collect();
        rows.sort_by_key(|c| c.credential_id.to_string());
        Ok(rows.into_iter().map(Ok).collect())
    }

    async fn list_credentials(
        &self,
        kind: CredentialKind,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<CredentialRecord, String>, StorageError> {
        let s = self.enter(Access::Read).await?;
        let mut rows: Vec<(String, CredentialRecord)> = s
            .credentials
            .values()
            .filter(|c| c.kind == kind)
            .map(|c| (c.credential_id.to_string(), marked(&s.credential_marks, c)))
            .collect();
        rows.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(page_after(rows, after, limit))
    }

    async fn expired_credentials(
        &self,
        before: TimestampMs,
        limit: u32,
    ) -> Result<Vec<CredentialId>, StorageError> {
        let s = self.enter(Access::Read).await?;
        let mut rows: Vec<(TimestampMs, String, CredentialId)> = s
            .credentials
            .values()
            .filter(|c| c.kind != CredentialKind::Bootstrap)
            .filter_map(|c| {
                c.expires_at
                    .filter(|t| *t < before)
                    .map(|t| (t, c.credential_id.to_string(), c.credential_id))
            })
            .collect();
        rows.sort();
        Ok(rows
            .into_iter()
            .take(limit as usize)
            .map(|(_, _, id)| id)
            .collect())
    }

    async fn get_passkey(
        &self,
        id: PasskeyId,
    ) -> Result<Option<Loaded<PasskeyRecord>>, StorageError> {
        Ok(self
            .enter(Access::Read)
            .await?
            .passkeys
            .get(&id)
            .cloned()
            .map(Ok))
    }

    async fn passkeys_by_ids(
        &self,
        ids: &[PasskeyId],
    ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError> {
        let s = self.enter(Access::Read).await?;
        let unique: BTreeSet<PasskeyId> = ids.iter().copied().collect();
        Ok(unique
            .iter()
            .filter_map(|id| s.passkeys.get(id).cloned())
            .map(Ok)
            .collect())
    }

    async fn passkeys_for_user(
        &self,
        user: UserId,
    ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError> {
        let s = self.enter(Access::Read).await?;
        let mut rows: Vec<PasskeyRecord> = s
            .passkeys
            .values()
            .filter(|p| p.user_id == user)
            .cloned()
            .collect();
        rows.sort_by_key(|p| p.passkey_id.to_string());
        Ok(rows.into_iter().map(Ok).collect())
    }

    async fn passkeys_by_credential(
        &self,
        credential_id: &str,
    ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError> {
        let s = self.enter(Access::Read).await?;
        Ok(s.passkeys
            .values()
            .filter(|p| p.credential_id == credential_id)
            .cloned()
            .map(Ok)
            .collect())
    }

    async fn any_passkey(&self) -> Result<bool, StorageError> {
        Ok(!self.enter(Access::Read).await?.passkeys.is_empty())
    }
}

#[async_trait]
impl AuditRepository for MemoryStore {
    async fn list_audit(
        &self,
        before: Option<AuditKey>,
        limit: u32,
    ) -> Result<KeysetPage<AuditEvent, AuditKey>, StorageError> {
        let s = self.enter(Access::Read).await?;
        let mut rows: Vec<(AuditKey, AuditEvent)> = s
            .audit
            .values()
            .map(|e| {
                let key = AuditKey {
                    occurred_at_ms: e.occurred_at.0,
                    event_id: e.event_id.to_string(),
                };
                (key, e.clone())
            })
            .filter(|(k, _)| before.as_ref().is_none_or(|b| k < b))
            .collect();
        rows.sort_by(|a, b| b.0.cmp(&a.0));
        rows.truncate(limit as usize);
        let last_key = rows.last().map(|(k, _)| k.clone());
        Ok(KeysetPage {
            rows: rows.into_iter().map(|(_, e)| Ok(e)).collect(),
            last_key,
        })
    }

    async fn audit_before(
        &self,
        before: TimestampMs,
        limit: u32,
    ) -> Result<Vec<AuditEventId>, StorageError> {
        let s = self.enter(Access::Read).await?;
        let mut rows: Vec<(TimestampMs, String, AuditEventId)> = s
            .audit
            .values()
            .filter(|e| e.occurred_at < before)
            .map(|e| (e.occurred_at, e.event_id.to_string(), e.event_id))
            .collect();
        rows.sort();
        Ok(rows
            .into_iter()
            .take(limit as usize)
            .map(|(_, _, id)| id)
            .collect())
    }
}
