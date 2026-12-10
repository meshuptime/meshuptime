//! Replicated incidents, config documents (channels, status pages) and notifications: the
//! identity rows, their append-only events, the outbox, delivery attempts, and what each node
//! can deliver with.
//!
//! Every write is insert-only (identical rows from several writers are one row), except a
//! node's own `node_notifiers` row. Writes go through one atomic batch that is bounded in
//! count and in estimated bytes: Corrosion broadcasts a transaction in chunks of about 8 KiB
//! and a transaction that spans chunks can stall a peer (upstream #628), so one batch must be
//! one chunk.

use crate::{KeysetPage, Loaded, StorageError, WriteReceipt};
use async_trait::async_trait;
use meshuptime_domain::config_doc::{ConfigDocEvent, ConfigDocIdentity, DocChange, DocType};
use meshuptime_domain::ids::{ConfigDocId, IncidentEventId, IncidentId, NotificationId};
use meshuptime_domain::incident::{IncidentChange, IncidentEvent, IncidentIdentity, MAX_MONITORS};
use meshuptime_domain::notify::{
    Attempt, NodeNotifiers, Notification, NotificationSource, NotifyOn, Payload, notification_id,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AlertingWrite {
    InsertIncident(IncidentIdentity),
    InsertIncidentEvent(IncidentEvent),
    InsertDoc(ConfigDocIdentity),
    InsertDocEvent(ConfigDocEvent),
    InsertNotification(Notification),
    InsertAttempt(Attempt),
    /// The node's own row, replaced by its every write.
    PutNodeNotifiers(NodeNotifiers),
}

/// The most writes in one batch.
pub const MAX_ALERTING_BATCH: usize = 16;
/// The most estimated bytes in one batch (see [`AlertingWrite::estimated_bytes`]). Corrosion's
/// chunk is 8 KiB; the rest is headroom for the version's own bookkeeping.
pub const MAX_ALERTING_BATCH_BYTES: usize = 5 * 1024;
/// Rows one read returns at most.
pub const MAX_ALERTING_ROWS: u32 = 100_000;

// Corrosion's own estimate of a change's broadcast size (`estimated_column_byte_size`): the
// column name, the value (1 + 8 for numbers, 1 + 4 + length for text) and 24 bytes of
// counters; plus the table name and primary key once per row.
const COUNTERS: usize = 24;
const UUID_LEN: usize = 36;
const HASH_LEN: usize = 32;
/// Slack for the encoded primary key and the table's bookkeeping.
const ROW_OVERHEAD: usize = 8;

fn text(column: &str, len: usize) -> usize {
    column.len() + 1 + 4 + len + COUNTERS
}

fn int(column: &str) -> usize {
    column.len() + 1 + 8 + COUNTERS
}

fn row(table: &str, pk_len: usize, columns: usize) -> usize {
    table.len() + pk_len + ROW_OVERHEAD + columns
}

/// The length of a JSON array of `n` strings of `item` bytes each, quotes and commas included.
fn json_strings(n: usize, item: usize) -> usize {
    2 + n * (item + 2) + n.saturating_sub(1)
}

impl AlertingWrite {
    /// An upper estimate of what Corrosion counts for this write, computed the way it counts
    /// (the live test `largest_alerting_writes_fit_one_chunk` checks it is never below the
    /// measured cost).
    pub fn estimated_bytes(&self) -> usize {
        match self {
            AlertingWrite::InsertIncident(i) => {
                let columns = text("kind", i.kind.as_str().len())
                    + text("monitor_id", i.monitor_id.map_or(0, |_| UUID_LEN))
                    + int("opened_at_ms")
                    + text("created_by_node", UUID_LEN)
                    + text("created_by_principal", i.created_by.as_str().len())
                    + text("created_op_id", i.created_op.as_ref().map_or(0, |_| 64));
                row("incidents", UUID_LEN, columns)
            }
            AlertingWrite::InsertIncidentEvent(e) => {
                let columns = text("incident_id", UUID_LEN)
                    + int("clock_ms")
                    + text("kind", e.change.kind().len())
                    + text("value", e.change.value().len())
                    + text("author_node", UUID_LEN)
                    + text("author_principal", e.author.principal.as_str().len())
                    + int("created_at_ms");
                row("incident_events", UUID_LEN, columns)
            }
            AlertingWrite::InsertDoc(d) => {
                let columns = text("doc_type", d.doc_type.as_str().len())
                    + int("created_at_ms")
                    + text("created_by_node", UUID_LEN)
                    + text("created_by_principal", d.created_by.as_str().len())
                    + text("created_op_id", d.created_op.as_ref().map_or(0, |_| 64));
                row("config_docs", UUID_LEN, columns)
            }
            AlertingWrite::InsertDocEvent(e) => {
                let columns = text("doc_id", UUID_LEN)
                    + int("clock_ms")
                    + text("kind", e.change.kind().len())
                    + text("value", e.change.value().len())
                    + text("author_node", UUID_LEN)
                    + text("author_principal", e.author.principal.as_str().len())
                    + int("created_at_ms");
                row("config_doc_events", UUID_LEN, columns)
            }
            AlertingWrite::InsertNotification(n) => {
                let (source_kind, incident, event, request, announcement) = match n.source {
                    NotificationSource::Incident { .. } => ("incident", UUID_LEN, UUID_LEN, 0, 0),
                    NotificationSource::Test { .. } => ("test", 0, 0, UUID_LEN, 0),
                    NotificationSource::Announcement { .. } => {
                        ("announcement", 0, UUID_LEN, 0, UUID_LEN)
                    }
                };
                let payload = n
                    .payload
                    .canonical_json()
                    .map_or(meshuptime_domain::notify::MAX_PAYLOAD_BYTES, |j| j.len());
                // Every row writes every column, `announcement_id` (schema 7) included.
                let columns = text("channel_id", UUID_LEN)
                    + text("source_kind", source_kind.len())
                    + text("incident_id", incident)
                    + text("event_id", event)
                    + text("request_id", request)
                    + text("announcement_id", announcement)
                    + text("notify_on", n.on.as_str().len())
                    + text("monitor_ids", json_strings(n.monitor_ids.len(), UUID_LEN))
                    + int("created_at_ms")
                    + text("created_by_node", UUID_LEN)
                    + text("payload", payload);
                row("notification_outbox", HASH_LEN, columns)
            }
            AlertingWrite::InsertAttempt(a) => {
                let columns = text("notification_id", HASH_LEN)
                    + text("node_id", UUID_LEN)
                    + int("at_ms")
                    + text("outcome", a.outcome.as_str().len())
                    + text("detail", a.detail.len())
                    + int("retry_after_ms");
                row("notification_attempts", UUID_LEN, columns)
            }
            AlertingWrite::PutNodeNotifiers(n) => {
                let refs: usize = n.refs.iter().map(String::len).sum();
                let refs_json = 2 + refs + 3 * n.refs.len();
                let columns = text("refs", refs_json) + int("email") + int("updated_at_ms");
                row("node_notifiers", UUID_LEN, columns)
            }
        }
    }

    /// For an identity row, the key its first event carries.
    fn identity_key(&self) -> Option<(&'static str, String)> {
        match self {
            AlertingWrite::InsertIncident(i) => Some(("incident", i.incident_id.to_string())),
            AlertingWrite::InsertDoc(d) => Some(("doc", d.doc_id.to_string())),
            _ => None,
        }
    }

    /// For an event, the key of the identity row it belongs to.
    fn event_key(&self) -> Option<(&'static str, String)> {
        match self {
            AlertingWrite::InsertIncidentEvent(e) => Some(("incident", e.incident_id.to_string())),
            AlertingWrite::InsertDocEvent(e) => Some(("doc", e.doc_id.to_string())),
            _ => None,
        }
    }
}

/// Rejects a row the domain would refuse to read back.
fn validate_write(w: &AlertingWrite) -> Result<(), String> {
    match w {
        AlertingWrite::InsertIncident(_) | AlertingWrite::InsertDoc(_) => Ok(()),
        AlertingWrite::InsertIncidentEvent(e) => {
            if !e.clock.is_valid() {
                return Err("incident event clock out of range".into());
            }
            // Round trip through the reader's own parser: nothing written can fail on read.
            match IncidentChange::parse(e.change.kind(), &e.change.value()) {
                Ok(parsed) if parsed == e.change => Ok(()),
                Ok(_) => Err("incident event is not in canonical form".into()),
                Err(err) => Err(err.to_string()),
            }
        }
        AlertingWrite::InsertDocEvent(e) => {
            if !e.clock.is_valid() {
                return Err("config document event clock out of range".into());
            }
            match DocChange::parse(e.change.kind(), &e.change.value()) {
                Ok(parsed) if parsed == e.change => Ok(()),
                Ok(_) => Err("config document event is not in canonical form".into()),
                Err(err) => Err(err.to_string()),
            }
        }
        AlertingWrite::InsertNotification(n) => validate_notification(n),
        AlertingWrite::InsertAttempt(a) => a.validate().map_err(|e| e.to_string()),
        AlertingWrite::PutNodeNotifiers(n) => n.validate().map_err(|e| e.to_string()),
    }
}

/// A notification read back must be the one its source and channel derive. An announcement's
/// notification, and only it, is `announcement`, names no monitor and links no incident.
pub fn validate_notification(n: &Notification) -> Result<(), String> {
    if n.notification_id != notification_id(&n.source, n.channel_id) {
        return Err("notification id is not derived from its source and channel".into());
    }
    let announcement = matches!(n.source, NotificationSource::Announcement { .. });
    if announcement != (n.on == NotifyOn::Announcement)
        || announcement != (n.payload.status == NotifyOn::Announcement)
    {
        return Err("only an announcement's notification is an announcement".into());
    }
    if announcement && (!n.monitor_ids.is_empty() || n.payload.incident_id.is_some()) {
        return Err("an announcement's notification names no monitor or incident".into());
    }
    if n.monitor_ids.len() > MAX_MONITORS {
        return Err(format!(
            "a notification names at most {MAX_MONITORS} monitors"
        ));
    }
    let json = n.payload.canonical_json().map_err(|e| e.to_string())?;
    match Payload::parse_canonical(&json) {
        Ok(p) if p == n.payload => Ok(()),
        Ok(_) => Err("notification payload is not in canonical form".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// At most [`MAX_ALERTING_BATCH`] writes and [`MAX_ALERTING_BATCH_BYTES`] estimated bytes,
/// every row valid.
pub fn validate_alerting_batch(writes: &[AlertingWrite]) -> Result<(), StorageError> {
    if writes.len() > MAX_ALERTING_BATCH {
        return Err(StorageError::Rejected(format!(
            "an alerting batch has at most {MAX_ALERTING_BATCH} writes"
        )));
    }
    let bytes: usize = writes.iter().map(AlertingWrite::estimated_bytes).sum();
    if bytes > MAX_ALERTING_BATCH_BYTES {
        return Err(StorageError::Rejected(format!(
            "an alerting batch is at most {MAX_ALERTING_BATCH_BYTES} estimated bytes, this one is {bytes}"
        )));
    }
    for w in writes {
        validate_write(w).map_err(StorageError::Rejected)?;
    }
    Ok(())
}

/// Packs writes into batches that pass [`validate_alerting_batch`]. An identity row and the
/// first event of that incident or document after it always share a batch, wherever the
/// event sits in `writes` (it is moved up next to its identity); every other write keeps its
/// order. Fails with `Rejected` when such a pair, or any single write, cannot fit one batch:
/// it is never split.
pub fn pack_alerting(writes: Vec<AlertingWrite>) -> Result<Vec<Vec<AlertingWrite>>, StorageError> {
    // Pair each identity with the first unclaimed matching event after it.
    let mut partner: Vec<Option<usize>> = vec![None; writes.len()];
    let mut claimed = vec![false; writes.len()];
    for (i, w) in writes.iter().enumerate() {
        let Some(key) = w.identity_key() else {
            continue;
        };
        let found = (i + 1..writes.len())
            .find(|&j| !claimed[j] && writes[j].event_key().is_some_and(|k| k == key));
        if let Some(j) = found {
            claimed[j] = true;
            partner[i] = Some(j);
        }
    }
    let mut slots: Vec<Option<AlertingWrite>> = writes.into_iter().map(Some).collect();
    let mut units: Vec<Vec<AlertingWrite>> = Vec::new();
    for i in 0..slots.len() {
        let Some(w) = slots[i].take() else {
            continue;
        };
        let mut unit = vec![w];
        if let Some(event) = partner[i].and_then(|j| slots[j].take()) {
            unit.push(event);
        }
        units.push(unit);
    }
    let mut batches: Vec<Vec<AlertingWrite>> = Vec::new();
    let mut bytes = 0usize;
    for unit in units {
        let cost: usize = unit.iter().map(AlertingWrite::estimated_bytes).sum();
        if unit.len() > MAX_ALERTING_BATCH || cost > MAX_ALERTING_BATCH_BYTES {
            return Err(StorageError::Rejected(format!(
                "{} writes that must share a batch are {cost} estimated bytes, over the batch limit",
                unit.len()
            )));
        }
        match batches.last_mut() {
            Some(batch)
                if batch.len() + unit.len() <= MAX_ALERTING_BATCH
                    && bytes + cost <= MAX_ALERTING_BATCH_BYTES =>
            {
                batch.extend(unit);
                bytes += cost;
            }
            _ => {
                batches.push(unit);
                bytes = cost;
            }
        }
    }
    Ok(batches)
}

/// A config document and its winning `set`: the event with the greatest `(clock_ms,
/// event_id)` among its `set` events. `head` is `None` when the document is deleted (any
/// `deleted` event, whatever its clock) or has no `set` yet.
///
/// The Corrosion store computes it in SQL from the stored rows and the memory store in Rust;
/// both agree with [`meshuptime_domain::config_doc::reduce_doc`] on valid rows (the contract
/// checks it). A head row that fails validation makes the document unreadable on every node
/// alike, rather than falling back to an older event: the head is the only way pages and
/// announcements are read, so every node agrees on each one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocHead {
    pub identity: ConfigDocIdentity,
    pub head: Option<ConfigDocEvent>,
    pub deleted: bool,
}

/// Identity rows of one document type and the events of those documents. The tables are
/// insert-only, so any new row changes a count: a cheap probe for "reload the heads".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DocCounts {
    pub docs: u64,
    pub events: u64,
}

#[async_trait]
pub trait AlertingState: Send + Sync + 'static {
    /// Commits every write atomically; `Rejected` (nothing written) when a row is invalid or
    /// the batch is over a limit. `applied` is false when every row already existed.
    async fn apply_alerting(&self, writes: &[AlertingWrite]) -> Result<WriteReceipt, StorageError>;

    async fn incident(
        &self,
        id: IncidentId,
    ) -> Result<Option<Loaded<IncidentIdentity>>, StorageError>;
    /// Identity rows in ascending raw `incident_id` order, strictly after `after` (the
    /// `last_key` of the previous page).
    async fn incidents(
        &self,
        after: Option<String>,
        limit: u32,
    ) -> Result<KeysetPage<IncidentIdentity, String>, StorageError>;
    /// Every event of the given incidents, by incident, clock, event id.
    async fn incident_events(
        &self,
        incidents: &[IncidentId],
    ) -> Result<Vec<Loaded<IncidentEvent>>, StorageError>;
    /// Events strictly after `after` (a `(created_at_ms, event_id)` position; `None` is the
    /// start), ordered by `(created_at_ms, event_id)`, at most `limit`. Resume a scan with
    /// the position of its last row, which advances even when many rows share one
    /// `created_at_ms`. A poller that wants an overlap with an earlier scan passes
    /// `Some((t, the smallest possible id))` (the nil UUID) to include every event from `t` on.
    async fn incident_events_since(
        &self,
        after: Option<(i64, IncidentEventId)>,
        limit: u32,
    ) -> Result<Vec<Loaded<IncidentEvent>>, StorageError>;

    /// Identity rows of one type, by id.
    async fn config_docs(
        &self,
        doc_type: DocType,
    ) -> Result<Vec<Loaded<ConfigDocIdentity>>, StorageError>;
    /// Every event of the given documents, by document, clock, event id.
    async fn config_doc_events(
        &self,
        docs: &[ConfigDocId],
    ) -> Result<Vec<Loaded<ConfigDocEvent>>, StorageError>;
    /// Every document of one type with its head, by id: O(documents) rows, however long their
    /// histories.
    async fn config_doc_heads(
        &self,
        doc_type: DocType,
    ) -> Result<Vec<Loaded<DocHead>>, StorageError>;
    /// One document with its head; `None` when it is unknown or of another type (a document is
    /// only ever read through its own type).
    async fn config_doc_head(
        &self,
        doc_type: DocType,
        id: ConfigDocId,
    ) -> Result<Option<Loaded<DocHead>>, StorageError>;
    async fn config_doc_counts(&self, doc_type: DocType) -> Result<DocCounts, StorageError>;

    /// Outbox rows strictly after `after` (a `(created_at_ms, notification_id)` position;
    /// `None` is the start), ordered by `(created_at_ms, notification_id)`, at most `limit`.
    /// Resume and overlap as for [`AlertingState::incident_events_since`], with 32 zeros as
    /// the smallest id.
    async fn notifications_since(
        &self,
        after: Option<(i64, NotificationId)>,
        limit: u32,
    ) -> Result<Vec<Loaded<Notification>>, StorageError>;
    /// Outbox rows strictly before `before` (a `(created_at_ms, notification_id)` position;
    /// `None` is the end), newest first: ordered by `(created_at_ms, notification_id)`
    /// descending, at most `limit`. Resume with the position of the last row read.
    async fn notifications_before(
        &self,
        before: Option<(i64, NotificationId)>,
        limit: u32,
    ) -> Result<Vec<Loaded<Notification>>, StorageError>;
    async fn notification(
        &self,
        id: &NotificationId,
    ) -> Result<Option<Loaded<Notification>>, StorageError>;
    /// Every attempt of the given notifications, by notification, time, attempt id.
    async fn attempts(&self, ids: &[NotificationId]) -> Result<Vec<Loaded<Attempt>>, StorageError>;

    /// Every node's row, by node id.
    async fn node_notifiers(&self) -> Result<Vec<Loaded<NodeNotifiers>>, StorageError>;
}

#[cfg(test)]
mod tests {
    use super::AlertingWrite::*;
    use super::*;
    use crate::contract::*;
    use meshuptime_domain::config_doc::MAX_DOC_BYTES;

    fn set_event(n: u128, bytes: usize) -> AlertingWrite {
        InsertDocEvent(doc_event(n, 1, 100, DocChange::Set("x".repeat(bytes))))
    }

    #[test]
    fn batches_are_bounded_by_count_and_bytes() {
        let small: Vec<_> = (0..16)
            .map(|i| PutNodeNotifiers(node_notifiers(i, &[], false, 1)))
            .collect();
        assert!(validate_alerting_batch(&small).is_ok());
        let mut over = small.clone();
        over.push(PutNodeNotifiers(node_notifiers(99, &[], false, 1)));
        assert!(validate_alerting_batch(&over).is_err());
        // One largest document event fits alone; two do not fit together.
        assert!(validate_alerting_batch(&[set_event(1, MAX_DOC_BYTES)]).is_ok());
        assert!(
            validate_alerting_batch(&[set_event(1, MAX_DOC_BYTES), set_event(2, MAX_DOC_BYTES)])
                .is_err()
        );
    }

    #[test]
    fn an_identity_and_its_first_event_always_travel_together() {
        // A document identity followed by its largest event: they must share a batch even
        // when the batch before them has room for only one.
        let filler = set_event(10, 4_000);
        let identity = InsertDoc(doc_identity(1, DocType::Channel));
        let first = set_event(11, MAX_DOC_BYTES);
        let batches = pack_alerting(vec![filler.clone(), identity.clone(), first.clone()]).unwrap();
        assert_eq!(batches, vec![vec![filler], vec![identity, first]]);
        for b in &batches {
            assert!(validate_alerting_batch(b).is_ok());
        }
        // An event of a different document is not glued.
        let other = InsertDocEvent(doc_event(12, 2, 100, DocChange::Deleted));
        let batches =
            pack_alerting(vec![InsertDoc(doc_identity(1, DocType::Channel)), other]).unwrap();
        assert_eq!(batches.len(), 1);
    }

    #[test]
    fn packing_keeps_order_and_respects_the_count() {
        let writes: Vec<_> = (0..40)
            .map(|i| InsertIncident(incident_identity(i, None)))
            .collect();
        let batches = pack_alerting(writes.clone()).unwrap();
        assert!(batches.iter().all(|b| validate_alerting_batch(b).is_ok()));
        assert_eq!(batches.concat(), writes);
        assert!(pack_alerting(vec![]).unwrap().is_empty());
    }

    #[test]
    fn invalid_rows_are_rejected_not_truncated() {
        // A change whose value would exceed the domain's budget fails the round trip.
        let big = IncidentChange::Update(meshuptime_domain::incident::Update {
            status: meshuptime_domain::incident::Progress::Identified,
            message: "m".repeat(1_500),
            impact: None,
            monitors: Some((0..20).map(monitor_id).collect()),
        });
        let e = incident_event(1, 1, 100, big);
        assert!(IncidentChange::parse(e.change.kind(), &e.change.value()).is_err());
        assert!(validate_alerting_batch(&[InsertIncidentEvent(e)]).is_err());
        let mut bad_clock = incident_event(2, 1, 100, IncidentChange::Confirmed);
        bad_clock.clock = meshuptime_domain::time::RevisionClock(-1);
        assert!(validate_alerting_batch(&[InsertIncidentEvent(bad_clock)]).is_err());
        let bad_doc = doc_event(3, 1, 100, DocChange::Set("x".repeat(MAX_DOC_BYTES + 1)));
        assert!(validate_alerting_batch(&[InsertDocEvent(bad_doc)]).is_err());
        let mut n = notification(1, 1, 100);
        n.payload.title = String::new();
        assert!(validate_alerting_batch(&[InsertNotification(n)]).is_err());
        let mut many = notification(2, 1, 100);
        many.monitor_ids = (0..21).map(monitor_id).collect();
        assert!(validate_alerting_batch(&[InsertNotification(many)]).is_err());
        let refs = node_notifiers(1, &["BAD"], false, 1);
        assert!(validate_alerting_batch(&[PutNodeNotifiers(refs)]).is_err());
    }

    #[test]
    fn identities_and_first_events_travel_together_in_any_order() {
        // Identities first, events after (not adjacent), under a budget that forces a split.
        let big = |n: u128, doc: u128| {
            InsertDocEvent(doc_event(n, doc, 100, DocChange::Set("x".repeat(3_000))))
        };
        let (i1, i2) = (
            InsertDoc(doc_identity(1, DocType::Channel)),
            InsertDoc(doc_identity(2, DocType::Channel)),
        );
        let (e1, e2) = (big(11, 1), big(12, 2));
        let batches = pack_alerting(vec![i1.clone(), i2.clone(), e1.clone(), e2.clone()]).unwrap();
        let together = |id: &AlertingWrite, ev: &AlertingWrite| {
            batches.iter().any(|b| b.contains(id) && b.contains(ev))
        };
        assert!(together(&i1, &e1), "{batches:?}");
        assert!(together(&i2, &e2), "{batches:?}");
        assert_eq!(batches.concat().len(), 4);
        // The same for incidents, with a later event of the same incident left in place.
        let inc = InsertIncident(incident_identity(1, None));
        let first = InsertIncidentEvent(incident_event(21, 1, 100, IncidentChange::Confirmed));
        let second = InsertIncidentEvent(incident_event(22, 1, 200, IncidentChange::Acknowledged));
        let filler = big(30, 9);
        let batches = pack_alerting(vec![
            filler.clone(),
            inc.clone(),
            filler.clone(),
            first.clone(),
            second.clone(),
        ])
        .unwrap();
        assert!(
            batches
                .iter()
                .any(|b| b.contains(&inc) && b.contains(&first))
        );
        // A later event of the same incident is not pulled along: order is kept otherwise.
        assert_eq!(batches.concat().len(), 5);
    }

    #[test]
    fn a_pair_that_cannot_fit_one_batch_is_an_error_not_a_split() {
        let identity = InsertDoc(doc_identity(1, DocType::Channel));
        // The largest valid pair fits one batch.
        assert!(pack_alerting(vec![identity.clone(), set_event(11, MAX_DOC_BYTES)]).is_ok());
        // An event beyond the document limit cannot, and packing does not split the pair.
        let too_big = pack_alerting(vec![identity, set_event(11, 6_000)]);
        assert!(
            matches!(too_big, Err(StorageError::Rejected(_))),
            "{:?}",
            too_big.map(|b| b.len())
        );
    }
}
