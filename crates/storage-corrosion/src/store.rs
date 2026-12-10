//! The storage traits over Corrosion's HTTP API (ADR-0009). Every write is idempotent by
//! construction (`ON CONFLICT DO NOTHING`, absolute or guarded upserts), so the client may
//! resend it; every replicated row read back is re-validated (`map`).

use crate::map::{
    audit_from_row, audit_params, credential_from_row, credential_params, heartbeat_from_row,
    heartbeat_params, identity_from_row, identity_params, passkey_from_row, passkey_params,
    registration_from_row, registration_params, revision_from_row, revision_params,
    user_event_from_row, user_event_params, user_from_row, user_params,
};
use crate::schema::REQUIRED;
use crate::sql;
use async_trait::async_trait;
use corrosion_client::{
    CorrosionClient, Error as ClientError, Idempotency, Row, SqlValue, Statement, TxOutcome,
    WriteDisposition,
};
use meshuptime_domain::auth::{
    AuditEvent, CredentialKind, CredentialRecord, PasskeyRecord, UserEvent, UserIdentity, Username,
};
use meshuptime_domain::ids::{ActorId, MonitorId, NodeId, OperationId, RevisionId};
use meshuptime_domain::ids::{AuditEventId, CredentialId, PasskeyId, UserId};
use meshuptime_domain::monitor::MonitorRevision;
use meshuptime_domain::node::{NodeHeartbeat, NodeRegistration, validate_registration};
use meshuptime_domain::time::TimestampMs;
use meshuptime_observability::names::REPLICATED_ROWS_INVALID_TOTAL;
use meshuptime_storage::{
    AuditKey, AuditRepository, AuthWrite, HistoryKey, InsertOutcome, InvalidRow, KeysetPage,
    Loaded, MonitorIdentity, MonitorRepository, MonitorRevisionRepository, NodeRepository,
    ReplicationSignals, SchemaStatus, StorageError, StorageHealth, UserRepository, WriteReceipt,
    check_credential_kinds, kind_checked_credentials, validate_batch,
};
use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, Instant};

mod alerting;

/// Monitor ids per `json_each` parameter.
const IDS_PER_QUERY: usize = 200;
/// Revisions deleted per transaction. Each delete is one change of about 70 estimated bytes,
/// so a batch stays well inside one 8 KiB broadcast chunk (upstream #628).
const DELETES_PER_TX: usize = 64;

#[derive(Clone, Debug)]
pub struct CorrosionStore {
    client: CorrosionClient,
}

impl CorrosionStore {
    pub fn new(client: CorrosionClient) -> Self {
        CorrosionStore { client }
    }

    pub fn client(&self) -> &CorrosionClient {
        &self.client
    }

    async fn rows(
        &self,
        sql: &'static str,
        params: Vec<SqlValue>,
    ) -> Result<Vec<Row>, StorageError> {
        match self.client.query(&statement(sql, params)).await {
            Ok(result) => Ok(result.rows),
            Err(e) => Err(map_error(e, false)),
        }
    }

    async fn write(&self, statements: &[Statement]) -> Result<TxOutcome, StorageError> {
        self.client
            .transaction(statements, Idempotency::Idempotent)
            .await
            .map_err(|e| map_error(e, true))
    }

    async fn count(&self, sql: &'static str) -> Result<u64, StorageError> {
        let rows = self.rows(sql, vec![]).await?;
        let row = rows
            .first()
            .ok_or_else(|| StorageError::Internal("count returned no row".into()))?;
        let n: i64 = row
            .get("n")
            .map_err(|e| StorageError::Internal(e.to_string()))?;
        u64::try_from(n).map_err(|_| StorageError::Internal(format!("negative count {n}")))
    }

    async fn revisions(
        &self,
        sql: &'static str,
        params: Vec<SqlValue>,
    ) -> Result<Vec<Loaded<MonitorRevision>>, StorageError> {
        Ok(self
            .rows(sql, params)
            .await?
            .iter()
            .map(|r| checked(revision_from_row(r)))
            .collect())
    }
}

fn statement(sql: &'static str, params: Vec<SqlValue>) -> Statement {
    params
        .into_iter()
        .fold(Statement::new(sql), Statement::bind)
}

fn json_array<T: ToString>(items: &[T]) -> SqlValue {
    let strings: Vec<String> = items.iter().map(ToString::to_string).collect();
    SqlValue::Text(serde_json::to_string(&strings).unwrap_or_else(|_| "[]".into()))
}

/// Count (and log) a row that failed validation; callers decide whether to skip it.
fn checked<T>(loaded: Loaded<T>) -> Loaded<T> {
    if let Err(bad) = &loaded {
        record_invalid(bad);
    }
    loaded
}

fn record_invalid(bad: &InvalidRow) {
    metrics::counter!(REPLICATED_ROWS_INVALID_TOTAL, "table" => bad.table).increment(1);
    tracing::debug!(table = bad.table, key = %bad.key, reason = %bad.reason, "replicated row failed validation");
}

fn inserted(outcome: &TxOutcome, statement_index: usize) -> Result<InsertOutcome, StorageError> {
    let result = outcome.results.get(statement_index).ok_or_else(|| {
        StorageError::Internal(format!(
            "transaction returned {} results",
            outcome.results.len()
        ))
    })?;
    Ok(if result.rows_affected > 0 {
        InsertOutcome::Inserted
    } else {
        InsertOutcome::AlreadyExisted
    })
}

fn receipt(outcome: TxOutcome) -> WriteReceipt {
    WriteReceipt {
        applied: outcome.results.iter().any(|r| r.rows_affected > 0),
        actor_id: outcome
            .actor_id
            .as_deref()
            .and_then(|a| ActorId::parse(a).ok()),
        version: outcome.version,
    }
}

/// Map a client error. A write whose outcome is unknown is ambiguous whatever its cause; the
/// rest follow the error kind. Messages may contain SQL and are for logs only.
pub fn map_error(e: ClientError, write: bool) -> StorageError {
    let message = e.to_string();
    if write && e.write_disposition() == WriteDisposition::Unknown {
        return StorageError::AmbiguousWrite(message);
    }
    match e {
        ClientError::AmbiguousWrite(_) => StorageError::AmbiguousWrite(message),
        ClientError::SchemaIncompatible(_) => StorageError::SchemaIncompatible(message),
        ClientError::InvalidStatement(_)
        | ClientError::TransactionFailed { .. }
        | ClientError::Guard(_) => StorageError::Rejected(message),
        // A wrong token or endpoint is a deployment fault, but to callers it is the same as an
        // unreachable store: nothing was executed and the node must not report ready.
        ClientError::Unavailable(_)
        | ClientError::Transport(_)
        | ClientError::Timeout { .. }
        | ClientError::Unauthorized
        | ClientError::Misdirected => StorageError::Unavailable(message),
        ClientError::Serialization(_)
        | ClientError::Protocol(_)
        | ClientError::Subscription { .. } => StorageError::Internal(message),
    }
}

#[async_trait]
impl MonitorRepository for CorrosionStore {
    async fn create(
        &self,
        identity: &MonitorIdentity,
        first: &MonitorRevision,
    ) -> Result<InsertOutcome, StorageError> {
        let outcome = self
            .write(&[
                statement(sql::INSERT_MONITOR, identity_params(identity)),
                statement(sql::INSERT_REVISION, revision_params(first)?),
            ])
            .await?;
        inserted(&outcome, 1)
    }

    async fn get_identity(
        &self,
        id: MonitorId,
    ) -> Result<Option<Loaded<MonitorIdentity>>, StorageError> {
        let rows = self
            .rows(sql::GET_MONITOR, vec![id.to_string().into()])
            .await?;
        Ok(rows.first().map(|r| checked(identity_from_row(r))))
    }

    async fn list_identities(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<MonitorIdentity, String>, StorageError> {
        let rows = self
            .rows(
                sql::LIST_MONITORS,
                vec![after.unwrap_or_default().into(), limit.into()],
            )
            .await?;
        Ok(KeysetPage {
            last_key: rows.last().and_then(|r| r.get::<String>("monitor_id").ok()),
            rows: rows.iter().map(|r| checked(identity_from_row(r))).collect(),
        })
    }

    async fn identities_for(
        &self,
        ids: &[MonitorId],
    ) -> Result<Vec<Loaded<MonitorIdentity>>, StorageError> {
        let mut found = Vec::new();
        for chunk in ids.chunks(IDS_PER_QUERY) {
            let rows = self
                .rows(sql::MONITORS_FOR_IDS, vec![json_array(chunk)])
                .await?;
            found.extend(rows.iter().map(|r| checked(identity_from_row(r))));
        }
        Ok(found)
    }

    async fn count_monitors(&self) -> Result<u64, StorageError> {
        self.count(sql::COUNT_MONITORS).await
    }
}

#[async_trait]
impl MonitorRevisionRepository for CorrosionStore {
    async fn append(&self, revision: &MonitorRevision) -> Result<InsertOutcome, StorageError> {
        let outcome = self
            .write(&[statement(sql::INSERT_REVISION, revision_params(revision)?)])
            .await?;
        inserted(&outcome, 0)
    }

    async fn get(&self, id: RevisionId) -> Result<Option<Loaded<MonitorRevision>>, StorageError> {
        Ok(self
            .revisions(sql::GET_REVISION, vec![id.to_string().into()])
            .await?
            .into_iter()
            .next())
    }

    async fn find_by_op(
        &self,
        op: &OperationId,
    ) -> Result<Vec<Loaded<MonitorRevision>>, StorageError> {
        self.revisions(sql::FIND_REVISIONS_BY_OP, vec![op.as_str().into()])
            .await
    }

    async fn revisions_for(
        &self,
        monitors: &[MonitorId],
    ) -> Result<Vec<Loaded<MonitorRevision>>, StorageError> {
        let unique: Vec<MonitorId> = monitors
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut out = Vec::new();
        for chunk in unique.chunks(IDS_PER_QUERY) {
            out.extend(
                self.revisions(sql::REVISIONS_FOR_MONITORS, vec![json_array(chunk)])
                    .await?,
            );
        }
        Ok(out)
    }

    async fn history(
        &self,
        monitor: MonitorId,
        before: Option<HistoryKey>,
        limit: u32,
    ) -> Result<KeysetPage<MonitorRevision, HistoryKey>, StorageError> {
        // No cursor: every integer clock is below i64::MAX.
        let (clock, id) = before.map_or((i64::MAX, String::new()), |k| (k.clock_ms, k.revision_id));
        let rows = self
            .rows(
                sql::HISTORY,
                vec![
                    monitor.to_string().into(),
                    clock.into(),
                    id.into(),
                    limit.into(),
                ],
            )
            .await?;
        let last_key = rows.last().and_then(|r| {
            Some(HistoryKey {
                clock_ms: r.get::<i64>("clock_ms").ok()?,
                revision_id: r.get::<String>("revision_id").ok()?,
            })
        });
        Ok(KeysetPage {
            rows: rows.iter().map(|r| checked(revision_from_row(r))).collect(),
            last_key,
        })
    }

    /// Deletes in the order given, in small transactions; callers pass the oldest revisions
    /// first so that an interrupted batch never leaves a gap below a kept revision.
    async fn delete(&self, ids: &[RevisionId]) -> Result<u64, StorageError> {
        let mut deleted = 0;
        for chunk in ids.chunks(DELETES_PER_TX) {
            let outcome = self
                .write(&[statement(sql::DELETE_REVISIONS, vec![json_array(chunk)])])
                .await?;
            deleted += outcome.results.iter().map(|r| r.rows_affected).sum::<u64>();
        }
        Ok(deleted)
    }

    async fn count_revisions(&self) -> Result<u64, StorageError> {
        self.count(sql::COUNT_REVISIONS).await
    }
}

#[async_trait]
impl NodeRepository for CorrosionStore {
    async fn upsert_registration(
        &self,
        registration: &NodeRegistration,
    ) -> Result<WriteReceipt, StorageError> {
        validate_registration(registration).map_err(StorageError::Rejected)?;
        Ok(receipt(
            self.write(&[statement(
                sql::UPSERT_NODE,
                registration_params(registration),
            )])
            .await?,
        ))
    }

    async fn write_heartbeat(
        &self,
        heartbeat: &NodeHeartbeat,
    ) -> Result<WriteReceipt, StorageError> {
        Ok(receipt(
            self.write(&[statement(
                sql::UPSERT_HEARTBEAT,
                heartbeat_params(heartbeat),
            )])
            .await?,
        ))
    }

    async fn registrations(&self) -> Result<Vec<Loaded<NodeRegistration>>, StorageError> {
        Ok(self
            .rows(sql::LIST_NODES, vec![])
            .await?
            .iter()
            .map(|r| checked(registration_from_row(r)))
            .collect())
    }

    async fn registration(
        &self,
        id: NodeId,
    ) -> Result<Option<Loaded<NodeRegistration>>, StorageError> {
        let rows = self
            .rows(sql::GET_NODE, vec![id.to_string().into()])
            .await?;
        Ok(rows.first().map(|r| checked(registration_from_row(r))))
    }

    async fn heartbeats(&self) -> Result<Vec<Loaded<NodeHeartbeat>>, StorageError> {
        Ok(self
            .rows(sql::LIST_HEARTBEATS, vec![])
            .await?
            .iter()
            .map(|r| checked(heartbeat_from_row(r)))
            .collect())
    }

    async fn count_nodes(&self) -> Result<u64, StorageError> {
        self.count(sql::COUNT_NODES).await
    }
}

#[async_trait]
impl StorageHealth for CorrosionStore {
    async fn ping(&self) -> Result<Duration, StorageError> {
        let started = Instant::now();
        self.rows(sql::PING, vec![]).await?;
        Ok(started.elapsed())
    }

    async fn schema_status(&self) -> Result<SchemaStatus, StorageError> {
        let mut missing = Vec::new();
        for (table, columns) in REQUIRED {
            let rows = self.rows(sql::TABLE_COLUMNS, vec![(*table).into()]).await?;
            let present: BTreeSet<String> = rows
                .iter()
                .filter_map(|r| r.get::<String>("name").ok())
                .collect();
            missing.extend(
                columns
                    .iter()
                    .filter(|c| !present.contains(**c))
                    .map(|c| format!("{table}.{c}")),
            );
        }
        Ok(SchemaStatus {
            compatible: missing.is_empty(),
            missing,
        })
    }

    async fn replication(&self) -> Result<Option<ReplicationSignals>, StorageError> {
        let health = self
            .client
            .health()
            .await
            .map_err(|e| map_error(e, false))?;
        if !health.db_ok {
            return Err(StorageError::Unavailable(
                "corrosion reports its database check failing".into(),
            ));
        }
        Ok(Some(ReplicationSignals {
            gaps: health.gaps,
            members: health.members,
            p99_lag_secs: health.p99_lag_secs,
            queue_size: health.queue_size,
        }))
    }
}

/// The statements of one write. `stored` holds the stored kinds of the credentials the batch
/// deletes or revokes. Marks are rows of their own (`credential_marks`), so a batch touches
/// that table only when it carries a mark: plain credential writes still replicate to nodes
/// on schema 7.
fn auth_statements(
    write: &AuthWrite,
    stored: &BTreeMap<CredentialId, CredentialKind>,
) -> Vec<Statement> {
    let one = |sql, params| vec![statement(sql, params)];
    match write {
        AuthWrite::InsertUser(u) => one(sql::INSERT_USER, user_params(u)),
        AuthWrite::ScrubUser(id) => one(sql::UPDATE_SCRUB_USER, vec![id.to_string().into()]),
        AuthWrite::InsertUserEvent(e) => one(sql::INSERT_USER_EVENT, user_event_params(e)),
        AuthWrite::DeleteUserEvent(id) => one(sql::DELETE_USER_EVENT, vec![id.to_string().into()]),
        AuthWrite::InsertCredential(c) => {
            let mut out = one(sql::INSERT_CREDENTIAL, credential_params(c));
            if let Some(retires) = c.retires {
                out.push(statement(
                    sql::INSERT_CREDENTIAL_MARK,
                    vec![
                        c.credential_id.to_string().into(),
                        retires.to_string().into(),
                    ],
                ));
            }
            out
        }
        AuthWrite::DeleteCredential(id) => {
            let mut out = one(sql::DELETE_CREDENTIAL, vec![id.to_string().into()]);
            if stored.get(id) == Some(&CredentialKind::Enrollment) {
                out.push(statement(
                    sql::DELETE_CREDENTIAL_MARK,
                    vec![id.to_string().into()],
                ));
            }
            out
        }
        AuthWrite::RevokeCredential { id, at } => one(
            sql::REVOKE_CREDENTIAL,
            vec![id.to_string().into(), at.0.into()],
        ),
        AuthWrite::InsertPasskey(p) => one(sql::INSERT_PASSKEY, passkey_params(p)),
        AuthWrite::DeletePasskey(id) => one(sql::DELETE_PASSKEY, vec![id.to_string().into()]),
        AuthWrite::InsertAudit(e) => one(sql::INSERT_AUDIT, audit_params(e)),
        AuthWrite::DeleteAudit(id) => one(sql::DELETE_AUDIT, vec![id.to_string().into()]),
    }
}

impl CorrosionStore {
    async fn loaded<T>(
        &self,
        sql: &'static str,
        params: Vec<SqlValue>,
        map: fn(&Row) -> Loaded<T>,
    ) -> Result<Vec<Loaded<T>>, StorageError> {
        Ok(self
            .rows(sql, params)
            .await?
            .iter()
            .map(|r| checked(map(r)))
            .collect())
    }

    async fn one<T>(
        &self,
        sql: &'static str,
        key: String,
        map: fn(&Row) -> Loaded<T>,
    ) -> Result<Option<Loaded<T>>, StorageError> {
        Ok(self
            .loaded(sql, vec![key.into()], map)
            .await?
            .into_iter()
            .next())
    }

    /// A keyset page by raw text key `column`; `params` are the query's leading parameters.
    async fn text_page<T>(
        &self,
        sql: &'static str,
        mut params: Vec<SqlValue>,
        after: Option<String>,
        limit: u32,
        column: &str,
        map: fn(&Row) -> Loaded<T>,
    ) -> Result<KeysetPage<T, String>, StorageError> {
        params.push(after.unwrap_or_default().into());
        params.push(limit.into());
        let rows = self.rows(sql, params).await?;
        let last_key = rows.last().and_then(|r| r.get::<String>(column).ok());
        Ok(KeysetPage {
            rows: rows.iter().map(|r| checked(map(r))).collect(),
            last_key,
        })
    }

    async fn ids<T: std::str::FromStr>(
        &self,
        sql: &'static str,
        params: Vec<SqlValue>,
        column: &str,
    ) -> Result<Vec<T>, StorageError> {
        Ok(self
            .rows(sql, params)
            .await?
            .iter()
            .filter_map(|r| r.get::<String>(column).ok()?.parse().ok())
            .collect())
    }
}

#[async_trait]
impl UserRepository for CorrosionStore {
    async fn apply(&self, writes: &[AuthWrite]) -> Result<WriteReceipt, StorageError> {
        validate_batch(writes)?;
        if writes.is_empty() {
            return Ok(WriteReceipt::default());
        }
        // One read (a batch holds at most MAX_AUTH_BATCH ids) for the kinds the checks need.
        let checked = kind_checked_credentials(writes);
        let stored: BTreeMap<CredentialId, CredentialKind> = if checked.is_empty() {
            BTreeMap::new()
        } else {
            self.rows(sql::CREDENTIAL_KINDS, vec![json_array(&checked)])
                .await?
                .iter()
                .filter_map(|r| {
                    let id = r.get::<String>("credential_id").ok()?.parse().ok()?;
                    let kind = CredentialKind::parse(&r.get::<String>("kind").ok()?).ok()?;
                    Some((id, kind))
                })
                .collect()
        };
        check_credential_kinds(writes, |id| stored.get(&id).copied())?;
        let statements: Vec<Statement> = writes
            .iter()
            .flat_map(|w| auth_statements(w, &stored))
            .collect();
        self.write(&statements).await.map(receipt)
    }

    async fn get_user(&self, id: UserId) -> Result<Option<Loaded<UserIdentity>>, StorageError> {
        self.one(sql::GET_USER, id.to_string(), user_from_row).await
    }

    async fn users_by_username(
        &self,
        username: &Username,
    ) -> Result<Vec<Loaded<UserIdentity>>, StorageError> {
        self.loaded(
            sql::USERS_BY_USERNAME,
            vec![username.as_str().into()],
            user_from_row,
        )
        .await
    }

    async fn users_by_ids(
        &self,
        ids: &[UserId],
    ) -> Result<Vec<Loaded<UserIdentity>>, StorageError> {
        let unique: Vec<UserId> = ids
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut out = Vec::new();
        for chunk in unique.chunks(IDS_PER_QUERY) {
            out.extend(
                self.loaded(sql::USERS_BY_IDS, vec![json_array(chunk)], user_from_row)
                    .await?,
            );
        }
        Ok(out)
    }

    async fn list_users(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<UserIdentity, String>, StorageError> {
        self.text_page(
            sql::LIST_USERS,
            vec![],
            after,
            limit,
            "user_id",
            user_from_row,
        )
        .await
    }

    async fn count_users(&self) -> Result<u64, StorageError> {
        self.count(sql::COUNT_USERS).await
    }

    async fn user_events(&self, users: &[UserId]) -> Result<Vec<Loaded<UserEvent>>, StorageError> {
        let unique: Vec<UserId> = users
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut out = Vec::new();
        for chunk in unique.chunks(IDS_PER_QUERY) {
            out.extend(
                self.loaded(
                    sql::USER_EVENTS_FOR,
                    vec![json_array(chunk)],
                    user_event_from_row,
                )
                .await?,
            );
        }
        Ok(out)
    }

    async fn get_credential(
        &self,
        id: CredentialId,
    ) -> Result<Option<Loaded<CredentialRecord>>, StorageError> {
        self.one(sql::GET_CREDENTIAL, id.to_string(), credential_from_row)
            .await
    }

    async fn credentials_by_ids(
        &self,
        ids: &[CredentialId],
    ) -> Result<Vec<Loaded<CredentialRecord>>, StorageError> {
        let unique: Vec<CredentialId> = ids
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut out = Vec::new();
        for chunk in unique.chunks(IDS_PER_QUERY) {
            out.extend(
                self.loaded(
                    sql::CREDENTIALS_BY_IDS,
                    vec![json_array(chunk)],
                    credential_from_row,
                )
                .await?,
            );
        }
        Ok(out)
    }

    async fn credentials_for_user(
        &self,
        user: UserId,
        kind: CredentialKind,
    ) -> Result<Vec<Loaded<CredentialRecord>>, StorageError> {
        self.loaded(
            sql::CREDENTIALS_FOR_USER,
            vec![user.to_string().into(), kind.as_str().into()],
            credential_from_row,
        )
        .await
    }

    async fn list_credentials(
        &self,
        kind: CredentialKind,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<CredentialRecord, String>, StorageError> {
        self.text_page(
            sql::LIST_CREDENTIALS,
            vec![kind.as_str().into()],
            after,
            limit,
            "credential_id",
            credential_from_row,
        )
        .await
    }

    async fn expired_credentials(
        &self,
        before: TimestampMs,
        limit: u32,
    ) -> Result<Vec<CredentialId>, StorageError> {
        self.ids(
            sql::EXPIRED_CREDENTIALS,
            vec![before.0.into(), limit.into()],
            "credential_id",
        )
        .await
    }

    async fn get_passkey(
        &self,
        id: PasskeyId,
    ) -> Result<Option<Loaded<PasskeyRecord>>, StorageError> {
        self.one(sql::GET_PASSKEY, id.to_string(), passkey_from_row)
            .await
    }

    async fn passkeys_by_ids(
        &self,
        ids: &[PasskeyId],
    ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError> {
        let unique: Vec<PasskeyId> = ids
            .iter()
            .copied()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let mut out = Vec::new();
        for chunk in unique.chunks(IDS_PER_QUERY) {
            out.extend(
                self.loaded(
                    sql::PASSKEYS_BY_IDS,
                    vec![json_array(chunk)],
                    passkey_from_row,
                )
                .await?,
            );
        }
        Ok(out)
    }

    async fn passkeys_for_user(
        &self,
        user: UserId,
    ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError> {
        self.loaded(
            sql::PASSKEYS_FOR_USER,
            vec![user.to_string().into()],
            passkey_from_row,
        )
        .await
    }

    async fn passkeys_by_credential(
        &self,
        credential_id: &str,
    ) -> Result<Vec<Loaded<PasskeyRecord>>, StorageError> {
        self.loaded(
            sql::PASSKEYS_BY_CREDENTIAL,
            vec![credential_id.into()],
            passkey_from_row,
        )
        .await
    }

    async fn any_passkey(&self) -> Result<bool, StorageError> {
        Ok(self.count(sql::ANY_PASSKEY).await? > 0)
    }
}

#[async_trait]
impl AuditRepository for CorrosionStore {
    async fn list_audit(
        &self,
        before: Option<AuditKey>,
        limit: u32,
    ) -> Result<KeysetPage<AuditEvent, AuditKey>, StorageError> {
        // No cursor: every integer time is below i64::MAX.
        let (at, id) = before.map_or((i64::MAX, String::new()), |k| {
            (k.occurred_at_ms, k.event_id)
        });
        let rows = self
            .rows(sql::LIST_AUDIT, vec![at.into(), id.into(), limit.into()])
            .await?;
        let last_key = rows.last().and_then(|r| {
            Some(AuditKey {
                occurred_at_ms: r.get::<i64>("occurred_at_ms").ok()?,
                event_id: r.get::<String>("event_id").ok()?,
            })
        });
        Ok(KeysetPage {
            rows: rows.iter().map(|r| checked(audit_from_row(r))).collect(),
            last_key,
        })
    }

    async fn audit_before(
        &self,
        before: TimestampMs,
        limit: u32,
    ) -> Result<Vec<AuditEventId>, StorageError> {
        self.ids(
            sql::AUDIT_BEFORE,
            vec![before.0.into(), limit.into()],
            "event_id",
        )
        .await
    }
}

// ---- The mesh registry (ADR-0017) ----

use crate::map::{
    heartbeat_ping_from_row, heartbeat_ping_params, heartbeat_token_from_row,
    heartbeat_token_params, pair_key, probe_state_from_row, probe_state_params,
    probe_verdict_params,
};
use crate::map::{
    mesh_certificate_from_row, mesh_certificate_params, mesh_crl_from_row, mesh_crl_params,
    mesh_endpoint_from_row, mesh_endpoint_params, mesh_enrollment_from_row, mesh_enrollment_params,
    mesh_enrollment_use_from_row, mesh_enrollment_use_params, mesh_member_from_row,
    mesh_member_params, mesh_revocation_from_row, mesh_revocation_params,
};
use meshuptime_domain::membership::{
    CertificateRecord, CrlRecord, EndpointRecord, EnrollmentRecord, EnrollmentUse, MemberRecord,
    RevocationRecord,
};
use meshuptime_domain::monitor::{HeartbeatPing, HeartbeatToken, ProbeState};
use meshuptime_storage::{MAX_MESH_ROWS, MeshRegistry, MeshWrite, validate_mesh_batch};
use meshuptime_storage::{
    MAX_MONITORING_ROWS, MonitoringState, MonitoringWrite, validate_monitoring_batch,
};

fn monitoring_statement(write: &MonitoringWrite) -> Statement {
    match write {
        MonitoringWrite::PutProbeState(r) => {
            statement(sql::UPSERT_PROBE_STATE, probe_state_params(r))
        }
        MonitoringWrite::PutProbeVerdict(r) => {
            statement(sql::UPSERT_PROBE_VERDICT, probe_verdict_params(r))
        }
        MonitoringWrite::WithdrawProbeState {
            monitor_id,
            node_id,
            at_ms,
        } => statement(
            sql::UPDATE_PROBE_STATE_WITHDRAWN,
            vec![(*at_ms).into(), pair_key(*monitor_id, *node_id).into()],
        ),
        MonitoringWrite::InsertHeartbeatToken(r) => {
            statement(sql::INSERT_HEARTBEAT_TOKEN, heartbeat_token_params(r))
        }
        MonitoringWrite::PutHeartbeatPing(r) => {
            statement(sql::UPSERT_HEARTBEAT_PING, heartbeat_ping_params(r))
        }
    }
}

#[async_trait]
impl MonitoringState for CorrosionStore {
    async fn apply_monitoring(
        &self,
        writes: &[MonitoringWrite],
    ) -> Result<WriteReceipt, StorageError> {
        validate_monitoring_batch(writes)?;
        if writes.is_empty() {
            return Ok(WriteReceipt::default());
        }
        // A verdict put must stay applicable on schema 5 nodes (upstream #620), but a put that
        // creates its row would carry every column, because cr-sqlite records each column of an
        // inserted row. So a missing row is created first, withdrawn (readers skip it), in a
        // transaction of its own: that one stays unapplied on schema 5 nodes, and the put is
        // then an update, which carries only the columns it changes, so a schema 5 node builds
        // the whole row from it (the columns it leaves out keep their default values there).
        // If the put then fails, the row stays withdrawn until the writer retries.
        let creates: Vec<Statement> = writes
            .iter()
            .filter_map(|w| match w {
                MonitoringWrite::PutProbeVerdict(r) => Some(statement(
                    sql::INSERT_PROBE_STATE_WITHDRAWN,
                    vec![pair_key(r.monitor_id, r.node_id).into()],
                )),
                _ => None,
            })
            .collect();
        if !creates.is_empty() {
            self.write(&creates).await?;
        }
        let statements: Vec<Statement> = writes.iter().map(monitoring_statement).collect();
        self.write(&statements).await.map(receipt)
    }

    async fn probe_states(
        &self,
        monitor: MonitorId,
    ) -> Result<Vec<Loaded<ProbeState>>, StorageError> {
        self.loaded(
            sql::PROBE_STATES_FOR,
            vec![monitor.to_string().into(), MAX_MONITORING_ROWS.into()],
            probe_state_from_row,
        )
        .await
    }

    async fn all_probe_states(&self) -> Result<Vec<Loaded<ProbeState>>, StorageError> {
        self.loaded(
            sql::ALL_PROBE_STATES,
            vec![MAX_MONITORING_ROWS.into()],
            probe_state_from_row,
        )
        .await
    }

    async fn heartbeat_token(
        &self,
        token_hash: &str,
    ) -> Result<Option<Loaded<HeartbeatToken>>, StorageError> {
        Ok(self
            .loaded(
                sql::HEARTBEAT_TOKEN,
                vec![token_hash.to_string().into()],
                heartbeat_token_from_row,
            )
            .await?
            .into_iter()
            .next())
    }

    async fn heartbeat_tokens(
        &self,
        monitor: MonitorId,
    ) -> Result<Vec<Loaded<HeartbeatToken>>, StorageError> {
        self.loaded(
            sql::HEARTBEAT_TOKENS_FOR,
            vec![monitor.to_string().into(), MAX_MONITORING_ROWS.into()],
            heartbeat_token_from_row,
        )
        .await
    }

    async fn heartbeat_pings(
        &self,
        monitor: MonitorId,
    ) -> Result<Vec<Loaded<HeartbeatPing>>, StorageError> {
        self.loaded(
            sql::HEARTBEAT_PINGS_FOR,
            vec![monitor.to_string().into(), MAX_MONITORING_ROWS.into()],
            heartbeat_ping_from_row,
        )
        .await
    }

    async fn all_heartbeat_pings(&self) -> Result<Vec<Loaded<HeartbeatPing>>, StorageError> {
        self.loaded(
            sql::ALL_HEARTBEAT_PINGS,
            vec![MAX_MONITORING_ROWS.into()],
            heartbeat_ping_from_row,
        )
        .await
    }
}

fn mesh_statement(write: &MeshWrite) -> Statement {
    match write {
        MeshWrite::InsertMember(r) => statement(sql::INSERT_MESH_MEMBER, mesh_member_params(r)),
        MeshWrite::InsertCertificate(r) => {
            statement(sql::INSERT_MESH_CERTIFICATE, mesh_certificate_params(r))
        }
        MeshWrite::InsertRevocation(r) => {
            statement(sql::INSERT_MESH_REVOCATION, mesh_revocation_params(r))
        }
        MeshWrite::PutCrl(r) => statement(sql::UPSERT_MESH_CRL, mesh_crl_params(r)),
        MeshWrite::InsertEnrollment(r) => {
            statement(sql::INSERT_MESH_ENROLLMENT, mesh_enrollment_params(r))
        }
        MeshWrite::InsertEnrollmentUse(r) => statement(
            sql::INSERT_MESH_ENROLLMENT_USE,
            mesh_enrollment_use_params(r),
        ),
        MeshWrite::PutEndpoints(r) => {
            statement(sql::UPSERT_MESH_ENDPOINTS, mesh_endpoint_params(r))
        }
    }
}

#[async_trait]
impl MeshRegistry for CorrosionStore {
    async fn apply_mesh(&self, writes: &[MeshWrite]) -> Result<WriteReceipt, StorageError> {
        validate_mesh_batch(writes)?;
        if writes.is_empty() {
            return Ok(WriteReceipt::default());
        }
        let statements: Vec<Statement> = writes.iter().map(mesh_statement).collect();
        self.write(&statements).await.map(receipt)
    }

    async fn mesh_members(&self) -> Result<Vec<Loaded<MemberRecord>>, StorageError> {
        self.loaded(
            sql::MESH_MEMBERS,
            vec![MAX_MESH_ROWS.into()],
            mesh_member_from_row,
        )
        .await
    }

    async fn mesh_certificates(
        &self,
        node: NodeId,
    ) -> Result<Vec<Loaded<CertificateRecord>>, StorageError> {
        self.loaded(
            sql::MESH_CERTIFICATES_FOR,
            vec![node.to_string().into(), MAX_MESH_ROWS.into()],
            mesh_certificate_from_row,
        )
        .await
    }

    async fn mesh_revoked_certificates(
        &self,
    ) -> Result<Vec<Loaded<CertificateRecord>>, StorageError> {
        self.loaded(
            sql::MESH_REVOKED_CERTIFICATES,
            vec![MAX_MESH_ROWS.into()],
            mesh_certificate_from_row,
        )
        .await
    }

    async fn mesh_revocations(&self) -> Result<Vec<Loaded<RevocationRecord>>, StorageError> {
        self.loaded(
            sql::MESH_REVOCATIONS,
            vec![MAX_MESH_ROWS.into()],
            mesh_revocation_from_row,
        )
        .await
    }

    async fn mesh_crls(&self) -> Result<Vec<Loaded<CrlRecord>>, StorageError> {
        self.loaded(
            sql::MESH_CRLS,
            vec![MAX_MESH_ROWS.into()],
            mesh_crl_from_row,
        )
        .await
    }

    async fn mesh_enrollment(
        &self,
        id: uuid::Uuid,
    ) -> Result<Option<Loaded<EnrollmentRecord>>, StorageError> {
        self.one(
            sql::GET_MESH_ENROLLMENT,
            id.to_string(),
            mesh_enrollment_from_row,
        )
        .await
    }

    async fn mesh_enrollment_use(
        &self,
        id: uuid::Uuid,
    ) -> Result<Option<Loaded<EnrollmentUse>>, StorageError> {
        self.one(
            sql::GET_MESH_ENROLLMENT_USE,
            id.to_string(),
            mesh_enrollment_use_from_row,
        )
        .await
    }

    async fn mesh_endpoints(&self) -> Result<Vec<Loaded<EndpointRecord>>, StorageError> {
        self.loaded(
            sql::MESH_ENDPOINTS,
            vec![MAX_MESH_ROWS.into()],
            mesh_endpoint_from_row,
        )
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use corrosion_client::{Phase, UnavailableReason};

    #[test]
    fn error_mapping() {
        let unknown = ClientError::Timeout {
            phase: Phase::Request,
        };
        assert!(matches!(
            map_error(unknown.clone(), true),
            StorageError::AmbiguousWrite(_)
        ));
        assert!(matches!(
            map_error(unknown, false),
            StorageError::Unavailable(_)
        ));
        let refused = ClientError::Unavailable(UnavailableReason::Unreachable);
        assert!(
            matches!(
                map_error(refused.clone(), true),
                StorageError::Unavailable(_)
            ),
            "never sent"
        );
        assert!(matches!(
            map_error(refused, false),
            StorageError::Unavailable(_)
        ));
        assert!(
            matches!(
                map_error(ClientError::Unavailable(UnavailableReason::Db), true),
                StorageError::Unavailable(_)
            ),
            "rolled back"
        );
        assert!(matches!(
            map_error(ClientError::Transport("reset".into()), true),
            StorageError::AmbiguousWrite(_)
        ));
        assert!(matches!(
            map_error(ClientError::AmbiguousWrite("t".into()), true),
            StorageError::AmbiguousWrite(_)
        ));
        assert!(matches!(
            map_error(ClientError::SchemaIncompatible("x".into()), true),
            StorageError::SchemaIncompatible(_)
        ));
        let failed = ClientError::TransactionFailed {
            constraint: true,
            message: "x".into(),
        };
        assert!(matches!(map_error(failed, true), StorageError::Rejected(_)));
        assert!(matches!(
            map_error(ClientError::InvalidStatement("x".into()), false),
            StorageError::Rejected(_)
        ));
        assert!(matches!(
            map_error(ClientError::Unauthorized, false),
            StorageError::Unavailable(_)
        ));
        assert!(matches!(
            map_error(ClientError::Protocol("x".into()), false),
            StorageError::Internal(_)
        ));
        assert!(matches!(
            map_error(ClientError::Protocol("x".into()), true),
            StorageError::AmbiguousWrite(_)
        ));
    }
}
