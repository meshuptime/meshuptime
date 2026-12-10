//! Config documents: an identity row plus append-only `set`/`deleted` events, the latest
//! `set` by `(clock, event_id)` winning (design Part A §A4). The JSON's own validation
//! belongs to its type (`ChannelSpec`, status pages), not to `DocChange`.

use crate::ids::{ConfigDocEventId, ConfigDocId, NodeId, OperationId, PrincipalId};
use crate::monitor::Author;
use crate::time::{RevisionClock, TimestampMs};

/// A set value is at most this many bytes (the canonical JSON of the document).
pub const MAX_DOC_BYTES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigDocError {
    #[error("invalid config document: {0}")]
    Invalid(String),
}

fn bad(m: impl Into<String>) -> ConfigDocError {
    ConfigDocError::Invalid(m.into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DocType {
    Channel,
    StatusPage,
    Announcement,
}

impl DocType {
    /// Every type: a document id belongs to exactly one.
    pub const ALL: [DocType; 3] = [DocType::Channel, DocType::StatusPage, DocType::Announcement];

    pub const fn as_str(&self) -> &'static str {
        match self {
            DocType::Channel => "channel",
            DocType::StatusPage => "status_page",
            DocType::Announcement => "announcement",
        }
    }

    pub fn parse(s: &str) -> Result<DocType, ConfigDocError> {
        match s {
            "channel" => Ok(DocType::Channel),
            "status_page" => Ok(DocType::StatusPage),
            "announcement" => Ok(DocType::Announcement),
            _ => Err(bad(format!("unknown document type {s:?}"))),
        }
    }
}

/// The identity row: written once, never deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigDocIdentity {
    pub doc_id: ConfigDocId,
    pub doc_type: DocType,
    pub created_at: TimestampMs,
    pub created_by_node: NodeId,
    pub created_by: PrincipalId,
    pub created_op: Option<OperationId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocChange {
    /// The whole canonical JSON of the document.
    Set(String),
    Deleted,
}

impl DocChange {
    pub const fn kind(&self) -> &'static str {
        match self {
            DocChange::Set(_) => "set",
            DocChange::Deleted => "deleted",
        }
    }

    /// The stored value column: the JSON, or `{}` for a deletion.
    pub fn value(&self) -> String {
        match self {
            DocChange::Set(json) => json.clone(),
            DocChange::Deleted => "{}".to_string(),
        }
    }

    pub fn parse(kind: &str, value: &str) -> Result<DocChange, ConfigDocError> {
        match kind {
            "set" if !value.is_empty() && value.len() <= MAX_DOC_BYTES => {
                Ok(DocChange::Set(value.to_string()))
            }
            "set" => Err(bad(format!("set value must be 1-{MAX_DOC_BYTES} bytes"))),
            "deleted" if value == "{}" => Ok(DocChange::Deleted),
            "deleted" => Err(bad("deleted value must be {}")),
            _ => Err(bad(format!("unknown change kind {kind:?}"))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfigDocEvent {
    pub event_id: ConfigDocEventId,
    pub doc_id: ConfigDocId,
    pub clock: RevisionClock,
    pub change: DocChange,
    pub author: Author,
    pub created_at: TimestampMs,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocState {
    /// No events.
    Missing,
    /// `event_id` of the winning set is what the API uses as its ETag.
    Live {
        json: String,
        event_id: ConfigDocEventId,
        clock: RevisionClock,
    },
    /// Terminal: any deletion wins, whatever the order.
    Deleted,
}

/// Reduces a document's events: any `Deleted` makes it `Deleted`; otherwise the latest `Set`
/// by `(clock, event_id)` wins.
pub fn reduce_doc(events: &[ConfigDocEvent]) -> DocState {
    if events.iter().any(|e| e.change == DocChange::Deleted) {
        return DocState::Deleted;
    }
    events
        .iter()
        .filter_map(|e| match &e.change {
            DocChange::Set(json) => Some((e.clock, e.event_id, json)),
            DocChange::Deleted => None,
        })
        .max_by_key(|(clock, id, _)| (*clock, *id))
        .map_or(DocState::Missing, |(clock, event_id, json)| {
            DocState::Live {
                json: json.clone(),
                event_id,
                clock,
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn ev(n: u128, clock: i64, change: DocChange) -> ConfigDocEvent {
        ConfigDocEvent {
            event_id: ConfigDocEventId::from_uuid(Uuid::from_u128(n)),
            doc_id: ConfigDocId::from_uuid(Uuid::from_u128(1)),
            clock: RevisionClock(clock),
            change,
            author: Author {
                node_id: crate::ids::NodeId::from_uuid(Uuid::from_u128(7)),
                principal: crate::ids::PrincipalId::cli(),
            },
            created_at: TimestampMs(clock),
        }
    }

    #[test]
    fn doc_type_round_trips() {
        for t in DocType::ALL {
            assert_eq!(DocType::parse(t.as_str()).unwrap(), t);
        }
        assert_eq!(DocType::Announcement.as_str(), "announcement");
        assert_eq!(DocType::StatusPage.as_str(), "status_page");
        assert!(DocType::parse("page").is_err());
    }

    #[test]
    fn doc_type_all_lists_every_variant() {
        // The match is exhaustive: a new variant fails to compile here until it is listed.
        let listed = [DocType::Channel, DocType::StatusPage, DocType::Announcement];
        for t in listed {
            match t {
                DocType::Channel | DocType::StatusPage | DocType::Announcement => {}
            }
            assert!(DocType::ALL.contains(&t), "{t:?} is missing from ALL");
        }
        assert_eq!(DocType::ALL.len(), listed.len());
    }

    #[test]
    fn change_columns_round_trip_and_are_bounded() {
        let set = DocChange::Set(r#"{"a":1}"#.into());
        assert_eq!((set.kind(), set.value().as_str()), ("set", r#"{"a":1}"#));
        assert_eq!(DocChange::parse("set", &set.value()).unwrap(), set);
        let del = DocChange::Deleted;
        assert_eq!((del.kind(), del.value().as_str()), ("deleted", "{}"));
        assert_eq!(DocChange::parse("deleted", "{}").unwrap(), del);
        assert!(DocChange::parse("deleted", r#"{"a":1}"#).is_err());
        assert!(DocChange::parse("renamed", "{}").is_err());
        let big = format!("\"{}\"", "x".repeat(MAX_DOC_BYTES));
        assert!(DocChange::parse("set", &big).is_err());
        assert!(DocChange::parse("set", &"x".repeat(MAX_DOC_BYTES)).is_ok());
        assert!(DocChange::parse("set", "").is_err());
    }

    #[test]
    fn reduce_doc_table() {
        assert_eq!(reduce_doc(&[]), DocState::Missing);
        let a = ev(1, 10, DocChange::Set("a".into()));
        let b = ev(2, 20, DocChange::Set("b".into()));
        let b_tie = ev(3, 20, DocChange::Set("c".into()));
        let d_early = ev(4, 5, DocChange::Deleted);
        let live = |e: &ConfigDocEvent, j: &str| DocState::Live {
            json: j.into(),
            event_id: e.event_id,
            clock: e.clock,
        };
        assert_eq!(reduce_doc(std::slice::from_ref(&a)), live(&a, "a"));
        assert_eq!(reduce_doc(&[b.clone(), a.clone()]), live(&b, "b"));
        assert_eq!(
            reduce_doc(&[b.clone(), b_tie.clone(), a.clone()]),
            live(&b_tie, "c")
        );
        // Deletion is terminal whatever the order.
        assert_eq!(
            reduce_doc(&[a.clone(), d_early.clone(), b.clone()]),
            DocState::Deleted
        );
        assert_eq!(reduce_doc(&[d_early]), DocState::Deleted);
    }
}
