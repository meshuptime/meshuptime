//! The live notification channels, as this node reads them: config documents of type
//! `channel` whose latest state is a parsable `set`. Shared by the outbox, the dispatcher and
//! (later) the channel API.

use crate::errors::{AppError, read_error};
use meshuptime_domain::config_doc::{
    ConfigDocEvent, ConfigDocIdentity, DocState, DocType, reduce_doc,
};
use meshuptime_domain::ids::{ConfigDocEventId, ConfigDocId};
use meshuptime_domain::notify::ChannelSpec;
use meshuptime_domain::time::TimestampMs;
use meshuptime_observability::names::REPLICATED_ROWS_INVALID_TOTAL;
use meshuptime_storage::AlertingState;
use std::collections::BTreeMap;

/// Documents whose events one storage read fetches.
const DOC_CHUNK: usize = 200;

/// Every channel document with all its events (deleted ones included), invalid rows skipped
/// and counted.
pub async fn load_channel_events(
    store: &dyn AlertingState,
) -> Result<Vec<(ConfigDocIdentity, Vec<ConfigDocEvent>)>, AppError> {
    let invalid = |table: &'static str| {
        metrics::counter!(REPLICATED_ROWS_INVALID_TOTAL, "table" => table).increment(1);
    };
    let mut docs: Vec<ConfigDocIdentity> = Vec::new();
    for row in store
        .config_docs(DocType::Channel)
        .await
        .map_err(read_error)?
    {
        match row {
            Ok(doc) => docs.push(doc),
            Err(bad) => {
                tracing::warn!(table = bad.table, key = %bad.key, reason = %bad.reason, "skipping an invalid config document");
                invalid("config_docs");
            }
        }
    }
    let mut events: BTreeMap<ConfigDocId, Vec<ConfigDocEvent>> = BTreeMap::new();
    for chunk in docs
        .iter()
        .map(|d| d.doc_id)
        .collect::<Vec<_>>()
        .chunks(DOC_CHUNK)
    {
        for row in store.config_doc_events(chunk).await.map_err(read_error)? {
            match row {
                Ok(e) => events.entry(e.doc_id).or_default().push(e),
                Err(bad) => {
                    tracing::warn!(table = bad.table, key = %bad.key, reason = %bad.reason, "skipping an invalid config document event");
                    invalid("config_doc_events");
                }
            }
        }
    }
    Ok(docs
        .into_iter()
        .map(|doc| {
            let events = events.remove(&doc.doc_id).unwrap_or_default();
            (doc, events)
        })
        .collect())
}

/// A document's live channel: the id of the event that set it (its ETag), when that event
/// was written and the parsed spec. `None` for a deleted or missing document, and for one
/// that no longer parses (counted and logged, never fatal).
pub(crate) fn live_channel(
    doc: &ConfigDocIdentity,
    events: &[ConfigDocEvent],
) -> Option<(ConfigDocEventId, TimestampMs, ChannelSpec)> {
    let DocState::Live { json, event_id, .. } = reduce_doc(events) else {
        return None;
    };
    match ChannelSpec::parse_canonical(&json) {
        Ok(spec) => {
            let at = events
                .iter()
                .find(|e| e.event_id == event_id)
                .map_or(doc.created_at, |e| e.created_at);
            Some((event_id, at, spec))
        }
        Err(error) => {
            tracing::warn!(doc = %doc.doc_id, %error, "skipping a channel that does not parse");
            metrics::counter!(REPLICATED_ROWS_INVALID_TOTAL, "table" => "config_doc_events")
                .increment(1);
            None
        }
    }
}

/// Every live channel: its identity row, the id of the event that set it (its ETag) and its
/// parsed spec. Deleted documents and documents that no longer parse are skipped (the latter
/// counted, never fatal).
pub async fn load_live_channels(
    store: &dyn AlertingState,
) -> Result<Vec<(ConfigDocIdentity, ConfigDocEventId, ChannelSpec)>, AppError> {
    Ok(load_channel_events(store)
        .await?
        .into_iter()
        .filter_map(|(doc, events)| {
            live_channel(&doc, &events).map(|(etag, _, spec)| (doc, etag, spec))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use meshuptime_domain::config_doc::DocChange;
    use meshuptime_domain::notify::{ChannelTarget, MonitorSelector, default_events};
    use meshuptime_storage::AlertingWrite::{InsertDoc, InsertDocEvent};
    use meshuptime_storage::contract::{doc_event, doc_identity};
    use meshuptime_storage::memory::MemoryStore;

    fn spec(name: &str) -> ChannelSpec {
        ChannelSpec {
            name: name.into(),
            enabled: true,
            target: ChannelTarget::Webhook {
                url: "https://example.com/hook".into(),
                secret_ref: None,
            },
            monitors: MonitorSelector::All,
            events: default_events(),
        }
    }

    #[tokio::test]
    async fn live_channels_skip_deleted_and_unparsable_documents() {
        let store = MemoryStore::new();
        let set = |n: u128, doc: u128, clock: i64, json: String| {
            InsertDocEvent(doc_event(n, doc, clock, DocChange::Set(json)))
        };
        let a = spec("a").canonical_json().unwrap();
        let writes = vec![
            // 1: live, the later set wins.
            InsertDoc(doc_identity(1, DocType::Channel)),
            set(11, 1, 10, spec("old").canonical_json().unwrap()),
            set(12, 1, 20, a.clone()),
            // 2: deleted.
            InsertDoc(doc_identity(2, DocType::Channel)),
            set(21, 2, 10, a.clone()),
            InsertDocEvent(doc_event(22, 2, 5, DocChange::Deleted)),
            // 3: does not parse.
            InsertDoc(doc_identity(3, DocType::Channel)),
            set(31, 3, 10, "{\"nope\":1}".into()),
            // 4: another document type.
            InsertDoc(doc_identity(4, DocType::StatusPage)),
            set(41, 4, 10, a),
        ];
        for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
            store.apply_alerting(&batch).await.unwrap();
        }
        let live = load_live_channels(&store).await.unwrap();
        assert_eq!(live.len(), 1);
        let (doc, etag, channel) = &live[0];
        assert_eq!(doc.doc_id, meshuptime_storage::contract::doc_id(1));
        assert_eq!(
            etag.as_uuid(),
            uuid::Uuid::from_u128(12),
            "the winning set's event id is the etag"
        );
        assert_eq!(channel.name, "a");
    }
}
