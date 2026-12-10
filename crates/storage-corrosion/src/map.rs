//! Row ⇄ domain mapping. Every replicated row is re-validated on read (spec §11): a row that
//! fails becomes `Err(InvalidRow)` so callers can skip and count it, never trust it.

use corrosion_client::{Row, SqlValue};
use meshuptime_domain::auth::{
    AuditEvent, CredentialKind, CredentialRecord, PasskeyRecord, Scope, TokenHash, UserChange,
    UserEvent, UserIdentity, Username, validate_audit, validate_credential, validate_passkey,
};
use meshuptime_domain::ids::{
    ActorId, BootId, MonitorId, NodeId, OperationId, PrincipalId, RevisionId,
};
use meshuptime_domain::monitor::{
    Author, HeartbeatPing, HeartbeatToken, MonitorRevision, MonitorSpec, MonitorType, ProbeState,
    RevisionBody, RevisionKind, SPEC_VERSION_CURRENT, canonical_json, required_spec_version,
    spec_hash, validate_heartbeat_ping, validate_heartbeat_token, validate_probe_state,
    validate_spec,
};
use meshuptime_domain::node::{GeoPoint, NodeHeartbeat, NodeRegistration, NodeRole, NodeRunState};
use meshuptime_domain::time::{RevisionClock, TimestampMs};
use meshuptime_storage::{InvalidRow, Loaded, MonitorIdentity, StorageError};
use std::collections::BTreeMap;
use std::fmt::Display;
use std::str::FromStr;

mod alerting;
pub use alerting::*;

fn invalid(table: &'static str, key: &str, reason: impl Into<String>) -> InvalidRow {
    InvalidRow {
        table,
        key: key.to_string(),
        reason: reason.into(),
    }
}

/// Typed column access with the failure turned into an `InvalidRow` reason.
struct Cols<'a> {
    row: &'a Row,
    table: &'static str,
    key: String,
}

impl<'a> Cols<'a> {
    fn new(row: &'a Row, table: &'static str, key_column: &str) -> Self {
        let key = row
            .get::<String>(key_column)
            .unwrap_or_else(|_| "?".to_string());
        Cols { row, table, key }
    }

    fn err(&self, reason: impl Into<String>) -> InvalidRow {
        invalid(self.table, &self.key, reason)
    }

    fn text(&self, c: &str) -> Result<String, InvalidRow> {
        self.row
            .get::<String>(c)
            .map_err(|e| self.err(e.to_string()))
    }

    fn int(&self, c: &str) -> Result<i64, InvalidRow> {
        self.row.get::<i64>(c).map_err(|e| self.err(e.to_string()))
    }

    fn count(&self, c: &str) -> Result<u32, InvalidRow> {
        u32::try_from(self.int(c)?).map_err(|_| self.err(format!("{c} out of range")))
    }

    fn int_opt(&self, c: &str) -> Result<Option<i64>, InvalidRow> {
        self.row
            .get::<Option<i64>>(c)
            .map_err(|e| self.err(e.to_string()))
    }

    fn principal(&self, c: &str) -> Result<PrincipalId, InvalidRow> {
        PrincipalId::new(&self.text(c)?).map_err(|e| self.err(format!("{c}: {e}")))
    }

    fn real_opt(&self, c: &str) -> Result<Option<f64>, InvalidRow> {
        self.row
            .get::<Option<f64>>(c)
            .map_err(|e| self.err(e.to_string()))
    }

    /// An id column: it must hold the id's canonical text (lowercase, hyphenated), because
    /// SQL orders and pages by the raw text and two spellings of one id would otherwise
    /// break keyset order or alias each other.
    fn parse<T: FromStr + Display>(&self, c: &str) -> Result<T, InvalidRow> {
        let s = self.text(c)?;
        self.canonical(c, &s)
    }

    fn parse_opt<T: FromStr + Display>(&self, c: &str) -> Result<Option<T>, InvalidRow> {
        let s = self.text(c)?;
        if s.is_empty() {
            Ok(None)
        } else {
            self.canonical(c, &s).map(Some)
        }
    }

    fn canonical<T: FromStr + Display>(&self, c: &str, s: &str) -> Result<T, InvalidRow> {
        match s.parse::<T>() {
            Ok(v) if v.to_string() == s => Ok(v),
            Ok(_) => Err(self.err(format!("{c}: {s:?} is not in canonical form"))),
            Err(_) => Err(self.err(format!("{c}: cannot parse {s:?}"))),
        }
    }
}

pub fn identity_from_row(row: &Row) -> Loaded<MonitorIdentity> {
    let c = Cols::new(row, "monitors", "monitor_id");
    let created_op = c.text("created_op_id")?;
    Ok(MonitorIdentity {
        monitor_id: c.parse("monitor_id")?,
        created_at: TimestampMs(c.int("created_at_ms")?),
        created_by: c.parse("created_by_node")?,
        created_op: if created_op.is_empty() {
            None
        } else {
            Some(OperationId::parse(&created_op).map_err(|e| c.err(e.to_string()))?)
        },
    })
}

pub fn identity_params(identity: &MonitorIdentity) -> Vec<SqlValue> {
    vec![
        identity.monitor_id.to_string().into(),
        identity.created_at.0.into(),
        identity.created_by.to_string().into(),
        identity
            .created_op
            .as_ref()
            .map_or_else(String::new, |o| o.as_str().to_string())
            .into(),
    ]
}

pub fn revision_from_row(row: &Row) -> Loaded<MonitorRevision> {
    let c = Cols::new(row, "monitor_revisions", "revision_id");
    let revision_id: RevisionId = c.parse("revision_id")?;
    let monitor_id: MonitorId = c.parse("monitor_id")?;
    let parent: Option<RevisionId> = c.parse_opt("parent_revision_id")?;
    let clock = RevisionClock(c.int("clock_ms")?);
    if !clock.is_valid() {
        return Err(c.err(format!("clock_ms {} out of range", clock.0)));
    }
    let kind = RevisionKind::parse(&c.text("kind")?);
    let spec_version =
        u32::try_from(c.int("spec_version")?).map_err(|_| c.err("spec_version out of range"))?;
    let spec_json = c.text("spec_json")?;
    let stored_hash = c.text("spec_hash")?;
    let author = Author {
        node_id: c.parse::<NodeId>("author_node_id")?,
        principal: PrincipalId::new(&c.text("author_principal")?)
            .map_err(|e| c.err(e.to_string()))?,
    };
    let op_id: Option<OperationId> = {
        let s = c.text("op_id")?;
        if s.is_empty() {
            None
        } else {
            Some(OperationId::parse(&s).map_err(|e| c.err(e.to_string()))?)
        }
    };
    let created_at = TimestampMs(c.int("created_at_ms")?);
    // Eligibility to be the head rests only on checks every build runs the same way, frozen
    // with the row format: canonical ids, the clock range, author and op-id syntax, and that
    // the stored hash is sha256(spec_json) for every kind that carries a spec. Whether this
    // build can *use* the spec is decided afterwards and never makes the row ineligible, so
    // builds with different validation rules still agree on the head (ADR-0005).
    let body = if kind == RevisionKind::Delete {
        // A delete carries no spec: it means the same to every build, whatever spec_version.
        RevisionBody::Tombstone
    } else {
        let computed = spec_hash(&spec_json);
        if computed.as_str() != stored_hash {
            return Err(c.err("spec_hash does not match spec_json"));
        }
        if kind == RevisionKind::Unknown || spec_version > SPEC_VERSION_CURRENT {
            RevisionBody::Unsupported {
                spec_version,
                spec_hash: computed,
            }
        } else {
            match serde_json::from_str::<MonitorSpec>(&spec_json) {
                Ok(spec) => match validate_spec(&spec) {
                    Ok(()) => RevisionBody::Spec {
                        spec: Box::new(spec),
                        spec_hash: computed,
                    },
                    Err(violations) => RevisionBody::Unreadable {
                        spec_version,
                        spec_hash: computed,
                        reason: violations
                            .0
                            .iter()
                            .map(|v| format!("{}: {}", v.path, v.message))
                            .collect::<Vec<_>>()
                            .join("; "),
                    },
                },
                Err(e) => RevisionBody::Unreadable {
                    spec_version,
                    spec_hash: computed,
                    reason: format!("spec_json: {e}"),
                },
            }
        }
    };
    Ok(MonitorRevision {
        revision_id,
        monitor_id,
        parent,
        clock,
        kind,
        body,
        author,
        op_id,
        created_at,
    })
}

/// Parameters for `INSERT_REVISION`, in `REVISION_COLUMNS` order.
pub fn revision_params(r: &MonitorRevision) -> Result<Vec<SqlValue>, StorageError> {
    // The oldest layout that represents the spec, so older builds keep reading what they can.
    let spec_version = match &r.body {
        RevisionBody::Spec { spec, .. } => required_spec_version(spec),
        _ => 1,
    };
    let (spec_json, hash, name, monitor_type, enabled) = match &r.body {
        RevisionBody::Spec { spec, spec_hash: h } => {
            let json = canonical_json(spec);
            if spec_hash(&json) != *h {
                return Err(StorageError::Rejected(
                    "revision spec_hash does not match its spec".into(),
                ));
            }
            (
                json,
                h.as_str().to_string(),
                spec.name.clone(),
                spec.check.monitor_type().as_str().to_string(),
                spec.enabled,
            )
        }
        RevisionBody::Tombstone => (
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            false,
        ),
        RevisionBody::Unsupported { .. } | RevisionBody::Unreadable { .. } => {
            return Err(StorageError::Rejected(
                "this build cannot write a revision it cannot read".into(),
            ));
        }
    };
    Ok(vec![
        r.revision_id.to_string().into(),
        r.monitor_id.to_string().into(),
        r.parent.map_or_else(String::new, |p| p.to_string()).into(),
        r.clock.0.into(),
        r.kind.as_str().into(),
        spec_version.into(),
        spec_json.into(),
        hash.into(),
        name.into(),
        monitor_type.into(),
        enabled.into(),
        r.author.node_id.to_string().into(),
        r.author.principal.as_str().into(),
        r.op_id
            .as_ref()
            .map_or_else(String::new, |o| o.as_str().to_string())
            .into(),
        r.created_at.0.into(),
    ])
}

pub fn registration_from_row(row: &Row) -> Loaded<NodeRegistration> {
    let c = Cols::new(row, "nodes", "node_id");
    let words = |col: &str| -> Result<Vec<String>, InvalidRow> {
        serde_json::from_str(&c.text(col)?).map_err(|e| c.err(format!("{col}: {e}")))
    };
    let labels: BTreeMap<String, String> = serde_json::from_str(&c.text("labels_json")?)
        .map_err(|e| c.err(format!("labels_json: {e}")))?;
    let actor = c.text("corrosion_actor_id")?;
    let reg = NodeRegistration {
        node_id: c.parse("node_id")?,
        name: c.text("name")?,
        region: c.text("region")?,
        deployment_id: c.text("deployment_id")?,
        app_version: c.text("app_version")?,
        schema_version: u32::try_from(c.int("schema_version")?)
            .map_err(|_| c.err("schema_version out of range"))?,
        // Informational; an unexpected format reads as unknown.
        corrosion_actor_id: if actor.is_empty() {
            None
        } else {
            ActorId::parse(&actor).ok()
        },
        roles: words("roles_json")?
            .iter()
            .filter_map(|w| NodeRole::parse(w))
            .collect(),
        capabilities: words("capabilities_json")?
            .iter()
            .filter_map(|w| w.parse::<MonitorType>().ok())
            .collect(),
        capacity: u32::try_from(c.int("capacity")?).map_err(|_| c.err("capacity out of range"))?,
        labels,
        geo: match (c.real_opt("geo_lat")?, c.real_opt("geo_lon")?) {
            (Some(lat), Some(lon)) => Some(GeoPoint { lat, lon }),
            _ => None,
        },
        registered_at: TimestampMs(c.int("registered_at_ms")?),
        updated_at: TimestampMs(c.int("updated_at_ms")?),
    };
    // No limits here: a node validates its own registration before writing it, and readers
    // accept what other builds wrote (a newer build may allow longer names or more labels).
    Ok(reg)
}

/// Parameters for `UPSERT_NODE`, in `NODE_COLUMNS` order.
pub fn registration_params(r: &NodeRegistration) -> Vec<SqlValue> {
    let roles: Vec<&str> = r.roles.iter().map(NodeRole::as_str).collect();
    let caps: Vec<&str> = r.capabilities.iter().map(MonitorType::as_str).collect();
    vec![
        r.node_id.to_string().into(),
        r.name.clone().into(),
        r.region.clone().into(),
        r.deployment_id.clone().into(),
        r.app_version.clone().into(),
        r.schema_version.into(),
        r.corrosion_actor_id
            .as_ref()
            .map_or_else(String::new, |a| a.as_str().to_string())
            .into(),
        serde_json::to_string(&roles)
            .unwrap_or_else(|_| "[]".into())
            .into(),
        serde_json::to_string(&caps)
            .unwrap_or_else(|_| "[]".into())
            .into(),
        r.capacity.into(),
        serde_json::to_string(&r.labels)
            .unwrap_or_else(|_| "{}".into())
            .into(),
        r.geo.map(|g| g.lat).into(),
        r.geo.map(|g| g.lon).into(),
        r.registered_at.0.into(),
        r.updated_at.0.into(),
    ]
}

pub fn heartbeat_from_row(row: &Row) -> Loaded<NodeHeartbeat> {
    let c = Cols::new(row, "node_heartbeats", "node_id");
    Ok(NodeHeartbeat {
        node_id: c.parse("node_id")?,
        boot_id: c.parse::<BootId>("boot_id")?,
        seq: u64::try_from(c.int("seq")?).map_err(|_| c.err("seq out of range"))?,
        sent_at: TimestampMs(c.int("sent_at_ms")?),
        // Unknown states (from newer builds) read as running.
        state: NodeRunState::parse(&c.text("state")?).unwrap_or(NodeRunState::Running),
        ready: c.int("ready")? == 1,
    })
}

/// Parameters for `UPSERT_HEARTBEAT`, in `HEARTBEAT_COLUMNS` order.
pub fn heartbeat_params(h: &NodeHeartbeat) -> Vec<SqlValue> {
    vec![
        h.node_id.to_string().into(),
        h.boot_id.to_string().into(),
        i64::try_from(h.seq).unwrap_or(i64::MAX).into(),
        h.sent_at.0.into(),
        h.state.as_str().into(),
        h.ready.into(),
    ]
}

// ---------------------------------------------------------------------------------------
// Auth rows. Each is validated with the same domain rules the writer applied, so a forged
// or corrupt replicated row is quarantined instead of trusted.
// ---------------------------------------------------------------------------------------

fn op_from_text(c: &Cols<'_>, column: &str) -> Result<Option<OperationId>, InvalidRow> {
    let s = c.text(column)?;
    if s.is_empty() {
        Ok(None)
    } else {
        OperationId::parse(&s)
            .map(Some)
            .map_err(|e| c.err(format!("{column}: {e}")))
    }
}

pub fn user_from_row(row: &Row) -> Loaded<UserIdentity> {
    let c = Cols::new(row, "users", "user_id");
    let raw = c.text("username")?;
    let username = if raw.is_empty() {
        None
    } else {
        let u = Username::parse(&raw).map_err(|e| c.err(e.to_string()))?;
        if u.as_str() != raw {
            return Err(c.err("username is not in canonical form"));
        }
        Some(u)
    };
    Ok(UserIdentity {
        user_id: c.parse("user_id")?,
        username,
        created_at: TimestampMs(c.int("created_at_ms")?),
        created_by_node: c.parse("created_by_node")?,
        created_by: c.principal("created_by_principal")?,
        created_op: op_from_text(&c, "created_op_id")?,
    })
}

pub fn user_params(u: &UserIdentity) -> Vec<SqlValue> {
    vec![
        u.user_id.to_string().into(),
        u.username
            .as_ref()
            .map_or_else(String::new, |n| n.as_str().to_string())
            .into(),
        u.created_at.0.into(),
        u.created_by_node.to_string().into(),
        u.created_by.as_str().into(),
        u.created_op
            .as_ref()
            .map_or_else(String::new, |o| o.as_str().to_string())
            .into(),
    ]
}

pub fn user_event_from_row(row: &Row) -> Loaded<UserEvent> {
    let c = Cols::new(row, "user_events", "event_id");
    let clock = RevisionClock(c.int("clock_ms")?);
    if !clock.is_valid() {
        return Err(c.err("clock_ms out of range"));
    }
    let change =
        UserChange::parse(&c.text("kind")?, &c.text("value")?).map_err(|e| c.err(e.to_string()))?;
    Ok(UserEvent {
        event_id: c.parse("event_id")?,
        user_id: c.parse("user_id")?,
        clock,
        change,
        author: Author {
            node_id: c.parse("author_node")?,
            principal: c.principal("author_principal")?,
        },
        created_at: TimestampMs(c.int("created_at_ms")?),
    })
}

pub fn user_event_params(e: &UserEvent) -> Vec<SqlValue> {
    vec![
        e.event_id.to_string().into(),
        e.user_id.to_string().into(),
        e.clock.0.into(),
        e.change.kind().into(),
        e.change.value().into(),
        e.author.node_id.to_string().into(),
        e.author.principal.as_str().into(),
        e.created_at.0.into(),
    ]
}

fn scopes_json(scopes: &[Scope]) -> String {
    let names: Vec<&str> = scopes.iter().map(|s| s.as_str()).collect();
    serde_json::to_string(&names).unwrap_or_else(|_| "[]".to_string())
}

/// A credential row joined with its mark (`revoked_at_ms`, `retires_credential_id`; see
/// `sql::GET_CREDENTIAL`). `credential_params` writes the row alone: marks are their own writes.
pub fn credential_from_row(row: &Row) -> Loaded<CredentialRecord> {
    let c = Cols::new(row, "credentials", "credential_id");
    let kind = CredentialKind::parse(&c.text("kind")?).map_err(|e| c.err(e.to_string()))?;
    let raw_scopes = c.text("scopes")?;
    let names: Vec<String> = serde_json::from_str(&raw_scopes)
        .map_err(|_| c.err("scopes is not a JSON array of strings"))?;
    let scopes = names
        .iter()
        .map(|n| Scope::parse(n))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| c.err(e.to_string()))?;
    if scopes_json(&scopes) != raw_scopes {
        return Err(c.err("scopes is not in canonical form"));
    }
    // Cluster tokens and bootstrap credentials have no owner and store an empty `user_id`;
    // validation rejects an empty one on any other kind.
    let user_id = match c.text("user_id")?.as_str() {
        "" => None,
        _ => Some(c.parse("user_id")?),
    };
    let record = CredentialRecord {
        credential_id: c.parse("credential_id")?,
        user_id,
        kind,
        name: c.text("name")?,
        secret_hash: TokenHash::parse(&c.text("secret_hash")?).map_err(|e| c.err(e.to_string()))?,
        scopes,
        created_at: TimestampMs(c.int("created_at_ms")?),
        expires_at: c.int_opt("expires_at_ms")?.map(TimestampMs),
        revoked_at: c.int_opt("revoked_at_ms")?.map(TimestampMs),
        retires: c.parse_opt("retires_credential_id")?,
        created_by_node: c.parse("created_by_node")?,
        created_by: c.principal("created_by_principal")?,
    };
    validate_credential(&record).map_err(|e| c.err(e.to_string()))?;
    Ok(record)
}

pub fn credential_params(r: &CredentialRecord) -> Vec<SqlValue> {
    vec![
        r.credential_id.to_string().into(),
        r.user_id.map_or_else(String::new, |u| u.to_string()).into(),
        r.kind.as_str().into(),
        r.name.clone().into(),
        r.secret_hash.as_str().into(),
        scopes_json(&r.scopes).into(),
        r.created_at.0.into(),
        r.expires_at.map_or(SqlValue::Null, |t| SqlValue::from(t.0)),
        r.created_by_node.to_string().into(),
        r.created_by.as_str().into(),
    ]
}

pub fn passkey_from_row(row: &Row) -> Loaded<PasskeyRecord> {
    let c = Cols::new(row, "passkeys", "passkey_id");
    let record = PasskeyRecord {
        passkey_id: c.parse("passkey_id")?,
        user_id: c.parse("user_id")?,
        credential_id: c.text("credential_id")?,
        name: c.text("name")?,
        passkey_json: c.text("passkey_json")?,
        created_at: TimestampMs(c.int("created_at_ms")?),
        created_by_node: c.parse("created_by_node")?,
    };
    validate_passkey(&record).map_err(|e| c.err(e.to_string()))?;
    Ok(record)
}

pub fn passkey_params(p: &PasskeyRecord) -> Vec<SqlValue> {
    vec![
        p.passkey_id.to_string().into(),
        p.user_id.to_string().into(),
        p.credential_id.clone().into(),
        p.name.clone().into(),
        p.passkey_json.clone().into(),
        p.created_at.0.into(),
        p.created_by_node.to_string().into(),
    ]
}

pub fn audit_from_row(row: &Row) -> Loaded<AuditEvent> {
    let c = Cols::new(row, "audit_events", "event_id");
    let details: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&c.text("details")?)
            .map_err(|_| c.err("details is not a JSON object"))?;
    let request_id = c.text("request_id")?;
    let event = AuditEvent {
        event_id: c.parse("event_id")?,
        occurred_at: TimestampMs(c.int("occurred_at_ms")?),
        node_id: c.parse("node_id")?,
        actor: c.principal("actor")?,
        action: c.text("action_name")?,
        target_kind: c.text("target_kind")?,
        target_id: c.text("target_id")?,
        details,
        request_id: (!request_id.is_empty()).then_some(request_id),
    };
    validate_audit(&event).map_err(|e| c.err(e.to_string()))?;
    Ok(event)
}

pub fn audit_params(e: &AuditEvent) -> Vec<SqlValue> {
    vec![
        e.event_id.to_string().into(),
        e.occurred_at.0.into(),
        e.node_id.to_string().into(),
        e.actor.as_str().into(),
        e.action.clone().into(),
        e.target_kind.clone().into(),
        e.target_id.clone().into(),
        e.details_json().into(),
        e.request_id.clone().unwrap_or_default().into(),
    ]
}

// ---- The mesh registry (ADR-0017) ----

use meshuptime_domain::membership::{
    CertificateRecord, CrlRecord, EndpointRecord, EnrollmentRecord, EnrollmentUse, MemberRecord,
    MeshRole, RevocationRecord, validate_certificate, validate_crl, validate_endpoints,
    validate_enrollment, validate_enrollment_use, validate_member, validate_revocation,
};

impl Cols<'_> {
    fn role(&self, c: &str) -> Result<MeshRole, InvalidRow> {
        let s = self.text(c)?;
        MeshRole::parse(&s).ok_or_else(|| self.err(format!("{c}: unknown role {s:?}")))
    }

    fn unsigned(&self, c: &str) -> Result<u64, InvalidRow> {
        u64::try_from(self.int(c)?).map_err(|_| self.err(format!("{c}: negative")))
    }
}

fn checked<T>(
    c: &Cols<'_>,
    record: T,
    validate: fn(&T) -> Result<(), meshuptime_domain::membership::MembershipError>,
) -> Loaded<T> {
    validate(&record).map_err(|e| c.err(e.to_string()))?;
    Ok(record)
}

pub fn mesh_member_from_row(row: &Row) -> Loaded<MemberRecord> {
    let c = Cols::new(row, "mesh_members", "node_id");
    let record = MemberRecord {
        node_id: c.parse("node_id")?,
        cluster_id: c.parse("cluster_id")?,
        name: c.text("name")?,
        role: c.role("role")?,
        enrollment_id: c.parse("enrollment_id")?,
        enrolled_at: TimestampMs(c.int("enrolled_at_ms")?),
        enrolled_by: c.parse("enrolled_by")?,
    };
    checked(&c, record, validate_member)
}

pub fn mesh_member_params(r: &MemberRecord) -> Vec<SqlValue> {
    vec![
        r.node_id.to_string().into(),
        r.cluster_id.to_string().into(),
        r.name.clone().into(),
        r.role.as_str().into(),
        r.enrollment_id.to_string().into(),
        r.enrolled_at.0.into(),
        r.enrolled_by.to_string().into(),
    ]
}

pub fn mesh_certificate_from_row(row: &Row) -> Loaded<CertificateRecord> {
    let c = Cols::new(row, "mesh_certificates", "serial");
    let record = CertificateRecord {
        serial: c.text("serial")?,
        node_id: c.parse("node_id")?,
        generation: c.unsigned("generation")?,
        not_before: TimestampMs(c.int("not_before_ms")?),
        not_after: TimestampMs(c.int("not_after_ms")?),
        issued_by: c.parse("issued_by")?,
    };
    checked(&c, record, validate_certificate)
}

pub fn mesh_certificate_params(r: &CertificateRecord) -> Vec<SqlValue> {
    vec![
        r.serial.clone().into(),
        r.node_id.to_string().into(),
        i64::try_from(r.generation).unwrap_or(i64::MAX).into(),
        r.not_before.0.into(),
        r.not_after.0.into(),
        r.issued_by.to_string().into(),
    ]
}

pub fn mesh_revocation_from_row(row: &Row) -> Loaded<RevocationRecord> {
    let c = Cols::new(row, "mesh_revocations", "node_id");
    let record = RevocationRecord {
        node_id: c.parse("node_id")?,
        revoked_at: TimestampMs(c.int("revoked_at_ms")?),
        revoked_by: c.parse("revoked_by")?,
        reason: c.text("reason")?,
    };
    checked(&c, record, validate_revocation)
}

pub fn mesh_revocation_params(r: &RevocationRecord) -> Vec<SqlValue> {
    vec![
        r.node_id.to_string().into(),
        r.revoked_at.0.into(),
        r.revoked_by.to_string().into(),
        r.reason.clone().into(),
    ]
}

pub fn mesh_crl_from_row(row: &Row) -> Loaded<CrlRecord> {
    let c = Cols::new(row, "mesh_crls", "authority_id");
    let record = CrlRecord {
        authority_id: c.parse("authority_id")?,
        number: c.unsigned("crl_number")?,
        crl_pem: c.text("crl_pem")?,
        revoked_count: u32::try_from(c.unsigned("revoked_count")?)
            .map_err(|_| c.err("revoked_count out of range"))?,
        issued_at: TimestampMs(c.int("issued_at_ms")?),
    };
    checked(&c, record, validate_crl)
}

pub fn mesh_crl_params(r: &CrlRecord) -> Vec<SqlValue> {
    vec![
        r.authority_id.to_string().into(),
        i64::try_from(r.number).unwrap_or(i64::MAX).into(),
        r.crl_pem.clone().into(),
        i64::from(r.revoked_count).into(),
        r.issued_at.0.into(),
    ]
}

pub fn mesh_enrollment_from_row(row: &Row) -> Loaded<EnrollmentRecord> {
    let c = Cols::new(row, "mesh_enrollments", "enrollment_id");
    let record = EnrollmentRecord {
        enrollment_id: c.parse("enrollment_id")?,
        token_hash: c.text("token_hash")?,
        name: c.text("name")?,
        role: c.role("role")?,
        node_id: c.parse_opt("node_id")?,
        expires_at: TimestampMs(c.int("expires_at_ms")?),
        created_at: TimestampMs(c.int("created_at_ms")?),
        created_by: c.parse("created_by")?,
    };
    checked(&c, record, validate_enrollment)
}

pub fn mesh_enrollment_params(r: &EnrollmentRecord) -> Vec<SqlValue> {
    vec![
        r.enrollment_id.to_string().into(),
        r.token_hash.clone().into(),
        r.name.clone().into(),
        r.role.as_str().into(),
        r.node_id.map_or_else(String::new, |n| n.to_string()).into(),
        r.expires_at.0.into(),
        r.created_at.0.into(),
        r.created_by.to_string().into(),
    ]
}

pub fn mesh_enrollment_use_from_row(row: &Row) -> Loaded<EnrollmentUse> {
    let c = Cols::new(row, "mesh_enrollment_uses", "enrollment_id");
    let record = EnrollmentUse {
        enrollment_id: c.parse("enrollment_id")?,
        node_id: c.parse("node_id")?,
        used_at: TimestampMs(c.int("used_at_ms")?),
        used_by: c.parse("used_by")?,
    };
    checked(&c, record, validate_enrollment_use)
}

pub fn mesh_enrollment_use_params(r: &EnrollmentUse) -> Vec<SqlValue> {
    vec![
        r.enrollment_id.to_string().into(),
        r.node_id.to_string().into(),
        r.used_at.0.into(),
        r.used_by.to_string().into(),
    ]
}

pub fn mesh_endpoint_from_row(row: &Row) -> Loaded<EndpointRecord> {
    let c = Cols::new(row, "mesh_endpoints", "node_id");
    let record = EndpointRecord {
        node_id: c.parse("node_id")?,
        endpoints_json: c.text("endpoints_json")?,
        region: c.text("region")?,
        zone: c.text("zone")?,
        updated_at: TimestampMs(c.int("updated_at_ms")?),
    };
    checked(&c, record, validate_endpoints)
}

pub fn mesh_endpoint_params(r: &EndpointRecord) -> Vec<SqlValue> {
    vec![
        r.node_id.to_string().into(),
        r.endpoints_json.clone().into(),
        r.region.clone().into(),
        r.zone.clone().into(),
        r.updated_at.0.into(),
    ]
}

fn checked_str<T>(c: &Cols<'_>, record: T, validate: fn(&T) -> Result<(), String>) -> Loaded<T> {
    validate(&record).map_err(|e| c.err(e))?;
    Ok(record)
}

/// The key of a (monitor, node) row.
pub fn pair_key(monitor: MonitorId, node: NodeId) -> String {
    format!("{monitor}:{node}")
}

pub fn probe_state_from_row(row: &Row) -> Loaded<ProbeState> {
    let c = Cols::new(row, "probe_states", "state_id");
    let latency = c.int_opt("latency_ms")?;
    let record = ProbeState {
        monitor_id: c.parse("monitor_id")?,
        node_id: c.parse("node_id")?,
        region: c.text("region")?,
        revision_id: c.parse("revision_id")?,
        verdict: c.text("verdict")?.parse().map_err(|e: String| c.err(e))?,
        observed_at_ms: c.int("observed_at_ms")?,
        consecutive: u32::try_from(c.int("consecutive")?)
            .map_err(|_| c.err("consecutive out of range"))?,
        latency_ms: latency
            .map(|v| u32::try_from(v).map_err(|_| c.err("latency_ms out of range")))
            .transpose()?,
        message: c.text("message")?,
        fingerprint: c.text("fingerprint")?,
        window_start_ms: c.int("window_start_ms")?,
        failures: c.count("failures")?,
        successes: c.count("successes")?,
        errors: c.count("errors")?,
        target: c.parse_opt("target")?,
    };
    checked_str(&c, record, validate_probe_state)
}

pub fn probe_state_params(r: &ProbeState) -> Vec<SqlValue> {
    let mut params = probe_verdict_params(r);
    params.extend([
        r.window_start_ms.into(),
        i64::from(r.failures).into(),
        i64::from(r.successes).into(),
        i64::from(r.errors).into(),
        r.target
            .map_or(String::new(), |v| v.as_str().to_string())
            .into(),
    ]);
    params
}

/// The pre-schema 6 columns of a probe row (`UPSERT_PROBE_VERDICT`).
pub fn probe_verdict_params(r: &ProbeState) -> Vec<SqlValue> {
    vec![
        pair_key(r.monitor_id, r.node_id).into(),
        r.monitor_id.to_string().into(),
        r.node_id.to_string().into(),
        r.region.clone().into(),
        r.revision_id.to_string().into(),
        r.verdict.as_str().into(),
        r.observed_at_ms.into(),
        i64::from(r.consecutive).into(),
        r.latency_ms.map_or(SqlValue::Null, |v| i64::from(v).into()),
        r.message.clone().into(),
        r.fingerprint.clone().into(),
    ]
}

pub fn heartbeat_token_from_row(row: &Row) -> Loaded<HeartbeatToken> {
    let c = Cols::new(row, "heartbeat_tokens", "token_hash");
    let record = HeartbeatToken {
        token_hash: c.text("token_hash")?,
        monitor_id: c.parse("monitor_id")?,
        issued_by: c.parse("issued_by")?,
        issued_at: TimestampMs(c.int("issued_at_ms")?),
    };
    checked_str(&c, record, validate_heartbeat_token)
}

pub fn heartbeat_token_params(r: &HeartbeatToken) -> Vec<SqlValue> {
    vec![
        r.token_hash.clone().into(),
        r.monitor_id.to_string().into(),
        r.issued_by.to_string().into(),
        r.issued_at.0.into(),
    ]
}

pub fn heartbeat_ping_from_row(row: &Row) -> Loaded<HeartbeatPing> {
    let c = Cols::new(row, "heartbeat_pings", "ping_id");
    let record = HeartbeatPing {
        monitor_id: c.parse("monitor_id")?,
        node_id: c.parse("node_id")?,
        last_ping_at_ms: c.int("last_ping_at_ms")?,
    };
    checked_str(&c, record, validate_heartbeat_ping)
}

pub fn heartbeat_ping_params(r: &HeartbeatPing) -> Vec<SqlValue> {
    vec![
        pair_key(r.monitor_id, r.node_id).into(),
        r.monitor_id.to_string().into(),
        r.node_id.to_string().into(),
        r.last_ping_at_ms.into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use corrosion_client::{Row, SqlValue};
    use meshuptime_domain::monitor::{RevisionBody, RevisionKind};
    use meshuptime_storage::contract;
    use std::sync::Arc;

    fn columns(names: &str) -> Arc<[String]> {
        names
            .split(", ")
            .map(str::to_string)
            .collect::<Vec<_>>()
            .into()
    }

    /// The row Corrosion would return for a revision we wrote.
    fn row_for(rev: &MonitorRevision) -> Row {
        Row::new(
            columns(crate::sql::REVISION_COLUMNS),
            revision_params(rev).unwrap(),
        )
    }

    fn set(row: &Row, col: &str, v: SqlValue) -> Row {
        let mut values = row.values().to_vec();
        let i = row.columns().iter().position(|c| c == col).unwrap();
        values[i] = v;
        Row::new(row.columns().to_vec().into(), values)
    }

    fn sample() -> MonitorRevision {
        contract::revision(
            contract::monitor_id(1),
            contract::revision_id(2),
            Some(contract::revision_id(1)),
            5_000,
            contract::spec_body("api 'x' 😀"),
            Some(contract::op('e')),
        )
    }

    #[test]
    fn valid_row_maps_and_round_trips() {
        let rev = sample();
        assert_eq!(revision_from_row(&row_for(&rev)), Ok(rev));
        let tomb = contract::revision(
            contract::monitor_id(1),
            contract::revision_id(3),
            Some(contract::revision_id(2)),
            6_000,
            RevisionBody::Tombstone,
            None,
        );
        assert_eq!(revision_from_row(&row_for(&tomb)), Ok(tomb));
        let root = contract::revision(
            contract::monitor_id(1),
            contract::revision_id(1),
            None,
            1_000,
            contract::spec_body("r"),
            None,
        );
        assert_eq!(revision_from_row(&row_for(&root)), Ok(root));
    }

    #[test]
    fn hash_mismatch_is_invalid() {
        let row = set(
            &row_for(&sample()),
            "spec_hash",
            SqlValue::Text("f".repeat(64)),
        );
        let err = revision_from_row(&row).unwrap_err();
        assert_eq!(err.table, "monitor_revisions");
        assert!(err.reason.contains("spec_hash"), "{err:?}");
    }

    /// The row with `spec_json` replaced, and the hash either matching it or not.
    fn with_json(json: &str, matching_hash: bool) -> Row {
        let row = set(
            &row_for(&sample()),
            "spec_json",
            SqlValue::Text(json.into()),
        );
        let hash = if matching_hash {
            meshuptime_domain::monitor::spec_hash(json)
                .as_str()
                .to_string()
        } else {
            "f".repeat(64)
        };
        set(&row, "spec_hash", SqlValue::Text(hash))
    }

    #[test]
    fn future_spec_version_is_unsupported_not_invalid() {
        let future = "{\"from\":\"the future\"}";
        let row = set(
            &with_json(future, true),
            "spec_version",
            SqlValue::Integer(9),
        );
        let rev = revision_from_row(&row).unwrap();
        assert!(
            matches!(
                rev.body,
                RevisionBody::Unsupported {
                    spec_version: 9,
                    ..
                }
            ),
            "{:?}",
            rev.body
        );
        let row = set(
            &row_for(&sample()),
            "kind",
            SqlValue::Text("archive".into()),
        );
        let rev = revision_from_row(&row).unwrap();
        assert_eq!(rev.kind, RevisionKind::Unknown);
        assert!(matches!(rev.body, RevisionBody::Unsupported { .. }));
    }

    #[test]
    fn hash_is_checked_for_every_non_delete_kind_and_version() {
        // A frozen, version-independent check: every build agrees on which rows are eligible.
        let row = set(
            &with_json("{\"from\":\"the future\"}", false),
            "spec_version",
            SqlValue::Integer(9),
        );
        assert!(revision_from_row(&row).is_err(), "newer spec version");
        let row = set(
            &with_json("{}", false),
            "kind",
            SqlValue::Text("archive".into()),
        );
        assert!(revision_from_row(&row).is_err(), "unknown kind");
    }

    #[test]
    fn tombstone_from_a_newer_build_is_still_a_tombstone() {
        // A delete carries no spec, so its meaning does not depend on spec_version: every
        // node, old or new, must agree that the monitor is deleted.
        let tomb = contract::revision(
            contract::monitor_id(1),
            contract::revision_id(3),
            Some(contract::revision_id(2)),
            6_000,
            RevisionBody::Tombstone,
            None,
        );
        let row = set(&row_for(&tomb), "spec_version", SqlValue::Integer(7));
        assert_eq!(
            revision_from_row(&row).unwrap().body,
            RevisionBody::Tombstone
        );
    }

    #[test]
    fn clock_out_of_bounds_is_invalid() {
        assert!(
            revision_from_row(&set(&row_for(&sample()), "clock_ms", SqlValue::Integer(-1)))
                .is_err()
        );
        assert!(
            revision_from_row(&set(
                &row_for(&sample()),
                "clock_ms",
                SqlValue::Integer(i64::MAX)
            ))
            .is_err()
        );
    }

    #[test]
    fn non_canonical_uuid_text_is_invalid() {
        // SQL pages by raw text; only the canonical form orders like the parsed id.
        let canonical = "0190a0b1-c2d3-7e4f-8a9b-cdef01234567".to_string();
        let forms = [
            canonical.to_uppercase(),
            canonical.replace('-', ""),
            format!("{{{canonical}}}"),
            format!("urn:uuid:{canonical}"),
        ];
        for col in [
            "revision_id",
            "monitor_id",
            "parent_revision_id",
            "author_node_id",
        ] {
            for form in &forms {
                let row = set(&row_for(&sample()), col, SqlValue::Text(form.clone()));
                assert!(revision_from_row(&row).is_err(), "{col} = {form}");
            }
        }
        let identity = contract::identity(contract::monitor_id(1));
        let row = Row::new(
            columns(crate::sql::MONITOR_COLUMNS),
            identity_params(&identity),
        );
        let row = set(&row, "monitor_id", SqlValue::Text(canonical.to_uppercase()));
        assert!(identity_from_row(&row).is_err());
        let hb = contract::heartbeat(1, 7, 3);
        let row = Row::new(
            columns(crate::sql::HEARTBEAT_COLUMNS),
            heartbeat_params(&hb),
        );
        let row = set(
            &row,
            "boot_id",
            SqlValue::Text(hb.boot_id.to_string().replace('-', "")),
        );
        assert!(heartbeat_from_row(&row).is_err());
    }

    #[test]
    fn bad_uuid_is_invalid() {
        for col in [
            "revision_id",
            "monitor_id",
            "parent_revision_id",
            "author_node_id",
        ] {
            let row = set(
                &row_for(&sample()),
                col,
                SqlValue::Text("not-a-uuid".into()),
            );
            assert!(revision_from_row(&row).is_err(), "{col}");
        }
    }

    #[test]
    fn revisions_record_the_oldest_spec_version_that_represents_them() {
        // The default health policy is invisible to older builds: version 1.
        let row = row_for(&sample());
        let column = |row: &Row| {
            let i = columns(crate::sql::REVISION_COLUMNS)
                .iter()
                .position(|c| c == "spec_version")
                .unwrap();
            row.values()[i].clone()
        };
        assert_eq!(column(&row), SqlValue::Integer(1));
        // A custom health policy needs version 2, and reads back unchanged.
        let mut spec = contract::spec("custom");
        spec.health.rule = meshuptime_domain::monitor::HealthRule::Any;
        let json = meshuptime_domain::monitor::canonical_json(&spec);
        let mut rev = sample();
        rev.body = RevisionBody::Spec {
            spec_hash: meshuptime_domain::monitor::spec_hash(&json),
            spec: Box::new(spec.clone()),
        };
        let row = row_for(&rev);
        assert_eq!(column(&row), SqlValue::Integer(2));
        let back = revision_from_row(&row).unwrap();
        assert!(matches!(back.body, RevisionBody::Spec { spec: ref s, .. } if **s == spec));
    }

    #[test]
    fn spec_failing_this_builds_rules_is_unreadable_not_invalid() {
        // Validation rules change between builds; they decide whether this build can use a
        // revision, never whether it is eligible to be the head.
        let mut bad = contract::spec("x");
        bad.interval_secs = 1; // below this build's minimum
        let json = meshuptime_domain::monitor::canonical_json(&bad);
        let rev = revision_from_row(&with_json(&json, true)).unwrap();
        let RevisionBody::Unreadable {
            spec_version,
            reason,
            ..
        } = &rev.body
        else {
            panic!("{:?}", rev.body)
        };
        assert_eq!(*spec_version, 1);
        assert!(reason.contains("interval"), "{reason}");
        let rev = revision_from_row(&with_json("{\"name\":\"x\",\"colour\":1}", true)).unwrap();
        assert!(
            matches!(rev.body, RevisionBody::Unreadable { .. }),
            "unparseable spec: {:?}",
            rev.body
        );
        assert_eq!(
            rev.content_key(),
            meshuptime_domain::monitor::ContentKey::Spec(meshuptime_domain::monitor::spec_hash(
                "{\"name\":\"x\",\"colour\":1}"
            ))
        );
    }

    #[test]
    fn missing_column_is_invalid_not_a_panic() {
        let row = Row::new(
            columns("revision_id"),
            vec![SqlValue::Text(contract::revision_id(1).to_string())],
        );
        assert!(revision_from_row(&row).is_err());
    }

    #[test]
    fn node_rows_map_and_round_trip() {
        let mut reg = contract::registration(1, "node-a");
        reg.geo = Some(meshuptime_domain::node::GeoPoint {
            lat: 1.5,
            lon: -2.25,
        });
        reg.labels.insert("k".into(), "v".into());
        let row = Row::new(columns(crate::sql::NODE_COLUMNS), registration_params(&reg));
        assert_eq!(registration_from_row(&row), Ok(reg.clone()));
        let row = set(
            &row,
            "roles_json",
            SqlValue::Text("[\"api\",\"telepathy\"]".into()),
        );
        assert_eq!(
            registration_from_row(&row).unwrap().roles,
            vec![meshuptime_domain::node::NodeRole::Api],
            "unknown roles ignored"
        );
        // Registrations are display data: limits are enforced when written, and readers
        // accept what other builds wrote (a newer build may allow longer names).
        let row = set(&row, "corrosion_actor_id", SqlValue::Text("xyz".into()));
        assert_eq!(
            registration_from_row(&row).unwrap().corrosion_actor_id,
            None
        );
        let row = Row::new(columns(crate::sql::NODE_COLUMNS), registration_params(&reg));
        let row = set(&row, "name", SqlValue::Text("n".repeat(500)));
        assert_eq!(registration_from_row(&row).unwrap().name.len(), 500);
        let row = set(&row, "node_id", SqlValue::Text("NOT-A-UUID".into()));
        assert!(
            registration_from_row(&row).is_err(),
            "structure is still checked"
        );
    }

    #[test]
    fn heartbeat_rows_map_and_unknown_state_is_running() {
        let hb = contract::heartbeat(1, 7, 3);
        let row = Row::new(
            columns(crate::sql::HEARTBEAT_COLUMNS),
            heartbeat_params(&hb),
        );
        assert_eq!(heartbeat_from_row(&row), Ok(hb.clone()));
        let row = set(&row, "state", SqlValue::Text("draining".into()));
        assert_eq!(
            heartbeat_from_row(&row).unwrap().state,
            meshuptime_domain::node::NodeRunState::Running
        );
    }
}
