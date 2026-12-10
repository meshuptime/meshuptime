//! `Idempotency-Key` handling (ADR-0006).

use meshuptime_domain::ids::{
    ConfigDocEventId, ConfigDocId, IncidentEventId, IncidentId, MonitorId, NodeId, OperationId,
    PrincipalId, UserId,
};
use sha2::{Digest, Sha256};
use uuid::Uuid;

/// Namespace for keyed-create monitor ids (UUIDv5).
pub const MONITOR_ID_NAMESPACE: Uuid = Uuid::from_u128(0x6d6f_6e69_746f_7273_8000_0000_0000_0001);
/// Namespace for keyed-create user ids (UUIDv5).
pub const USER_ID_NAMESPACE: Uuid = Uuid::from_u128(0x7573_6572_735f_6964_8000_0000_0000_0002);

/// Namespace for keyed-create incident ids (UUIDv5).
pub const INCIDENT_ID_NAMESPACE: Uuid = Uuid::from_u128(0x696e_6369_6465_6e74_8000_0000_0000_0003);
/// Namespace for keyed incident event ids (UUIDv5).
pub const INCIDENT_EVENT_ID_NAMESPACE: Uuid =
    Uuid::from_u128(0x696e_635f_6576_656e_8000_0000_0000_0004);

/// Namespace for keyed-create config document ids (UUIDv5).
pub const CONFIG_DOC_ID_NAMESPACE: Uuid =
    Uuid::from_u128(0x636f_6e66_6967_5f64_8000_0000_0000_0005);
/// Namespace for keyed test-notification request ids (UUIDv5).
pub const TEST_REQUEST_ID_NAMESPACE: Uuid =
    Uuid::from_u128(0x7465_7374_5f72_6571_8000_0000_0000_0006);
/// Namespace for the first event of a keyed config document create (UUIDv5).
pub const CONFIG_DOC_EVENT_ID_NAMESPACE: Uuid =
    Uuid::from_u128(0x636f_6e66_6967_5f65_8000_0000_0000_0007);

/// Who is asking, on which node, through which route, and with which idempotency key.
#[derive(Clone, Debug)]
pub struct RequestContext {
    pub principal: PrincipalId,
    pub node_id: NodeId,
    /// Validated by the API (1–255 visible ASCII characters).
    pub idempotency_key: Option<String>,
    pub method: &'static str,
    /// The route template (e.g. `/api/v1/monitors/{id}`), not the concrete path.
    pub route: &'static str,
}

/// principal, method, route and key, each prefixed with its length as a big-endian u32, so
/// field boundaries cannot be shifted to forge a collision.
fn key_material(ctx: &RequestContext) -> Option<Vec<u8>> {
    let key = ctx.idempotency_key.as_deref()?;
    let mut buf = Vec::with_capacity(64 + key.len());
    for field in [ctx.principal.as_str(), ctx.method, ctx.route, key] {
        buf.extend_from_slice(&u32::try_from(field.len()).unwrap_or(u32::MAX).to_be_bytes());
        buf.extend_from_slice(field.as_bytes());
    }
    Some(buf)
}

/// The operation id recorded on every revision a keyed request writes.
pub fn op_id(ctx: &RequestContext) -> Option<OperationId> {
    let material = key_material(ctx)?;
    OperationId::parse(&hex::encode(Sha256::digest(&material))).ok()
}

/// A keyed create's monitor id: every node maps the same key to the same monitor.
pub fn keyed_monitor_id(ctx: &RequestContext) -> Option<MonitorId> {
    key_material(ctx).map(|m| MonitorId::from_uuid(Uuid::new_v5(&MONITOR_ID_NAMESPACE, &m)))
}

/// A keyed create's user id: every node maps the same key to the same user.
pub fn keyed_user_id(ctx: &RequestContext) -> Option<UserId> {
    key_material(ctx).map(|m| UserId::from_uuid(Uuid::new_v5(&USER_ID_NAMESPACE, &m)))
}

/// A keyed create's incident id: every node maps the same key to the same incident.
pub fn keyed_incident_id(ctx: &RequestContext) -> Option<IncidentId> {
    key_material(ctx).map(|m| IncidentId::from_uuid(Uuid::new_v5(&INCIDENT_ID_NAMESPACE, &m)))
}

/// A keyed request's event id: the key's material plus the incident it writes to. For a
/// keyed create it is the incident's first event, so a retry on another node, before the
/// first write replicated, writes the same row.
pub fn keyed_incident_event_id(
    ctx: &RequestContext,
    incident: IncidentId,
) -> Option<IncidentEventId> {
    let mut material = key_material(ctx)?;
    material.extend_from_slice(incident.as_uuid().as_bytes());
    Some(IncidentEventId::from_uuid(Uuid::new_v5(
        &INCIDENT_EVENT_ID_NAMESPACE,
        &material,
    )))
}

/// A keyed create's config document id: every node maps the same key to the same document.
pub fn keyed_config_doc_id(ctx: &RequestContext) -> Option<ConfigDocId> {
    key_material(ctx).map(|m| ConfigDocId::from_uuid(Uuid::new_v5(&CONFIG_DOC_ID_NAMESPACE, &m)))
}

/// The first event of a keyed config document create: the key's material plus the document,
/// so a retry on another node, before the first write replicated, writes the same row.
pub fn keyed_config_doc_event_id(
    ctx: &RequestContext,
    doc: ConfigDocId,
) -> Option<ConfigDocEventId> {
    let mut material = key_material(ctx)?;
    material.extend_from_slice(doc.as_uuid().as_bytes());
    Some(ConfigDocEventId::from_uuid(Uuid::new_v5(
        &CONFIG_DOC_EVENT_ID_NAMESPACE,
        &material,
    )))
}

/// A keyed test send's request id: the key's material plus the channel it tests, so a replay
/// derives the same notification id.
pub fn keyed_test_request_id(ctx: &RequestContext, channel: ConfigDocId) -> Option<Uuid> {
    let mut material = key_material(ctx)?;
    material.extend_from_slice(channel.as_uuid().as_bytes());
    Some(Uuid::new_v5(&TEST_REQUEST_ID_NAMESPACE, &material))
}
