//! Row ⇄ domain mapping for incidents, config documents, notifications and node notifiers.
//! A child of `map`, so it shares `Cols` and the helpers there.

use super::{Cols, checked_str, op_from_text};
use corrosion_client::{Row, SqlValue};
use meshuptime_domain::config_doc::{ConfigDocEvent, ConfigDocIdentity, DocChange, DocType};
use meshuptime_domain::ids::{MonitorId, NotificationId};
use meshuptime_domain::incident::{IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind};
use meshuptime_domain::monitor::Author;
use meshuptime_domain::notify::{
    Attempt, NodeNotifiers, Notification, NotificationSource, NotifyOn, Outcome, Payload,
};
use meshuptime_domain::time::{RevisionClock, TimestampMs};
use meshuptime_storage::{
    DocCounts, DocHead, InvalidRow, Loaded, StorageError, validate_notification,
};

fn clock(c: &Cols<'_>) -> Result<RevisionClock, InvalidRow> {
    let clock = RevisionClock(c.int("clock_ms")?);
    if clock.is_valid() {
        Ok(clock)
    } else {
        Err(c.err("clock_ms out of range"))
    }
}

fn author(c: &Cols<'_>) -> Result<Author, InvalidRow> {
    Ok(Author {
        node_id: c.parse("author_node")?,
        principal: c.principal("author_principal")?,
    })
}

fn json_texts(c: &Cols<'_>, column: &str) -> Result<Vec<String>, InvalidRow> {
    serde_json::from_str(&c.text(column)?)
        .map_err(|_| c.err(format!("{column} is not a JSON array")))
}

fn json_array_text(items: &[String]) -> String {
    serde_json::to_string(items).unwrap_or_else(|_| "[]".to_string())
}

pub fn incident_from_row(row: &Row) -> Loaded<IncidentIdentity> {
    let c = Cols::new(row, "incidents", "incident_id");
    Ok(IncidentIdentity {
        incident_id: c.parse("incident_id")?,
        kind: IncidentKind::parse(&c.text("kind")?).map_err(|e| c.err(e.to_string()))?,
        monitor_id: c.parse_opt("monitor_id")?,
        opened_at: TimestampMs(c.int("opened_at_ms")?),
        created_by_node: c.parse("created_by_node")?,
        created_by: c.principal("created_by_principal")?,
        created_op: op_from_text(&c, "created_op_id")?,
    })
}

pub fn incident_params(i: &IncidentIdentity) -> Vec<SqlValue> {
    vec![
        i.incident_id.to_string().into(),
        i.kind.as_str().into(),
        i.monitor_id
            .map_or_else(String::new, |m| m.to_string())
            .into(),
        i.opened_at.0.into(),
        i.created_by_node.to_string().into(),
        i.created_by.as_str().into(),
        i.created_op
            .as_ref()
            .map_or_else(String::new, |o| o.as_str().to_string())
            .into(),
    ]
}

pub fn incident_event_from_row(row: &Row) -> Loaded<IncidentEvent> {
    let c = Cols::new(row, "incident_events", "event_id");
    let change = IncidentChange::parse(&c.text("kind")?, &c.text("value")?)
        .map_err(|e| c.err(e.to_string()))?;
    Ok(IncidentEvent {
        event_id: c.parse("event_id")?,
        incident_id: c.parse("incident_id")?,
        clock: clock(&c)?,
        change,
        author: author(&c)?,
        created_at: TimestampMs(c.int("created_at_ms")?),
    })
}

pub fn incident_event_params(e: &IncidentEvent) -> Vec<SqlValue> {
    vec![
        e.event_id.to_string().into(),
        e.incident_id.to_string().into(),
        e.clock.0.into(),
        e.change.kind().into(),
        e.change.value().into(),
        e.author.node_id.to_string().into(),
        e.author.principal.as_str().into(),
        e.created_at.0.into(),
    ]
}

pub fn config_doc_from_row(row: &Row) -> Loaded<ConfigDocIdentity> {
    let c = Cols::new(row, "config_docs", "doc_id");
    Ok(ConfigDocIdentity {
        doc_id: c.parse("doc_id")?,
        doc_type: DocType::parse(&c.text("doc_type")?).map_err(|e| c.err(e.to_string()))?,
        created_at: TimestampMs(c.int("created_at_ms")?),
        created_by_node: c.parse("created_by_node")?,
        created_by: c.principal("created_by_principal")?,
        created_op: op_from_text(&c, "created_op_id")?,
    })
}

pub fn config_doc_params(d: &ConfigDocIdentity) -> Vec<SqlValue> {
    vec![
        d.doc_id.to_string().into(),
        d.doc_type.as_str().into(),
        d.created_at.0.into(),
        d.created_by_node.to_string().into(),
        d.created_by.as_str().into(),
        d.created_op
            .as_ref()
            .map_or_else(String::new, |o| o.as_str().to_string())
            .into(),
    ]
}

pub fn config_doc_event_from_row(row: &Row) -> Loaded<ConfigDocEvent> {
    let c = Cols::new(row, "config_doc_events", "event_id");
    let change =
        DocChange::parse(&c.text("kind")?, &c.text("value")?).map_err(|e| c.err(e.to_string()))?;
    Ok(ConfigDocEvent {
        event_id: c.parse("event_id")?,
        doc_id: c.parse("doc_id")?,
        clock: clock(&c)?,
        change,
        author: author(&c)?,
        created_at: TimestampMs(c.int("created_at_ms")?),
    })
}

pub fn config_doc_event_params(e: &ConfigDocEvent) -> Vec<SqlValue> {
    vec![
        e.event_id.to_string().into(),
        e.doc_id.to_string().into(),
        e.clock.0.into(),
        e.change.kind().into(),
        e.change.value().into(),
        e.author.node_id.to_string().into(),
        e.author.principal.as_str().into(),
        e.created_at.0.into(),
    ]
}

/// A `CONFIG_DOC_HEAD(S)` row. A deleted document has no head, whatever its `set`s hold; a
/// head that fails validation makes the whole row invalid (the document is unreadable, as it
/// is on every node), never an older event.
pub fn config_doc_head_from_row(row: &Row) -> Loaded<DocHead> {
    let identity = config_doc_from_row(row)?;
    let c = Cols::new(row, "config_doc_events", "head_event_id");
    let deleted = c.int("deleted")? != 0;
    let event_id: Option<String> = row.get("head_event_id").map_err(|e| c.err(e.to_string()))?;
    let head = if deleted || event_id.is_none() {
        None
    } else {
        let change = DocChange::parse(&c.text("head_kind")?, &c.text("head_value")?)
            .map_err(|e| c.err(e.to_string()))?;
        let clock = RevisionClock(c.int("head_clock_ms")?);
        if !clock.is_valid() {
            return Err(c.err("head_clock_ms out of range"));
        }
        Some(ConfigDocEvent {
            event_id: c.parse("head_event_id")?,
            doc_id: identity.doc_id,
            clock,
            change,
            author: Author {
                node_id: c.parse("head_author_node")?,
                principal: c.principal("head_author_principal")?,
            },
            created_at: TimestampMs(c.int("head_created_at_ms")?),
        })
    };
    Ok(DocHead {
        identity,
        head,
        deleted,
    })
}

/// The `CONFIG_DOC_COUNTS` row.
pub fn config_doc_counts_from_row(row: &Row) -> Result<DocCounts, StorageError> {
    let count = |column: &str| {
        row.get::<u64>(column)
            .map_err(|e| StorageError::Internal(format!("config_doc_counts: {e}")))
    };
    Ok(DocCounts {
        docs: count("docs")?,
        events: count("events")?,
    })
}

/// An outbox row. Each `source_kind` has its own ids set and every other id column empty:
/// `incident` (`incident_id`, `event_id`), `test` (`request_id`) and `announcement`
/// (`announcement_id`, `event_id`; schema 7).
pub fn notification_from_row(row: &Row) -> Loaded<Notification> {
    let c = Cols::new(row, "notification_outbox", "notification_id");
    let empty = |columns: &[&str]| -> Result<(), InvalidRow> {
        for column in columns {
            if !c.text(column)?.is_empty() {
                return Err(c.err(format!("this source_kind has no {column}")));
            }
        }
        Ok(())
    };
    let source = match c.text("source_kind")?.as_str() {
        "incident" => {
            empty(&["request_id", "announcement_id"])?;
            NotificationSource::Incident {
                incident_id: c.parse("incident_id")?,
                event_id: c.parse("event_id")?,
            }
        }
        "test" => {
            empty(&["incident_id", "event_id", "announcement_id"])?;
            NotificationSource::Test {
                request_id: c.parse("request_id")?,
            }
        }
        "announcement" => {
            empty(&["incident_id", "request_id"])?;
            NotificationSource::Announcement {
                announcement_id: c.parse("announcement_id")?,
                event_id: c.parse("event_id")?,
            }
        }
        other => return Err(c.err(format!("unknown source_kind {other:?}"))),
    };
    let monitor_ids = json_texts(&c, "monitor_ids")?
        .iter()
        .map(|s| c.canonical::<MonitorId>("monitor_ids", s))
        .collect::<Result<Vec<_>, _>>()?;
    let record = Notification {
        notification_id: NotificationId::parse(&c.text("notification_id")?)
            .map_err(|e| c.err(e.to_string()))?,
        channel_id: c.parse("channel_id")?,
        source,
        on: NotifyOn::parse(&c.text("notify_on")?).ok_or_else(|| c.err("unknown notify_on"))?,
        monitor_ids,
        created_at: TimestampMs(c.int("created_at_ms")?),
        created_by_node: c.parse("created_by_node")?,
        payload: Payload::parse_canonical(&c.text("payload")?).map_err(|e| c.err(e.to_string()))?,
    };
    checked_str(&c, record, validate_notification)
}

pub fn notification_params(n: &Notification) -> Result<Vec<SqlValue>, StorageError> {
    let (kind, incident, event, request, announcement) = match n.source {
        NotificationSource::Incident {
            incident_id,
            event_id,
        } => (
            "incident",
            incident_id.to_string(),
            event_id.to_string(),
            String::new(),
            String::new(),
        ),
        NotificationSource::Test { request_id } => (
            "test",
            String::new(),
            String::new(),
            request_id.hyphenated().to_string(),
            String::new(),
        ),
        NotificationSource::Announcement {
            announcement_id,
            event_id,
        } => (
            "announcement",
            String::new(),
            event_id.to_string(),
            String::new(),
            announcement_id.to_string(),
        ),
    };
    let monitors: Vec<String> = n.monitor_ids.iter().map(ToString::to_string).collect();
    let payload = n
        .payload
        .canonical_json()
        .map_err(|e| StorageError::Rejected(e.to_string()))?;
    Ok(vec![
        n.notification_id.as_str().into(),
        n.channel_id.to_string().into(),
        kind.into(),
        incident.into(),
        event.into(),
        request.into(),
        n.on.as_str().into(),
        json_array_text(&monitors).into(),
        n.created_at.0.into(),
        n.created_by_node.to_string().into(),
        payload.into(),
        announcement.into(),
    ])
}

pub fn attempt_from_row(row: &Row) -> Loaded<Attempt> {
    let c = Cols::new(row, "notification_attempts", "attempt_id");
    let record = Attempt {
        attempt_id: c.parse("attempt_id")?,
        notification_id: NotificationId::parse(&c.text("notification_id")?)
            .map_err(|e| c.err(e.to_string()))?,
        node_id: c.parse("node_id")?,
        at: TimestampMs(c.int("at_ms")?),
        outcome: Outcome::parse(&c.text("outcome")?).ok_or_else(|| c.err("unknown outcome"))?,
        detail: c.text("detail")?,
        retry_after_ms: c.int_opt("retry_after_ms")?,
    };
    checked_str(&c, record, |a| a.validate().map_err(|e| e.to_string()))
}

pub fn attempt_params(a: &Attempt) -> Vec<SqlValue> {
    vec![
        a.attempt_id.to_string().into(),
        a.notification_id.as_str().into(),
        a.node_id.to_string().into(),
        a.at.0.into(),
        a.outcome.as_str().into(),
        a.detail.clone().into(),
        a.retry_after_ms.map_or(SqlValue::Null, SqlValue::from),
    ]
}

pub fn node_notifiers_from_row(row: &Row) -> Loaded<NodeNotifiers> {
    let c = Cols::new(row, "node_notifiers", "node_id");
    let email = match c.int("email")? {
        0 => false,
        1 => true,
        other => return Err(c.err(format!("email must be 0 or 1, got {other}"))),
    };
    let record = NodeNotifiers {
        node_id: c.parse("node_id")?,
        refs: json_texts(&c, "refs")?,
        email,
        updated_at: TimestampMs(c.int("updated_at_ms")?),
    };
    checked_str(&c, record, |n| n.validate().map_err(|e| e.to_string()))
}

pub fn node_notifiers_params(n: &NodeNotifiers) -> Vec<SqlValue> {
    vec![
        n.node_id.to_string().into(),
        json_array_text(&n.refs).into(),
        i64::from(n.email).into(),
        n.updated_at.0.into(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sql::NOTIFICATION_COLUMNS;
    use meshuptime_storage::contract;

    /// The row Corrosion would return for an outbox row we wrote.
    fn row_for(n: &Notification) -> Row {
        let columns: Vec<String> = NOTIFICATION_COLUMNS
            .split(", ")
            .map(str::to_string)
            .collect();
        Row::new(columns.into(), notification_params(n).unwrap())
    }

    fn with(row: &Row, column: &str, value: &str) -> Row {
        let mut values = row.values().to_vec();
        let i = row.columns().iter().position(|c| c == column).unwrap();
        values[i] = SqlValue::Text(value.to_string());
        Row::new(row.columns().to_vec().into(), values)
    }

    #[test]
    fn every_source_round_trips_with_its_own_ids_only() {
        let announcement = contract::announcement_notification(41, 3, 5, 1_000);
        let incident = contract::notification(21, 5, 2_000);
        for n in [&announcement, &incident] {
            assert_eq!(&notification_from_row(&row_for(n)).unwrap(), n);
        }
        let row = row_for(&announcement);
        let text = |c: &str| {
            let i = row.columns().iter().position(|x| x == c).unwrap();
            row.values()[i].clone()
        };
        assert_eq!(text("source_kind"), SqlValue::Text("announcement".into()));
        assert_eq!(
            text("announcement_id"),
            SqlValue::Text(contract::doc_id(3).to_string())
        );
        assert_eq!(text("incident_id"), SqlValue::Text(String::new()));
        assert_eq!(text("request_id"), SqlValue::Text(String::new()));
        assert_eq!(
            row_for(&incident).values()[row_for(&incident)
                .columns()
                .iter()
                .position(|c| c == "announcement_id")
                .unwrap()],
            SqlValue::Text(String::new())
        );
    }

    #[test]
    fn an_announcement_row_without_its_ids_is_invalid() {
        let announcement = row_for(&contract::announcement_notification(41, 3, 5, 1_000));
        let some_id = "00000000-0000-0000-0000-000000000009";
        for (column, value) in [
            ("announcement_id", ""),
            ("announcement_id", "not-a-uuid"),
            ("event_id", ""),
            ("incident_id", some_id),
            ("request_id", some_id),
        ] {
            let bad = notification_from_row(&with(&announcement, column, value));
            assert_eq!(
                bad.unwrap_err().table,
                "notification_outbox",
                "{column} = {value:?}"
            );
        }
        // Rows of the other kinds name no announcement.
        let incident = row_for(&contract::notification(21, 5, 2_000));
        assert!(notification_from_row(&with(&incident, "announcement_id", some_id)).is_err());
        let test = Notification::for_test(
            contract::doc_id(5),
            uuid::Uuid::from_u128(77),
            contract::node_id(1),
            TimestampMs(3_000),
            meshuptime_domain::notify::render_test(TimestampMs(3_000)),
        );
        let test = row_for(&test);
        assert!(notification_from_row(&test).is_ok());
        assert!(notification_from_row(&with(&test, "announcement_id", some_id)).is_err());
    }
}
