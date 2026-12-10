//! Every SQL statement the application sends to Corrosion: static, reviewed, parameterized
//! (spec §6). Linted by `tests/sql_lint.rs`: guard-safe, no `SELECT *`, no `REPLACE`, no
//! `RETURNING`, no relative updates, lowercase identifiers, valid against the schema.

macro_rules! revision_columns {
    () => {
        "revision_id, monitor_id, parent_revision_id, clock_ms, kind, spec_version, spec_json, spec_hash, name, monitor_type, enabled, author_node_id, author_principal, op_id, created_at_ms"
    };
}

macro_rules! node_columns {
    () => {
        "node_id, name, region, deployment_id, app_version, schema_version, corrosion_actor_id, roles_json, capabilities_json, capacity, labels_json, geo_lat, geo_lon, registered_at_ms, updated_at_ms"
    };
}

macro_rules! heartbeat_columns {
    () => {
        "node_id, boot_id, seq, sent_at_ms, state, ready"
    };
}

pub const REVISION_COLUMNS: &str = revision_columns!();
pub const NODE_COLUMNS: &str = node_columns!();
pub const HEARTBEAT_COLUMNS: &str = heartbeat_columns!();
pub const MONITOR_COLUMNS: &str = "monitor_id, created_at_ms, created_by_node, created_op_id";

pub const INSERT_MONITOR: &str = "INSERT INTO monitors (monitor_id, created_at_ms, created_by_node, created_op_id) VALUES (?, ?, ?, ?) ON CONFLICT(monitor_id) DO NOTHING";
pub const GET_MONITOR: &str = "SELECT monitor_id, created_at_ms, created_by_node, created_op_id FROM monitors WHERE monitor_id = ?";
pub const MONITORS_FOR_IDS: &str = "SELECT monitor_id, created_at_ms, created_by_node, created_op_id FROM monitors WHERE monitor_id IN (SELECT value FROM json_each(?))";
/// Keyset page of identity rows by raw key text: pass `''` for the first page. Rows whose key
/// is not text cannot be paged by text and are left out.
pub const LIST_MONITORS: &str = "SELECT monitor_id, created_at_ms, created_by_node, created_op_id FROM monitors WHERE monitor_id > ? AND typeof(monitor_id) = 'text' ORDER BY monitor_id LIMIT ?";
pub const COUNT_MONITORS: &str = "SELECT count(*) AS n FROM monitors";

pub const INSERT_REVISION: &str = concat!(
    "INSERT INTO monitor_revisions (",
    revision_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(revision_id) DO NOTHING"
);
pub const GET_REVISION: &str = concat!(
    "SELECT ",
    revision_columns!(),
    " FROM monitor_revisions WHERE revision_id = ?"
);
pub const FIND_REVISIONS_BY_OP: &str = concat!(
    "SELECT ",
    revision_columns!(),
    " FROM monitor_revisions WHERE op_id = ?"
);
/// One JSON-array text parameter of monitor ids.
pub const REVISIONS_FOR_MONITORS: &str = concat!(
    "SELECT ",
    revision_columns!(),
    " FROM monitor_revisions WHERE monitor_id IN (SELECT value FROM json_each(?))"
);
/// Params: monitor_id, cursor clock, cursor revision_id, limit. Rows whose keys have the wrong
/// type cannot be ordered against the cursor and are left out.
pub const HISTORY: &str = concat!(
    "SELECT ",
    revision_columns!(),
    " FROM monitor_revisions WHERE monitor_id = ? AND typeof(clock_ms) = 'integer' AND typeof(revision_id) = 'text' AND (clock_ms, revision_id) < (?, ?) ORDER BY clock_ms DESC, revision_id DESC LIMIT ?"
);
/// One JSON-array text parameter of revision ids.
pub const DELETE_REVISIONS: &str =
    "DELETE FROM monitor_revisions WHERE revision_id IN (SELECT value FROM json_each(?))";
pub const COUNT_REVISIONS: &str = "SELECT count(*) AS n FROM monitor_revisions";

pub const UPSERT_NODE: &str = concat!(
    "INSERT INTO nodes (",
    node_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(node_id) DO UPDATE SET ",
    "name = excluded.name, region = excluded.region, deployment_id = excluded.deployment_id, ",
    "app_version = excluded.app_version, schema_version = excluded.schema_version, ",
    "corrosion_actor_id = excluded.corrosion_actor_id, roles_json = excluded.roles_json, ",
    "capabilities_json = excluded.capabilities_json, capacity = excluded.capacity, labels_json = excluded.labels_json, ",
    "geo_lat = excluded.geo_lat, geo_lon = excluded.geo_lon, registered_at_ms = excluded.registered_at_ms, ",
    "updated_at_ms = excluded.updated_at_ms"
);
/// Guarded: `seq` only grows. A node derives it from its wall clock (`max(now_ms, last + 1)`),
/// so it keeps growing across restarts and after the local database is wiped, and neither a
/// late write from an earlier boot nor a row merged from a previous actor can freeze or
/// regress it (cr-sqlite merges per column and per actor).
pub const UPSERT_HEARTBEAT: &str = concat!(
    "INSERT INTO node_heartbeats (",
    heartbeat_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(node_id) DO UPDATE SET ",
    "boot_id = excluded.boot_id, seq = excluded.seq, sent_at_ms = excluded.sent_at_ms, state = excluded.state, ready = excluded.ready ",
    "WHERE excluded.seq > node_heartbeats.seq"
);
pub const LIST_NODES: &str = concat!("SELECT ", node_columns!(), " FROM nodes ORDER BY node_id");
pub const GET_NODE: &str = concat!("SELECT ", node_columns!(), " FROM nodes WHERE node_id = ?");
pub const LIST_HEARTBEATS: &str = concat!(
    "SELECT ",
    heartbeat_columns!(),
    " FROM node_heartbeats ORDER BY node_id"
);
pub const COUNT_NODES: &str = "SELECT count(*) AS n FROM nodes";

macro_rules! user_columns {
    () => {
        "user_id, username, created_at_ms, created_by_node, created_by_principal, created_op_id"
    };
}

macro_rules! user_event_columns {
    () => {
        "event_id, user_id, clock_ms, kind, value, author_node, author_principal, created_at_ms"
    };
}

macro_rules! credential_columns {
    () => {
        "credential_id, user_id, kind, name, secret_hash, scopes, created_at_ms, expires_at_ms, created_by_node, created_by_principal"
    };
}

/// A credential as read: its row joined with its mark (schema 8). An unmarked row reads
/// `revoked_at_ms` NULL and `retires_credential_id` `''`.
macro_rules! credential_read {
    () => {
        "SELECT c.credential_id AS credential_id, c.user_id AS user_id, c.kind AS kind, c.name AS name, c.secret_hash AS secret_hash, c.scopes AS scopes, c.created_at_ms AS created_at_ms, c.expires_at_ms AS expires_at_ms, c.created_by_node AS created_by_node, c.created_by_principal AS created_by_principal, m.revoked_at_ms AS revoked_at_ms, COALESCE(m.retires_credential_id, '') AS retires_credential_id FROM credentials c LEFT JOIN credential_marks m ON m.credential_id = c.credential_id"
    };
}

macro_rules! passkey_columns {
    () => {
        "passkey_id, user_id, credential_id, name, passkey_json, created_at_ms, created_by_node"
    };
}

macro_rules! audit_columns {
    () => {
        "event_id, occurred_at_ms, node_id, actor, action_name, target_kind, target_id, details, request_id"
    };
}

pub const INSERT_USER: &str = concat!(
    "INSERT INTO users (",
    user_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(user_id) DO NOTHING"
);
/// Deletion erases the username; every writer writes the same value, so replicas converge.
pub const UPDATE_SCRUB_USER: &str = "UPDATE users SET username = '' WHERE user_id = ?";
pub const GET_USER: &str = concat!("SELECT ", user_columns!(), " FROM users WHERE user_id = ?");
pub const USERS_BY_USERNAME: &str =
    concat!("SELECT ", user_columns!(), " FROM users WHERE username = ?");
/// Keyset page by raw key text: pass `''` for the first page.
pub const LIST_USERS: &str = concat!(
    "SELECT ",
    user_columns!(),
    " FROM users WHERE user_id > ? AND typeof(user_id) = 'text' ORDER BY user_id LIMIT ?"
);
/// One JSON-array text parameter of user ids.
pub const USERS_BY_IDS: &str = concat!(
    "SELECT ",
    user_columns!(),
    " FROM users WHERE user_id IN (SELECT value FROM json_each(?))"
);
pub const COUNT_USERS: &str = "SELECT count(*) AS n FROM users";

pub const INSERT_USER_EVENT: &str = concat!(
    "INSERT INTO user_events (",
    user_event_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(event_id) DO NOTHING"
);
pub const DELETE_USER_EVENT: &str = "DELETE FROM user_events WHERE event_id = ?";
/// One JSON-array text parameter of user ids.
pub const USER_EVENTS_FOR: &str = concat!(
    "SELECT ",
    user_event_columns!(),
    " FROM user_events WHERE user_id IN (SELECT value FROM json_each(?)) ORDER BY user_id, clock_ms, event_id"
);

pub const INSERT_CREDENTIAL: &str = concat!(
    "INSERT INTO credentials (",
    credential_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(credential_id) DO NOTHING"
);
/// Never deletes a bootstrap row, even one a racing write stored after the store's check.
pub const DELETE_CREDENTIAL: &str =
    "DELETE FROM credentials WHERE credential_id = ? AND kind <> 'bootstrap'";
/// Params: credential_id, retires_credential_id. A setup enrollment's mark, written with it.
pub const INSERT_CREDENTIAL_MARK: &str = "INSERT INTO credential_marks (credential_id, retires_credential_id) VALUES (?, ?) ON CONFLICT(credential_id) DO NOTHING";
/// Params: credential_id, revoked_at_ms. Marks a bootstrap credential revoked: on one node a
/// later revoke keeps the first timestamp; concurrent revokes on two nodes converge on the
/// larger. The tombstone is this mark row. It may be written before the credential arrives.
pub const REVOKE_CREDENTIAL: &str = "INSERT INTO credential_marks (credential_id, revoked_at_ms) VALUES (?, ?) ON CONFLICT(credential_id) DO UPDATE SET revoked_at_ms = excluded.revoked_at_ms WHERE credential_marks.revoked_at_ms IS NULL";
/// An enrollment's mark row goes with it; a mark row that records a revocation is never deleted.
pub const DELETE_CREDENTIAL_MARK: &str =
    "DELETE FROM credential_marks WHERE credential_id = ? AND revoked_at_ms IS NULL";
/// One JSON-array text parameter of credential ids; the stored kind of each.
pub const CREDENTIAL_KINDS: &str = "SELECT credential_id, kind FROM credentials WHERE credential_id IN (SELECT value FROM json_each(?)) ORDER BY credential_id";
pub const GET_CREDENTIAL: &str = concat!(credential_read!(), " WHERE c.credential_id = ?");
/// One JSON-array text parameter of credential ids.
pub const CREDENTIALS_BY_IDS: &str = concat!(
    credential_read!(),
    " WHERE c.credential_id IN (SELECT value FROM json_each(?))"
);
pub const CREDENTIALS_FOR_USER: &str = concat!(
    credential_read!(),
    " WHERE c.user_id = ? AND c.kind = ? ORDER BY c.credential_id"
);
/// Params: kind, cursor (raw id text, `''` for the first page), limit.
pub const LIST_CREDENTIALS: &str = concat!(
    credential_read!(),
    " WHERE c.kind = ? AND c.credential_id > ? AND typeof(c.credential_id) = 'text' ORDER BY c.credential_id LIMIT ?"
);
/// Bootstrap rows never set an expiry; the kind is excluded as well, so compaction can never
/// delete one.
pub const EXPIRED_CREDENTIALS: &str = "SELECT credential_id FROM credentials WHERE expires_at_ms IS NOT NULL AND expires_at_ms < ? AND kind <> 'bootstrap' ORDER BY expires_at_ms, credential_id LIMIT ?";

pub const INSERT_PASSKEY: &str = concat!(
    "INSERT INTO passkeys (",
    passkey_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(passkey_id) DO NOTHING"
);
pub const DELETE_PASSKEY: &str = "DELETE FROM passkeys WHERE passkey_id = ?";
pub const GET_PASSKEY: &str = concat!(
    "SELECT ",
    passkey_columns!(),
    " FROM passkeys WHERE passkey_id = ?"
);
/// One JSON-array text parameter of passkey ids.
pub const PASSKEYS_BY_IDS: &str = concat!(
    "SELECT ",
    passkey_columns!(),
    " FROM passkeys WHERE passkey_id IN (SELECT value FROM json_each(?))"
);
pub const PASSKEYS_FOR_USER: &str = concat!(
    "SELECT ",
    passkey_columns!(),
    " FROM passkeys WHERE user_id = ? ORDER BY passkey_id"
);
pub const PASSKEYS_BY_CREDENTIAL: &str = concat!(
    "SELECT ",
    passkey_columns!(),
    " FROM passkeys WHERE credential_id = ?"
);
/// 1 when any passkey row exists, else 0 (stops at the first row).
pub const ANY_PASSKEY: &str = "SELECT count(*) AS n FROM (SELECT 1 FROM passkeys LIMIT 1)";

pub const INSERT_AUDIT: &str = concat!(
    "INSERT INTO audit_events (",
    audit_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(event_id) DO NOTHING"
);
pub const DELETE_AUDIT: &str = "DELETE FROM audit_events WHERE event_id = ?";
/// Params: cursor time, cursor id, limit; newest first.
pub const LIST_AUDIT: &str = concat!(
    "SELECT ",
    audit_columns!(),
    " FROM audit_events WHERE typeof(occurred_at_ms) = 'integer' AND typeof(event_id) = 'text' AND (occurred_at_ms, event_id) < (?, ?) ORDER BY occurred_at_ms DESC, event_id DESC LIMIT ?"
);
pub const AUDIT_BEFORE: &str = "SELECT event_id FROM audit_events WHERE occurred_at_ms < ? ORDER BY occurred_at_ms, event_id LIMIT ?";

pub const PING: &str = "SELECT 1 AS ok";
pub const TABLE_COLUMNS: &str = "SELECT name FROM pragma_table_info(?)";

// ---- The mesh registry (ADR-0017) ----

macro_rules! mesh_member_columns {
    () => {
        "node_id, cluster_id, name, role, enrollment_id, enrolled_at_ms, enrolled_by"
    };
}

macro_rules! mesh_certificate_columns {
    () => {
        "serial, node_id, generation, not_before_ms, not_after_ms, issued_by"
    };
}

macro_rules! mesh_revocation_columns {
    () => {
        "node_id, revoked_at_ms, revoked_by, reason"
    };
}

macro_rules! mesh_crl_columns {
    () => {
        "authority_id, crl_number, crl_pem, revoked_count, issued_at_ms"
    };
}

macro_rules! mesh_enrollment_columns {
    () => {
        "enrollment_id, token_hash, name, role, node_id, expires_at_ms, created_at_ms, created_by"
    };
}

macro_rules! mesh_enrollment_use_columns {
    () => {
        "enrollment_id, node_id, used_at_ms, used_by"
    };
}

macro_rules! mesh_endpoint_columns {
    () => {
        "node_id, endpoints_json, region, zone, updated_at_ms"
    };
}

pub const INSERT_MESH_MEMBER: &str = concat!(
    "INSERT INTO mesh_members (",
    mesh_member_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(node_id) DO NOTHING"
);
pub const MESH_MEMBERS: &str = concat!(
    "SELECT ",
    mesh_member_columns!(),
    " FROM mesh_members ORDER BY node_id LIMIT ?"
);
pub const INSERT_MESH_CERTIFICATE: &str = concat!(
    "INSERT INTO mesh_certificates (",
    mesh_certificate_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(serial) DO NOTHING"
);
pub const MESH_CERTIFICATES_FOR: &str = concat!(
    "SELECT ",
    mesh_certificate_columns!(),
    " FROM mesh_certificates WHERE node_id = ? ORDER BY generation, serial LIMIT ?"
);
pub const MESH_REVOKED_CERTIFICATES: &str = concat!(
    "SELECT ",
    mesh_certificate_columns!(),
    " FROM mesh_certificates WHERE node_id IN (SELECT node_id FROM mesh_revocations) ORDER BY serial LIMIT ?"
);
pub const INSERT_MESH_REVOCATION: &str = concat!(
    "INSERT INTO mesh_revocations (",
    mesh_revocation_columns!(),
    ") VALUES (?, ?, ?, ?) ON CONFLICT(node_id) DO NOTHING"
);
pub const MESH_REVOCATIONS: &str = concat!(
    "SELECT ",
    mesh_revocation_columns!(),
    " FROM mesh_revocations ORDER BY node_id LIMIT ?"
);
/// The authority's own row, replaced by its every write. Readers order lists by the number
/// signed inside them, never by `crl_number`, so a forged row cannot pin anyone to it.
pub const UPSERT_MESH_CRL: &str = concat!(
    "INSERT INTO mesh_crls (",
    mesh_crl_columns!(),
    ") VALUES (?, ?, ?, ?, ?) ON CONFLICT(authority_id) DO UPDATE SET ",
    "crl_number = excluded.crl_number, crl_pem = excluded.crl_pem, ",
    "revoked_count = excluded.revoked_count, issued_at_ms = excluded.issued_at_ms"
);
pub const MESH_CRLS: &str = concat!(
    "SELECT ",
    mesh_crl_columns!(),
    " FROM mesh_crls ORDER BY authority_id LIMIT ?"
);
pub const INSERT_MESH_ENROLLMENT: &str = concat!(
    "INSERT INTO mesh_enrollments (",
    mesh_enrollment_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(enrollment_id) DO NOTHING"
);
pub const GET_MESH_ENROLLMENT: &str = concat!(
    "SELECT ",
    mesh_enrollment_columns!(),
    " FROM mesh_enrollments WHERE enrollment_id = ?"
);
pub const INSERT_MESH_ENROLLMENT_USE: &str = concat!(
    "INSERT INTO mesh_enrollment_uses (",
    mesh_enrollment_use_columns!(),
    ") VALUES (?, ?, ?, ?) ON CONFLICT(enrollment_id) DO NOTHING"
);
pub const GET_MESH_ENROLLMENT_USE: &str = concat!(
    "SELECT ",
    mesh_enrollment_use_columns!(),
    " FROM mesh_enrollment_uses WHERE enrollment_id = ?"
);
/// The node's own row; only a newer document replaces it.
pub const UPSERT_MESH_ENDPOINTS: &str = concat!(
    "INSERT INTO mesh_endpoints (",
    mesh_endpoint_columns!(),
    ") VALUES (?, ?, ?, ?, ?) ON CONFLICT(node_id) DO UPDATE SET ",
    "endpoints_json = excluded.endpoints_json, region = excluded.region, ",
    "zone = excluded.zone, updated_at_ms = excluded.updated_at_ms ",
    "WHERE excluded.updated_at_ms > mesh_endpoints.updated_at_ms"
);
pub const MESH_ENDPOINTS: &str = concat!(
    "SELECT ",
    mesh_endpoint_columns!(),
    " FROM mesh_endpoints ORDER BY node_id LIMIT ?"
);

macro_rules! probe_state_columns {
    () => {
        "state_id, monitor_id, node_id, region, revision_id, verdict, observed_at_ms, \
         consecutive, latency_ms, message, fingerprint, window_start_ms, failures, successes, \
         errors, target"
    };
}

/// The columns of `probe_states` before schema 6 (no streak).
macro_rules! probe_verdict_columns {
    () => {
        "state_id, monitor_id, node_id, region, revision_id, verdict, observed_at_ms, \
         consecutive, latency_ms, message, fingerprint"
    };
}

/// The probe node's own row, replaced by its every write (one-runner monitors).
pub const UPSERT_PROBE_STATE: &str = concat!(
    "INSERT INTO probe_states (",
    probe_state_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(state_id) DO UPDATE SET ",
    "monitor_id = excluded.monitor_id, node_id = excluded.node_id, region = excluded.region, ",
    "revision_id = excluded.revision_id, verdict = excluded.verdict, ",
    "observed_at_ms = excluded.observed_at_ms, consecutive = excluded.consecutive, ",
    "latency_ms = excluded.latency_ms, message = excluded.message, ",
    "fingerprint = excluded.fingerprint, window_start_ms = excluded.window_start_ms, ",
    "failures = excluded.failures, successes = excluded.successes, errors = excluded.errors, ",
    "target = excluded.target"
);
/// The same row, written only in its pre-schema 6 columns (multi-runner monitors): a node on
/// schema 5 can apply the change (upstream #620). The streak columns keep their values.
pub const UPSERT_PROBE_VERDICT: &str = concat!(
    "INSERT INTO probe_states (",
    probe_verdict_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(state_id) DO UPDATE SET ",
    "monitor_id = excluded.monitor_id, node_id = excluded.node_id, region = excluded.region, ",
    "revision_id = excluded.revision_id, verdict = excluded.verdict, ",
    "observed_at_ms = excluded.observed_at_ms, consecutive = excluded.consecutive, ",
    "latency_ms = excluded.latency_ms, message = excluded.message, ",
    "fingerprint = excluded.fingerprint"
);
/// Creates a probe row, withdrawn, before its first verdict put (run in a transaction of its
/// own): cr-sqlite records every column of an inserted row, the schema 6 ones included, while
/// an update records only the columns it changes. Nothing when the row exists.
pub const INSERT_PROBE_STATE_WITHDRAWN: &str = "INSERT INTO probe_states (state_id, verdict) \
     VALUES (?, 'withdrawn') ON CONFLICT(state_id) DO NOTHING";
/// An absolute update of the row's single writer; the row is never deleted (Corrosion #596).
pub const UPDATE_PROBE_STATE_WITHDRAWN: &str =
    "UPDATE probe_states SET verdict = 'withdrawn', observed_at_ms = ? WHERE state_id = ?";
pub const PROBE_STATES_FOR: &str = concat!(
    "SELECT ",
    probe_state_columns!(),
    " FROM probe_states WHERE monitor_id = ? AND verdict != 'withdrawn' ORDER BY node_id LIMIT ?"
);
pub const ALL_PROBE_STATES: &str = concat!(
    "SELECT ",
    probe_state_columns!(),
    " FROM probe_states WHERE verdict != 'withdrawn' ORDER BY monitor_id, node_id LIMIT ?"
);

macro_rules! heartbeat_token_columns {
    () => {
        "token_hash, monitor_id, issued_by, issued_at_ms"
    };
}

pub const INSERT_HEARTBEAT_TOKEN: &str = concat!(
    "INSERT INTO heartbeat_tokens (",
    heartbeat_token_columns!(),
    ") VALUES (?, ?, ?, ?) ON CONFLICT(token_hash) DO NOTHING"
);
pub const HEARTBEAT_TOKEN: &str = concat!(
    "SELECT ",
    heartbeat_token_columns!(),
    " FROM heartbeat_tokens WHERE token_hash = ?"
);
pub const HEARTBEAT_TOKENS_FOR: &str = concat!(
    "SELECT ",
    heartbeat_token_columns!(),
    " FROM heartbeat_tokens WHERE monitor_id = ? ORDER BY token_hash LIMIT ?"
);

macro_rules! heartbeat_ping_columns {
    () => {
        "ping_id, monitor_id, node_id, last_ping_at_ms"
    };
}

/// The receiving node's own row; only a newer ping replaces it.
pub const UPSERT_HEARTBEAT_PING: &str = concat!(
    "INSERT INTO heartbeat_pings (",
    heartbeat_ping_columns!(),
    ") VALUES (?, ?, ?, ?) ON CONFLICT(ping_id) DO UPDATE SET ",
    "last_ping_at_ms = excluded.last_ping_at_ms ",
    "WHERE excluded.last_ping_at_ms > heartbeat_pings.last_ping_at_ms"
);
pub const HEARTBEAT_PINGS_FOR: &str = concat!(
    "SELECT ",
    heartbeat_ping_columns!(),
    " FROM heartbeat_pings WHERE monitor_id = ? ORDER BY node_id LIMIT ?"
);
pub const ALL_HEARTBEAT_PINGS: &str = concat!(
    "SELECT ",
    heartbeat_ping_columns!(),
    " FROM heartbeat_pings ORDER BY monitor_id, node_id LIMIT ?"
);

// ---- Incidents, config documents, notifications (schema 5) ----

macro_rules! incident_columns {
    () => {
        "incident_id, kind, monitor_id, opened_at_ms, created_by_node, created_by_principal, created_op_id"
    };
}

macro_rules! incident_event_columns {
    () => {
        "event_id, incident_id, clock_ms, kind, value, author_node, author_principal, created_at_ms"
    };
}

macro_rules! config_doc_columns {
    () => {
        "doc_id, doc_type, created_at_ms, created_by_node, created_by_principal, created_op_id"
    };
}

macro_rules! config_doc_event_columns {
    () => {
        "event_id, doc_id, clock_ms, kind, value, author_node, author_principal, created_at_ms"
    };
}

macro_rules! notification_columns {
    () => {
        "notification_id, channel_id, source_kind, incident_id, event_id, request_id, notify_on, monitor_ids, created_at_ms, created_by_node, payload, announcement_id"
    };
}

/// The outbox columns every read selects and every write sets, in order (schema 7).
pub const NOTIFICATION_COLUMNS: &str = notification_columns!();

macro_rules! attempt_columns {
    () => {
        "attempt_id, notification_id, node_id, at_ms, outcome, detail, retry_after_ms"
    };
}

macro_rules! node_notifier_columns {
    () => {
        "node_id, refs, email, updated_at_ms"
    };
}

pub const INSERT_INCIDENT: &str = concat!(
    "INSERT INTO incidents (",
    incident_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(incident_id) DO NOTHING"
);
pub const GET_INCIDENT: &str = concat!(
    "SELECT ",
    incident_columns!(),
    " FROM incidents WHERE incident_id = ?"
);
/// Keyset page by raw key text: pass `''` for the first page.
pub const LIST_INCIDENTS: &str = concat!(
    "SELECT ",
    incident_columns!(),
    " FROM incidents WHERE incident_id > ? AND typeof(incident_id) = 'text' ORDER BY incident_id LIMIT ?"
);

pub const INSERT_INCIDENT_EVENT: &str = concat!(
    "INSERT INTO incident_events (",
    incident_event_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(event_id) DO NOTHING"
);
/// One JSON-array text parameter of incident ids.
pub const INCIDENT_EVENTS_FOR: &str = concat!(
    "SELECT ",
    incident_event_columns!(),
    " FROM incident_events WHERE incident_id IN (SELECT value FROM json_each(?)) ORDER BY incident_id, clock_ms, event_id"
);
/// Events strictly after a `(created_at_ms, event_id)` cursor. Params: created_at_ms,
/// created_at_ms, event_id, limit (`i64::MIN` and `''` stand for the start).
pub const INCIDENT_EVENTS_SINCE: &str = concat!(
    "SELECT ",
    incident_event_columns!(),
    " FROM incident_events WHERE created_at_ms > ? OR (created_at_ms = ? AND event_id > ?) ORDER BY created_at_ms, event_id LIMIT ?"
);

pub const INSERT_CONFIG_DOC: &str = concat!(
    "INSERT INTO config_docs (",
    config_doc_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(doc_id) DO NOTHING"
);
/// Params: doc_type, limit.
pub const CONFIG_DOCS_BY_TYPE: &str = concat!(
    "SELECT ",
    config_doc_columns!(),
    " FROM config_docs WHERE doc_type = ? ORDER BY doc_id LIMIT ?"
);

pub const INSERT_CONFIG_DOC_EVENT: &str = concat!(
    "INSERT INTO config_doc_events (",
    config_doc_event_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(event_id) DO NOTHING"
);
/// One JSON-array text parameter of document ids.
pub const CONFIG_DOC_EVENTS_FOR: &str = concat!(
    "SELECT ",
    config_doc_event_columns!(),
    " FROM config_doc_events WHERE doc_id IN (SELECT value FROM json_each(?)) ORDER BY doc_id, clock_ms, event_id"
);

/// A document with its head (`DocHead`): the identity's columns, `deleted` (1 when any event
/// is a deletion), and the winning `set` as `head_*` columns (NULL when there is none). The
/// head is the `set` with the greatest `(clock_ms, event_id)`, picked by a correlated
/// subquery on `config_doc_events_by_doc`, so a read is O(documents) rows whatever the
/// documents' histories. Every value is parsed and checked on read, as for the other tables.
macro_rules! config_doc_head_select {
    () => {
        concat!(
            "SELECT d.doc_id AS doc_id, d.doc_type AS doc_type, d.created_at_ms AS created_at_ms, ",
            "d.created_by_node AS created_by_node, d.created_by_principal AS created_by_principal, ",
            "d.created_op_id AS created_op_id, ",
            "EXISTS (SELECT 1 FROM config_doc_events x WHERE x.doc_id = d.doc_id AND x.kind = 'deleted') AS deleted, ",
            "e.event_id AS head_event_id, e.clock_ms AS head_clock_ms, e.kind AS head_kind, ",
            "e.value AS head_value, e.author_node AS head_author_node, ",
            "e.author_principal AS head_author_principal, e.created_at_ms AS head_created_at_ms ",
            "FROM config_docs d LEFT JOIN config_doc_events e ON e.event_id = (",
            "SELECT s.event_id FROM config_doc_events s WHERE s.doc_id = d.doc_id AND s.kind = 'set' ",
            "ORDER BY s.clock_ms DESC, s.event_id DESC LIMIT 1)"
        )
    };
}

/// Every document of one type with its head. Params: doc_type, limit.
pub const CONFIG_DOC_HEADS: &str = concat!(
    config_doc_head_select!(),
    " WHERE d.doc_type = ? ORDER BY d.doc_id LIMIT ?"
);
/// One document of one type with its head; another type's id finds nothing. Params: doc_type,
/// doc_id.
pub const CONFIG_DOC_HEAD: &str = concat!(
    config_doc_head_select!(),
    " WHERE d.doc_type = ? AND d.doc_id = ?"
);
/// Identity rows of one type, and the events of those documents. Params: doc_type, doc_type.
pub const CONFIG_DOC_COUNTS: &str = concat!(
    "SELECT (SELECT count(*) FROM config_docs WHERE doc_type = ?) AS docs, ",
    "(SELECT count(*) FROM config_doc_events WHERE doc_id IN ",
    "(SELECT doc_id FROM config_docs WHERE doc_type = ?)) AS events"
);

pub const INSERT_NOTIFICATION: &str = concat!(
    "INSERT INTO notification_outbox (",
    notification_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(notification_id) DO NOTHING"
);
pub const GET_NOTIFICATION: &str = concat!(
    "SELECT ",
    notification_columns!(),
    " FROM notification_outbox WHERE notification_id = ?"
);
/// Rows strictly after a `(created_at_ms, notification_id)` cursor. Params: created_at_ms,
/// created_at_ms, notification_id, limit (`i64::MIN` and `''` stand for the start).
pub const NOTIFICATIONS_SINCE: &str = concat!(
    "SELECT ",
    notification_columns!(),
    " FROM notification_outbox WHERE created_at_ms > ? OR (created_at_ms = ? AND notification_id > ?) ORDER BY created_at_ms, notification_id LIMIT ?"
);
/// Newest first, strictly before a `(created_at_ms, notification_id)` position (a row-value
/// comparison: the index is read backwards from the position).
pub const NOTIFICATIONS_BEFORE: &str = concat!(
    "SELECT ",
    notification_columns!(),
    " FROM notification_outbox WHERE (created_at_ms, notification_id) < (?, ?) ORDER BY created_at_ms DESC, notification_id DESC LIMIT ?"
);
/// Newest first, from the newest.
pub const NOTIFICATIONS_NEWEST: &str = concat!(
    "SELECT ",
    notification_columns!(),
    " FROM notification_outbox ORDER BY created_at_ms DESC, notification_id DESC LIMIT ?"
);

pub const INSERT_NOTIFICATION_ATTEMPT: &str = concat!(
    "INSERT INTO notification_attempts (",
    attempt_columns!(),
    ") VALUES (?, ?, ?, ?, ?, ?, ?) ON CONFLICT(attempt_id) DO NOTHING"
);
/// One JSON-array text parameter of notification ids.
pub const NOTIFICATION_ATTEMPTS_FOR: &str = concat!(
    "SELECT ",
    attempt_columns!(),
    " FROM notification_attempts WHERE notification_id IN (SELECT value FROM json_each(?)) ORDER BY notification_id, at_ms, attempt_id"
);

/// The node's own row, replaced by its every write.
pub const UPSERT_NODE_NOTIFIERS: &str = concat!(
    "INSERT INTO node_notifiers (",
    node_notifier_columns!(),
    ") VALUES (?, ?, ?, ?) ON CONFLICT(node_id) DO UPDATE SET ",
    "refs = excluded.refs, email = excluded.email, updated_at_ms = excluded.updated_at_ms"
);
pub const NODE_NOTIFIERS: &str = concat!(
    "SELECT ",
    node_notifier_columns!(),
    " FROM node_notifiers ORDER BY node_id LIMIT ?"
);

/// Every statement, for linting.
pub const ALL: &[(&str, &str)] = &[
    ("INSERT_MONITOR", INSERT_MONITOR),
    ("GET_MONITOR", GET_MONITOR),
    ("MONITORS_FOR_IDS", MONITORS_FOR_IDS),
    ("LIST_MONITORS", LIST_MONITORS),
    ("COUNT_MONITORS", COUNT_MONITORS),
    ("INSERT_REVISION", INSERT_REVISION),
    ("GET_REVISION", GET_REVISION),
    ("FIND_REVISIONS_BY_OP", FIND_REVISIONS_BY_OP),
    ("REVISIONS_FOR_MONITORS", REVISIONS_FOR_MONITORS),
    ("HISTORY", HISTORY),
    ("DELETE_REVISIONS", DELETE_REVISIONS),
    ("COUNT_REVISIONS", COUNT_REVISIONS),
    ("UPSERT_NODE", UPSERT_NODE),
    ("UPSERT_HEARTBEAT", UPSERT_HEARTBEAT),
    ("LIST_NODES", LIST_NODES),
    ("GET_NODE", GET_NODE),
    ("LIST_HEARTBEATS", LIST_HEARTBEATS),
    ("COUNT_NODES", COUNT_NODES),
    ("INSERT_USER", INSERT_USER),
    ("UPDATE_SCRUB_USER", UPDATE_SCRUB_USER),
    ("GET_USER", GET_USER),
    ("USERS_BY_USERNAME", USERS_BY_USERNAME),
    ("USERS_BY_IDS", USERS_BY_IDS),
    ("LIST_USERS", LIST_USERS),
    ("COUNT_USERS", COUNT_USERS),
    ("INSERT_USER_EVENT", INSERT_USER_EVENT),
    ("DELETE_USER_EVENT", DELETE_USER_EVENT),
    ("USER_EVENTS_FOR", USER_EVENTS_FOR),
    ("INSERT_CREDENTIAL", INSERT_CREDENTIAL),
    ("DELETE_CREDENTIAL", DELETE_CREDENTIAL),
    ("INSERT_CREDENTIAL_MARK", INSERT_CREDENTIAL_MARK),
    ("REVOKE_CREDENTIAL", REVOKE_CREDENTIAL),
    ("DELETE_CREDENTIAL_MARK", DELETE_CREDENTIAL_MARK),
    ("CREDENTIAL_KINDS", CREDENTIAL_KINDS),
    ("GET_CREDENTIAL", GET_CREDENTIAL),
    ("CREDENTIALS_BY_IDS", CREDENTIALS_BY_IDS),
    ("CREDENTIALS_FOR_USER", CREDENTIALS_FOR_USER),
    ("LIST_CREDENTIALS", LIST_CREDENTIALS),
    ("EXPIRED_CREDENTIALS", EXPIRED_CREDENTIALS),
    ("INSERT_PASSKEY", INSERT_PASSKEY),
    ("DELETE_PASSKEY", DELETE_PASSKEY),
    ("GET_PASSKEY", GET_PASSKEY),
    ("PASSKEYS_BY_IDS", PASSKEYS_BY_IDS),
    ("PASSKEYS_FOR_USER", PASSKEYS_FOR_USER),
    ("PASSKEYS_BY_CREDENTIAL", PASSKEYS_BY_CREDENTIAL),
    ("ANY_PASSKEY", ANY_PASSKEY),
    ("INSERT_AUDIT", INSERT_AUDIT),
    ("DELETE_AUDIT", DELETE_AUDIT),
    ("LIST_AUDIT", LIST_AUDIT),
    ("AUDIT_BEFORE", AUDIT_BEFORE),
    ("PING", PING),
    ("TABLE_COLUMNS", TABLE_COLUMNS),
    ("INSERT_MESH_MEMBER", INSERT_MESH_MEMBER),
    ("MESH_MEMBERS", MESH_MEMBERS),
    ("INSERT_MESH_CERTIFICATE", INSERT_MESH_CERTIFICATE),
    ("MESH_CERTIFICATES_FOR", MESH_CERTIFICATES_FOR),
    ("MESH_REVOKED_CERTIFICATES", MESH_REVOKED_CERTIFICATES),
    ("INSERT_MESH_REVOCATION", INSERT_MESH_REVOCATION),
    ("MESH_REVOCATIONS", MESH_REVOCATIONS),
    ("UPSERT_MESH_CRL", UPSERT_MESH_CRL),
    ("MESH_CRLS", MESH_CRLS),
    ("INSERT_MESH_ENROLLMENT", INSERT_MESH_ENROLLMENT),
    ("GET_MESH_ENROLLMENT", GET_MESH_ENROLLMENT),
    ("INSERT_MESH_ENROLLMENT_USE", INSERT_MESH_ENROLLMENT_USE),
    ("GET_MESH_ENROLLMENT_USE", GET_MESH_ENROLLMENT_USE),
    ("UPSERT_MESH_ENDPOINTS", UPSERT_MESH_ENDPOINTS),
    ("MESH_ENDPOINTS", MESH_ENDPOINTS),
    ("UPSERT_PROBE_STATE", UPSERT_PROBE_STATE),
    ("UPSERT_PROBE_VERDICT", UPSERT_PROBE_VERDICT),
    ("INSERT_PROBE_STATE_WITHDRAWN", INSERT_PROBE_STATE_WITHDRAWN),
    ("UPDATE_PROBE_STATE_WITHDRAWN", UPDATE_PROBE_STATE_WITHDRAWN),
    ("PROBE_STATES_FOR", PROBE_STATES_FOR),
    ("ALL_PROBE_STATES", ALL_PROBE_STATES),
    ("INSERT_HEARTBEAT_TOKEN", INSERT_HEARTBEAT_TOKEN),
    ("HEARTBEAT_TOKEN", HEARTBEAT_TOKEN),
    ("HEARTBEAT_TOKENS_FOR", HEARTBEAT_TOKENS_FOR),
    ("UPSERT_HEARTBEAT_PING", UPSERT_HEARTBEAT_PING),
    ("HEARTBEAT_PINGS_FOR", HEARTBEAT_PINGS_FOR),
    ("ALL_HEARTBEAT_PINGS", ALL_HEARTBEAT_PINGS),
    ("INSERT_INCIDENT", INSERT_INCIDENT),
    ("GET_INCIDENT", GET_INCIDENT),
    ("LIST_INCIDENTS", LIST_INCIDENTS),
    ("INSERT_INCIDENT_EVENT", INSERT_INCIDENT_EVENT),
    ("INCIDENT_EVENTS_FOR", INCIDENT_EVENTS_FOR),
    ("INCIDENT_EVENTS_SINCE", INCIDENT_EVENTS_SINCE),
    ("INSERT_CONFIG_DOC", INSERT_CONFIG_DOC),
    ("CONFIG_DOCS_BY_TYPE", CONFIG_DOCS_BY_TYPE),
    ("INSERT_CONFIG_DOC_EVENT", INSERT_CONFIG_DOC_EVENT),
    ("CONFIG_DOC_EVENTS_FOR", CONFIG_DOC_EVENTS_FOR),
    ("CONFIG_DOC_HEADS", CONFIG_DOC_HEADS),
    ("CONFIG_DOC_HEAD", CONFIG_DOC_HEAD),
    ("CONFIG_DOC_COUNTS", CONFIG_DOC_COUNTS),
    ("INSERT_NOTIFICATION", INSERT_NOTIFICATION),
    ("GET_NOTIFICATION", GET_NOTIFICATION),
    ("NOTIFICATIONS_SINCE", NOTIFICATIONS_SINCE),
    ("NOTIFICATIONS_BEFORE", NOTIFICATIONS_BEFORE),
    ("NOTIFICATIONS_NEWEST", NOTIFICATIONS_NEWEST),
    ("INSERT_NOTIFICATION_ATTEMPT", INSERT_NOTIFICATION_ATTEMPT),
    ("NOTIFICATION_ATTEMPTS_FOR", NOTIFICATION_ATTEMPTS_FOR),
    ("UPSERT_NODE_NOTIFIERS", UPSERT_NODE_NOTIFIERS),
    ("NODE_NOTIFIERS", NODE_NOTIFIERS),
];
