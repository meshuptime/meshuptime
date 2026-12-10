//! Opaque pagination cursors: base64url (no padding) of a small versioned JSON object.

use crate::ApiError;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use meshuptime_application::{
    AnnouncementOrder, AnnouncementPosition, IncidentOrder, IncidentPosition, NotificationOrder,
    NotificationPosition, SortOrder, StatusPageKey, StatusPagePosition, TokenKind,
    parse_token_cursor,
};
use meshuptime_domain::ids::{ConfigDocId, NotificationId};
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::{AuditKey, HistoryKey};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
#[cfg(test)]
use uuid::Uuid;

const VERSION: u32 = 1;
/// Encoded length cap: room for raw keys of unexpected rows, bounded against abuse.
const MAX_CURSOR_LEN: usize = 1024;

/// Where a monitor listing continues: the raw key of the last row seen (normally a monitor id,
/// but a row that failed validation can hold any text).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MonitorCursor {
    v: u32,
    after: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RevisionCursor {
    v: u32,
    clock: i64,
    id: String,
}

/// Where a user listing continues (field names differ from every other cursor, so one listing
/// rejects another's cursor).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserCursor {
    v: u32,
    user_after: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct TokenCursor {
    v: u32,
    token_after: String,
}

/// The audit log pages newest first: the occurrence time and raw id of the last event seen.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AuditCursor {
    v: u32,
    at: i64,
    id: String,
}

/// Where an incident listing continues: the id and opening time of the last incident returned
/// (the time is absent in cursors issued before it was carried), and whether it lists newest
/// first (absent when oldest first, as before newest first existed).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IncidentCursor {
    v: u32,
    incident_after: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    opened_at: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    newest_first: bool,
}

/// Where a channel listing continues: the id of the last channel returned.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelCursor {
    v: u32,
    channel_after: String,
}

/// Where a notification listing continues: the creation time and id of the last row returned,
/// and whether it lists newest first (absent when oldest first, as before newest first existed).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NotificationCursor {
    v: u32,
    notification_at: i64,
    notification_id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    newest_first: bool,
}

/// Where a status page listing continues: its sort and order, and the key and id of the last
/// page returned (`text` for a slug or lowercased title, `at` for an update time).
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StatusPageCursor {
    v: u32,
    page_after: String,
    page_sort: String,
    page_order: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    at: Option<i64>,
}

/// Where an announcement listing continues: its order, and the creation time and id of the
/// last announcement returned.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnnouncementCursor {
    v: u32,
    announcement_after: String,
    announcement_at: i64,
    announcement_order: String,
}

fn invalid() -> ApiError {
    ApiError::InvalidRequest("invalid cursor; use the next_cursor of a previous page".into())
}

fn encode<T: Serialize>(value: &T) -> String {
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(value).unwrap_or_default())
}

fn decode<T: DeserializeOwned>(cursor: &str) -> Result<T, ApiError> {
    if cursor.len() > MAX_CURSOR_LEN {
        return Err(invalid());
    }
    let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| invalid())?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

pub fn encode_monitor(after: &str) -> String {
    encode(&MonitorCursor {
        v: VERSION,
        after: after.to_string(),
    })
}

pub fn decode_monitor(cursor: &str) -> Result<String, ApiError> {
    let c: MonitorCursor = decode(cursor)?;
    if c.v != VERSION {
        return Err(invalid());
    }
    Ok(c.after)
}

pub fn encode_revision(key: &HistoryKey) -> String {
    encode(&RevisionCursor {
        v: VERSION,
        clock: key.clock_ms,
        id: key.revision_id.clone(),
    })
}

pub fn decode_revision(cursor: &str) -> Result<HistoryKey, ApiError> {
    let c: RevisionCursor = decode(cursor)?;
    if c.v != VERSION {
        return Err(invalid());
    }
    Ok(HistoryKey {
        clock_ms: c.clock,
        revision_id: c.id,
    })
}

pub fn encode_user(after: &str) -> String {
    encode(&UserCursor {
        v: VERSION,
        user_after: after.to_string(),
    })
}

pub fn decode_user(cursor: &str) -> Result<String, ApiError> {
    let c: UserCursor = decode(cursor)?;
    if c.v != VERSION {
        return Err(invalid());
    }
    Ok(c.user_after)
}

pub fn encode_token(after: &str) -> String {
    encode(&TokenCursor {
        v: VERSION,
        token_after: after.to_string(),
    })
}

pub fn decode_token(cursor: &str) -> Result<String, ApiError> {
    let c: TokenCursor = decode(cursor)?;
    if c.v != VERSION {
        return Err(invalid());
    }
    Ok(c.token_after)
}

/// Decodes a token-list cursor and checks it is `"<kind>:<last_key>"` of the requested kind.
pub fn decode_token_list(cursor: &str, kind: Option<TokenKind>) -> Result<String, ApiError> {
    let after = decode_token(cursor)?;
    match parse_token_cursor(&after) {
        Some((k, _)) if kind.is_none_or(|wanted| wanted == k) => Ok(after),
        _ => Err(invalid()),
    }
}

pub fn encode_audit(key: &AuditKey) -> String {
    encode(&AuditCursor {
        v: VERSION,
        at: key.occurred_at_ms,
        id: key.event_id.clone(),
    })
}

pub fn decode_audit(cursor: &str) -> Result<AuditKey, ApiError> {
    let c: AuditCursor = decode(cursor)?;
    if c.v != VERSION {
        return Err(invalid());
    }
    Ok(AuditKey {
        occurred_at_ms: c.at,
        event_id: c.id,
    })
}

pub fn encode_incident(after: &IncidentPosition, order: IncidentOrder) -> String {
    encode(&IncidentCursor {
        v: VERSION,
        incident_after: after.id.to_string(),
        opened_at: after.opened_at.map(|t| t.0),
        newest_first: order == IncidentOrder::Newest,
    })
}

/// A cursor of a listing in `order`; one from the other order is invalid.
pub fn decode_incident(cursor: &str, order: IncidentOrder) -> Result<IncidentPosition, ApiError> {
    let c: IncidentCursor = decode(cursor)?;
    if c.v != VERSION || c.newest_first != (order == IncidentOrder::Newest) {
        return Err(invalid());
    }
    Ok(IncidentPosition {
        id: c.incident_after.parse().map_err(|_| invalid())?,
        opened_at: c.opened_at.map(TimestampMs),
    })
}

pub fn encode_channel(after: &ConfigDocId) -> String {
    encode(&ChannelCursor {
        v: VERSION,
        channel_after: after.to_string(),
    })
}

pub fn decode_channel(cursor: &str) -> Result<ConfigDocId, ApiError> {
    let c: ChannelCursor = decode(cursor)?;
    if c.v != VERSION {
        return Err(invalid());
    }
    c.channel_after.parse().map_err(|_| invalid())
}

pub fn encode_notification(position: &NotificationPosition, order: NotificationOrder) -> String {
    encode(&NotificationCursor {
        v: VERSION,
        notification_at: position.0,
        notification_id: position.1.to_string(),
        newest_first: order == NotificationOrder::Newest,
    })
}

/// A cursor of a listing in `order`; one from the other order is invalid.
pub fn decode_notification(
    cursor: &str,
    order: NotificationOrder,
) -> Result<NotificationPosition, ApiError> {
    let c: NotificationCursor = decode(cursor)?;
    if c.v != VERSION || c.newest_first != (order == NotificationOrder::Newest) {
        return Err(invalid());
    }
    let id = NotificationId::parse(&c.notification_id).map_err(|_| invalid())?;
    Ok((c.notification_at, id))
}

pub fn encode_status_page(position: &StatusPagePosition) -> String {
    let (sort, text, at) = match &position.key {
        StatusPageKey::Slug(s) => ("slug", Some(s.clone()), None),
        StatusPageKey::Title(t) => ("title", Some(t.clone()), None),
        StatusPageKey::Updated(t) => ("updated", None, Some(t.0)),
    };
    encode(&StatusPageCursor {
        v: VERSION,
        page_after: position.id.to_string(),
        page_sort: sort.to_string(),
        page_order: match position.order {
            SortOrder::Asc => "asc",
            SortOrder::Desc => "desc",
        }
        .to_string(),
        text,
        at,
    })
}

/// The position a status page cursor names, with the sort and order it came from (the
/// service refuses it for another listing).
pub fn decode_status_page(cursor: &str) -> Result<StatusPagePosition, ApiError> {
    let c: StatusPageCursor = decode(cursor)?;
    if c.v != VERSION {
        return Err(invalid());
    }
    let key = match (c.page_sort.as_str(), c.text, c.at) {
        ("slug", Some(s), None) => StatusPageKey::Slug(s),
        ("title", Some(t), None) => StatusPageKey::Title(t),
        ("updated", None, Some(at)) => StatusPageKey::Updated(TimestampMs(at)),
        _ => return Err(invalid()),
    };
    let order = match c.page_order.as_str() {
        "asc" => SortOrder::Asc,
        "desc" => SortOrder::Desc,
        _ => return Err(invalid()),
    };
    Ok(StatusPagePosition {
        key,
        order,
        id: c.page_after.parse().map_err(|_| invalid())?,
    })
}

pub fn encode_announcement(position: &AnnouncementPosition) -> String {
    encode(&AnnouncementCursor {
        v: VERSION,
        announcement_after: position.id.to_string(),
        announcement_at: position.created_at.0,
        announcement_order: match position.order {
            AnnouncementOrder::Newest => "newest",
            AnnouncementOrder::Oldest => "oldest",
        }
        .to_string(),
    })
}

/// The position an announcement cursor names, with the order it came from (the service
/// refuses it for another order).
pub fn decode_announcement(cursor: &str) -> Result<AnnouncementPosition, ApiError> {
    let c: AnnouncementCursor = decode(cursor)?;
    if c.v != VERSION {
        return Err(invalid());
    }
    let order = match c.announcement_order.as_str() {
        "newest" => AnnouncementOrder::Newest,
        "oldest" => AnnouncementOrder::Oldest,
        _ => return Err(invalid()),
    };
    Ok(AnnouncementPosition {
        created_at: TimestampMs(c.announcement_at),
        id: c.announcement_after.parse().map_err(|_| invalid())?,
        order,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn announcement_cursors_round_trip_and_stay_apart() {
        let id = ConfigDocId::from_uuid(Uuid::now_v7());
        for order in [AnnouncementOrder::Newest, AnnouncementOrder::Oldest] {
            let position = AnnouncementPosition {
                created_at: TimestampMs(1_800_000_000_000),
                id,
                order,
            };
            assert_eq!(
                decode_announcement(&encode_announcement(&position)).unwrap(),
                position
            );
        }
        let cursor = encode_announcement(&AnnouncementPosition {
            created_at: TimestampMs(1),
            id,
            order: AnnouncementOrder::Newest,
        });
        assert!(decode_channel(&cursor).is_err());
        assert!(decode_monitor(&cursor).is_err());
        assert!(decode_status_page(&cursor).is_err());
        assert!(decode_announcement(&encode_channel(&id)).is_err());
        let page = encode_status_page(&StatusPagePosition {
            key: StatusPageKey::Slug("a".into()),
            order: SortOrder::Asc,
            id,
        });
        assert!(decode_announcement(&page).is_err());
    }

    #[test]
    fn status_page_cursors_round_trip_and_stay_apart() {
        let id = ConfigDocId::from_uuid(Uuid::now_v7());
        for (key, order) in [
            (StatusPageKey::Slug("status".into()), SortOrder::Asc),
            (
                StatusPageKey::Title("acme status ✓".into()),
                SortOrder::Desc,
            ),
            (
                StatusPageKey::Updated(TimestampMs(1_800_000_000_000)),
                SortOrder::Desc,
            ),
        ] {
            let position = StatusPagePosition { key, order, id };
            assert_eq!(
                decode_status_page(&encode_status_page(&position)).unwrap(),
                position
            );
        }
        let page = encode_status_page(&StatusPagePosition {
            key: StatusPageKey::Slug("a".into()),
            order: SortOrder::Asc,
            id,
        });
        assert!(decode_channel(&page).is_err());
        assert!(decode_monitor(&page).is_err());
        assert!(decode_status_page(&encode_channel(&id)).is_err());
        // A key that does not fit its sort.
        let mismatched = encode(&StatusPageCursor {
            v: VERSION,
            page_after: id.to_string(),
            page_sort: "updated".into(),
            page_order: "asc".into(),
            text: Some("x".into()),
            at: None,
        });
        assert!(decode_status_page(&mismatched).is_err());
    }

    #[test]
    fn round_trips_and_rejects_the_other_kind() {
        let m = Uuid::now_v7().to_string();
        assert_eq!(decode_monitor(&encode_monitor(&m)).ok(), Some(m.clone()));
        let r = HistoryKey {
            clock_ms: 42,
            revision_id: Uuid::now_v7().to_string(),
        };
        assert_eq!(decode_revision(&encode_revision(&r)).ok(), Some(r.clone()));
        assert!(decode_revision(&encode_monitor(&m)).is_err());
        assert!(decode_monitor(&encode_revision(&r)).is_err());
    }

    #[test]
    fn admin_cursors_round_trip_and_stay_apart() {
        let user = encode_user("u-1");
        assert_eq!(decode_user(&user).unwrap(), "u-1");
        let token = encode_token("t-1");
        assert_eq!(decode_token(&token).unwrap(), "t-1");
        let key = AuditKey {
            occurred_at_ms: 1_700_000_000_000,
            event_id: "e-1".into(),
        };
        assert_eq!(decode_audit(&encode_audit(&key)).unwrap(), key);
        assert!(decode_user(&token).is_err());
        assert!(decode_token(&user).is_err());
        assert!(decode_monitor(&user).is_err());
        assert!(decode_audit(&user).is_err());
    }

    #[test]
    fn alerting_cursors_round_trip_and_stay_apart() {
        let incident = IncidentPosition {
            id: meshuptime_domain::ids::IncidentId::from_uuid(Uuid::now_v7()),
            opened_at: Some(TimestampMs(7)),
        };
        let incident_cursor = encode_incident(&incident, IncidentOrder::Oldest);
        assert_eq!(
            decode_incident(&incident_cursor, IncidentOrder::Oldest).unwrap(),
            incident
        );
        let newest = encode_incident(&incident, IncidentOrder::Newest);
        assert_eq!(
            decode_incident(&newest, IncidentOrder::Newest).unwrap(),
            incident
        );
        assert!(decode_incident(&newest, IncidentOrder::Oldest).is_err());
        assert!(decode_incident(&incident_cursor, IncidentOrder::Newest).is_err());
        let channel = ConfigDocId::from_uuid(Uuid::now_v7());
        let channel_cursor = encode_channel(&channel);
        assert_eq!(decode_channel(&channel_cursor).unwrap(), channel);
        let position = (42, NotificationId::parse(&"a".repeat(32)).unwrap());
        let notification_cursor = encode_notification(&position, NotificationOrder::Oldest);
        assert_eq!(
            decode_notification(&notification_cursor, NotificationOrder::Oldest).unwrap(),
            position
        );

        assert!(decode_channel(&incident_cursor).is_err());
        assert!(decode_incident(&channel_cursor, IncidentOrder::Oldest).is_err());
        assert!(decode_incident(&notification_cursor, IncidentOrder::Oldest).is_err());
        assert!(decode_notification(&incident_cursor, NotificationOrder::Oldest).is_err());
        assert!(decode_monitor(&incident_cursor).is_err());
        assert!(decode_incident(&encode_monitor("not-a-uuid"), IncidentOrder::Oldest).is_err());
        // Right shape, wrong id.
        assert!(
            decode_incident(
                &encode(&IncidentCursor {
                    v: VERSION,
                    incident_after: "nope".into(),
                    opened_at: None,
                    newest_first: false,
                }),
                IncidentOrder::Oldest
            )
            .is_err()
        );
    }

    #[test]
    fn a_notification_cursor_pages_only_in_its_order() {
        let position = (42, NotificationId::parse(&"a".repeat(32)).unwrap());
        // Oldest first is encoded as it always was: cursors issued before newest first existed
        // still work.
        let oldest = encode_notification(&position, NotificationOrder::Oldest);
        let before = URL_SAFE_NO_PAD.encode(format!(
            r#"{{"v":1,"notification_at":42,"notification_id":"{}"}}"#,
            "a".repeat(32)
        ));
        assert_eq!(oldest, before);
        let newest = encode_notification(&position, NotificationOrder::Newest);
        assert_eq!(
            decode_notification(&newest, NotificationOrder::Newest).unwrap(),
            position
        );
        assert!(decode_notification(&newest, NotificationOrder::Oldest).is_err());
        assert!(decode_notification(&oldest, NotificationOrder::Newest).is_err());
    }
}
