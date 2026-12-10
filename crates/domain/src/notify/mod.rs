//! Notifications: channels, routing, the outbox row and its delivery (design Part A §A4–A5),
//! and the notification of an announcement's first publication (status pages design §D6).

mod channel;
mod delivery;
mod node;

pub use channel::*;
pub use delivery::*;
pub use node::*;

use crate::config_doc::{ConfigDocEvent, ConfigDocIdentity, DocChange, DocType};
use crate::ids::{
    ConfigDocEventId, ConfigDocId, IncidentEventId, IncidentId, MonitorId, NodeId, NotificationId,
};
use crate::incident::{
    IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind, IncidentState, Lifecycle, fold,
    fold_unmerged,
};
use crate::status::AnnouncementSpec;
use crate::time::TimestampMs;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use uuid::Uuid;

pub const MAX_PAYLOAD_BYTES: usize = 2048;
pub const MAX_PAYLOAD_TITLE_CHARS: usize = 200;
pub const MAX_PAYLOAD_TEXT_CHARS: usize = 1500;
const NOTIFICATION_TAG: &[u8] = b"meshuptime/notification/v1\0";

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NotifyError {
    #[error("invalid notification payload: {0}")]
    Invalid(String),
    #[error("notification payload is larger than {MAX_PAYLOAD_BYTES} bytes")]
    TooLarge,
}

/// What happened, as a channel hears it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NotifyOn {
    Opened,
    Resolved,
    Reopened,
    Acknowledged,
    Updated,
    Maintenance,
    /// An announcement's first publication ([`publication`]). Channels opt in; it is not one of
    /// the [`default_events`].
    Announcement,
    /// A test notification; never subscribed to.
    Test,
}

impl NotifyOn {
    pub const fn as_str(&self) -> &'static str {
        match self {
            NotifyOn::Opened => "opened",
            NotifyOn::Resolved => "resolved",
            NotifyOn::Reopened => "reopened",
            NotifyOn::Acknowledged => "acknowledged",
            NotifyOn::Updated => "updated",
            NotifyOn::Maintenance => "maintenance",
            NotifyOn::Announcement => "announcement",
            NotifyOn::Test => "test",
        }
    }

    pub fn parse(s: &str) -> Option<NotifyOn> {
        [
            NotifyOn::Opened,
            NotifyOn::Resolved,
            NotifyOn::Reopened,
            NotifyOn::Acknowledged,
            NotifyOn::Updated,
            NotifyOn::Maintenance,
            NotifyOn::Announcement,
            NotifyOn::Test,
        ]
        .into_iter()
        .find(|o| o.as_str() == s)
    }
}

/// The state [`notifiable`] judges the event at `index` of an incident's `events` (in fold
/// order) against: the fold of the events before it.
///
/// A merge is the exception. It sorts right after the duplicate's opening (`opened_at + 1`),
/// before the duplicate's own confirmation, so the events before it never show what the
/// duplicate announced. It is judged against the duplicate's own history instead
/// ([`fold_unmerged`]), which is `Open` when the duplicate was announced and not resolved: the
/// merge then closes it, as a recovery. `None` for a merge that does not apply because an
/// earlier one did. Every node holding the same events decides the same.
pub fn judged_against(
    identity: &IncidentIdentity,
    events: &[IncidentEvent],
    index: usize,
) -> Option<IncidentState> {
    let before = fold(identity, events.get(..index)?);
    match events.get(index)?.change {
        IncidentChange::Merged(_) if matches!(before.lifecycle, Lifecycle::Merged { .. }) => None,
        IncidentChange::Merged(_) => Some(fold_unmerged(identity, events)),
        _ => Some(before),
    }
}

/// Whether `change` (applied to an incident whose state before it is `before`, as
/// [`judged_against`] gives it) is announced, and as what. Provisional incidents are never
/// announced: they either confirm or vanish. A merge is announced as the duplicate's
/// recovery when the duplicate was open.
pub fn notifiable(
    kind: IncidentKind,
    change: &IncidentChange,
    before: &IncidentState,
) -> Option<NotifyOn> {
    let lifecycle = &before.lifecycle;
    let open = *lifecycle == Lifecycle::Open;
    match change {
        IncidentChange::Detected(_) => None,
        IncidentChange::Confirmed if kind == IncidentKind::Auto => {
            (*lifecycle == Lifecycle::Provisional).then_some(NotifyOn::Opened)
        }
        IncidentChange::Opened(_) if kind == IncidentKind::Manual => Some(NotifyOn::Opened),
        IncidentChange::Resolved(_) | IncidentChange::Merged(_) => {
            open.then_some(NotifyOn::Resolved)
        }
        IncidentChange::Reopened(_) => (*lifecycle == Lifecycle::Resolved
            && (kind == IncidentKind::Manual || before.confirmed_at.is_some()))
        .then_some(NotifyOn::Reopened),
        IncidentChange::Acknowledged => open.then_some(NotifyOn::Acknowledged),
        // An automatic incident that never confirmed was never announced.
        IncidentChange::Update(_)
            if kind == IncidentKind::Auto && before.confirmed_at.is_none() =>
        {
            None
        }
        IncidentChange::Update(_) => match lifecycle {
            Lifecycle::Provisional | Lifecycle::Merged { .. } => None,
            _ if kind == IncidentKind::Maintenance => Some(NotifyOn::Maintenance),
            _ => Some(NotifyOn::Updated),
        },
        IncidentChange::Scheduled(_) | IncidentChange::Cancelled
            if kind == IncidentKind::Maintenance
                && !matches!(lifecycle, Lifecycle::Merged { .. }) =>
        {
            Some(NotifyOn::Maintenance)
        }
        _ => None,
    }
}

/// What a notification is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NotificationSource {
    Incident {
        incident_id: IncidentId,
        event_id: IncidentEventId,
    },
    /// A person asked a channel to send a test.
    Test { request_id: Uuid },
    /// An announcement's publication: the `set` event [`publication`] picks.
    Announcement {
        announcement_id: ConfigDocId,
        event_id: ConfigDocEventId,
    },
}

/// `hex(SHA-256(tag || source || channel)[..16])`: every node derives the same id. The source
/// is a one-letter kind and the event (or request) id: `i` for an incident event, `t` for a
/// test request, `a` for an announcement's publication event.
pub fn notification_id(source: &NotificationSource, channel_id: ConfigDocId) -> NotificationId {
    let mut hasher = Sha256::new().chain_update(NOTIFICATION_TAG);
    hasher = match source {
        NotificationSource::Incident { event_id, .. } => hasher
            .chain_update(*b"i")
            .chain_update(event_id.as_uuid().as_bytes()),
        NotificationSource::Announcement { event_id, .. } => hasher
            .chain_update(*b"a")
            .chain_update(event_id.as_uuid().as_bytes()),
        NotificationSource::Test { request_id } => hasher
            .chain_update(*b"t")
            .chain_update(request_id.as_bytes()),
    };
    let digest = hasher
        .chain_update(channel_id.as_uuid().as_bytes())
        .finalize();
    NotificationId::from_digest_hex(hex::encode(&digest[..16]))
}

/// The rendered message: monitor names and incident text only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Payload {
    pub title: String,
    pub text: String,
    pub status: NotifyOn,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incident_id: Option<IncidentId>,
    pub occurred_at: TimestampMs,
}

fn invalid(m: &str) -> NotifyError {
    NotifyError::Invalid(m.to_string())
}

impl Payload {
    pub fn validate(&self) -> Result<(), NotifyError> {
        let t = self.title.chars().count();
        if t == 0 || t > MAX_PAYLOAD_TITLE_CHARS || self.title.chars().any(char::is_control) {
            return Err(invalid(
                "title must be 1-200 characters without control characters",
            ));
        }
        let x = self.text.chars().count();
        if x == 0
            || x > MAX_PAYLOAD_TEXT_CHARS
            || self.text.chars().any(|c| c.is_control() && c != '\n')
        {
            return Err(invalid(
                "text must be 1-1500 characters without control characters",
            ));
        }
        Ok(())
    }

    /// Fails rather than produce a value `parse_canonical` would reject.
    pub fn canonical_json(&self) -> Result<String, NotifyError> {
        self.validate()?;
        let json = serde_json::to_string(self).map_err(|e| NotifyError::Invalid(e.to_string()))?;
        if json.len() > MAX_PAYLOAD_BYTES {
            return Err(NotifyError::TooLarge);
        }
        Ok(json)
    }

    pub fn parse_canonical(json: &str) -> Result<Payload, NotifyError> {
        if json.len() > MAX_PAYLOAD_BYTES {
            return Err(NotifyError::TooLarge);
        }
        let p: Payload = serde_json::from_str(json).map_err(|_| invalid("not a valid payload"))?;
        p.validate()?;
        if serde_json::to_string(&p).ok().as_deref() != Some(json) {
            return Err(invalid("not in canonical form"));
        }
        Ok(p)
    }

    fn json_len(&self) -> usize {
        serde_json::to_string(self).map_or(usize::MAX, |j| j.len())
    }

    /// Builds a payload that is always valid: control characters become spaces and the text
    /// shrinks until the canonical JSON fits.
    fn fitted(
        title: &str,
        text: &str,
        status: NotifyOn,
        incident_id: Option<IncidentId>,
        occurred_at: TimestampMs,
    ) -> Payload {
        let non_empty = |s: String, fallback: &str| {
            if s.trim().is_empty() {
                fallback.to_string()
            } else {
                s
            }
        };
        let mut p = Payload {
            title: non_empty(clean(title, false), "Notification")
                .chars()
                .take(MAX_PAYLOAD_TITLE_CHARS)
                .collect(),
            text: non_empty(clean(text, true), "No details.")
                .chars()
                .take(MAX_PAYLOAD_TEXT_CHARS)
                .collect(),
            status,
            incident_id,
            occurred_at,
        };
        while serde_json::to_string(&p).map_or(0, |j| j.len()) > MAX_PAYLOAD_BYTES
            && p.text.len() > 1
        {
            p.text.pop();
        }
        p
    }
}

/// Control characters become spaces (line breaks too, unless kept).
fn clean(s: &str, keep_newline: bool) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() && !(keep_newline && c == '\n') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// An outbox row: one rendered message for one channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notification {
    pub notification_id: NotificationId,
    pub channel_id: ConfigDocId,
    pub source: NotificationSource,
    pub on: NotifyOn,
    pub monitor_ids: Vec<MonitorId>,
    pub created_at: TimestampMs,
    pub created_by_node: NodeId,
    pub payload: Payload,
}

impl Notification {
    /// For an incident event: `created_at` and `created_by_node` come from the event, never
    /// from the node materializing the row, so every node writes the same bytes.
    pub fn for_incident(
        channel_id: ConfigDocId,
        identity: &IncidentIdentity,
        event: &IncidentEvent,
        on: NotifyOn,
        monitor_ids: Vec<MonitorId>,
        payload: Payload,
    ) -> Notification {
        let source = NotificationSource::Incident {
            incident_id: identity.incident_id,
            event_id: event.event_id,
        };
        Notification {
            notification_id: notification_id(&source, channel_id),
            channel_id,
            source,
            on,
            monitor_ids,
            created_at: TimestampMs(event.clock.0),
            created_by_node: event.author.node_id,
            payload,
        }
    }

    pub fn for_test(
        channel_id: ConfigDocId,
        request_id: Uuid,
        node_id: NodeId,
        created_at: TimestampMs,
        payload: Payload,
    ) -> Notification {
        let source = NotificationSource::Test { request_id };
        Notification {
            notification_id: notification_id(&source, channel_id),
            channel_id,
            source,
            on: NotifyOn::Test,
            monitor_ids: Vec::new(),
            created_at,
            created_by_node: node_id,
            payload,
        }
    }

    /// For an announcement's publication event (`event`, as [`publication`] picks it):
    /// `created_at` is the event's clock and `created_by_node` its author, never the node
    /// materializing the row, so every node writes the same bytes. It names no monitors.
    pub fn for_announcement(
        channel_id: ConfigDocId,
        identity: &ConfigDocIdentity,
        event: &ConfigDocEvent,
        payload: Payload,
    ) -> Notification {
        let source = NotificationSource::Announcement {
            announcement_id: identity.doc_id,
            event_id: event.event_id,
        };
        Notification {
            notification_id: notification_id(&source, channel_id),
            channel_id,
            source,
            on: NotifyOn::Announcement,
            monitor_ids: Vec::new(),
            created_at: TimestampMs(event.clock.0),
            created_by_node: event.author.node_id,
            payload,
        }
    }
}

/// The payload of a test notification.
pub fn render_test(occurred_at: TimestampMs) -> Payload {
    Payload::fitted(
        "Test notification",
        "This is a test notification from meshuptime.",
        NotifyOn::Test,
        None,
        occurred_at,
    )
}

/// The one `set` event of an announcement that notifies, its *publication*: the first `set`
/// in fold order `(clock, event_id)` whose spec is published with `notify`, where the winning
/// spec before it was absent or not published. `None` when there is none, when `identity` is
/// not an announcement, and for anything at or after a deletion in fold order (a deletion is
/// terminal, as in [`crate::config_doc::reduce_doc`]); a publication before a deletion stands.
///
/// So an edit of a published announcement never notifies again, nor does turning `notify` on
/// after publication. A `set` whose JSON does not parse counts as no spec. The events may come
/// in any order and may include other documents' (they are ignored): every node holding the
/// same events picks the same event.
pub fn publication<'a>(
    identity: &ConfigDocIdentity,
    events: &'a [ConfigDocEvent],
) -> Option<&'a ConfigDocEvent> {
    if identity.doc_type != DocType::Announcement {
        return None;
    }
    let mut ordered: Vec<&ConfigDocEvent> = events
        .iter()
        .filter(|e| e.doc_id == identity.doc_id)
        .collect();
    ordered.sort_by_key(|e| (e.clock, e.event_id));
    // Whether the winning spec so far is published: the latest `set` before, in fold order.
    let mut published = false;
    for event in ordered {
        let DocChange::Set(json) = &event.change else {
            return None;
        };
        let spec = AnnouncementSpec::parse_canonical(json).ok();
        if !published && spec.as_ref().is_some_and(|s| s.published && s.notify) {
            return Some(event);
        }
        published = spec.is_some_and(|s| s.published);
    }
    None
}

/// The message for an announcement's publication, rendered from that event's spec at its
/// clock (`occurred_at`), the same on every node. Title `Announcement: {title}`; text: the
/// body, then the severity, then the window (`From {starts} until {ends}.`, or the half that is
/// set). When it does not fit the payload's bounds the body is cut (marked `…`), never the
/// severity or the window.
pub fn render_announcement(spec: &AnnouncementSpec, occurred_at: TimestampMs) -> Payload {
    let at = |ms: i64| TimestampMs(ms).to_rfc3339();
    let mut trailer = format!("\n\nSeverity: {}.", spec.severity.as_str());
    match (spec.starts_at_ms, spec.ends_at_ms) {
        (Some(s), Some(e)) => trailer.push_str(&format!("\nFrom {} until {}.", at(s), at(e))),
        (Some(s), None) => trailer.push_str(&format!("\nFrom {}.", at(s))),
        (None, Some(e)) => trailer.push_str(&format!("\nUntil {}.", at(e))),
        (None, None) => {}
    }
    let title: String = clean(&format!("Announcement: {}", spec.title), false)
        .chars()
        .take(MAX_PAYLOAD_TITLE_CHARS)
        .collect();
    let body: Vec<char> = clean(&spec.body, true).chars().collect();
    let with_body = |keep: usize| {
        let cut = if keep < body.len() { "…" } else { "" };
        let kept: String = body[..keep].iter().collect();
        Payload {
            title: title.clone(),
            text: format!("{kept}{cut}{trailer}"),
            status: NotifyOn::Announcement,
            incident_id: None,
            occurred_at,
        }
    };
    let fits = |p: &Payload| {
        p.text.chars().count() <= MAX_PAYLOAD_TEXT_CHARS && p.json_len() <= MAX_PAYLOAD_BYTES
    };
    // The most of the body that fits: the cost grows with every character kept, so a binary
    // search between nothing (`fit`) and what is known not to fit (`over`) finds it.
    let (mut fit, mut over) = (0, body.len());
    if fits(&with_body(body.len())) {
        fit = body.len();
    } else {
        while over - fit > 1 {
            let mid = fit + (over - fit) / 2;
            if fits(&with_body(mid)) {
                fit = mid;
            } else {
                over = mid;
            }
        }
    }
    let p = with_body(fit);
    if fits(&p) && p.validate().is_ok() {
        p
    } else {
        // Unreachable for a valid spec (its title and the trailer always fit).
        Payload::fitted(
            &title,
            &spec.body,
            NotifyOn::Announcement,
            None,
            occurred_at,
        )
    }
}

fn monitor_name(names: &BTreeMap<MonitorId, String>, id: MonitorId) -> String {
    names
        .get(&id)
        .cloned()
        .unwrap_or_else(|| "unknown monitor".to_string())
}

/// Renders the message for `change` (`on` as `notifiable` returned it). `after` is the
/// incident's state once the change applied. Uses only the incident's own text and monitor
/// names, never targets, URLs, headers or probe messages.
pub fn render(
    identity: &IncidentIdentity,
    after: &IncidentState,
    change: &IncidentChange,
    on: NotifyOn,
    names: &BTreeMap<MonitorId, String>,
    occurred_at: TimestampMs,
) -> Payload {
    let affected: Vec<MonitorId> = match (identity.kind, identity.monitor_id) {
        (IncidentKind::Auto, Some(id)) => vec![id],
        _ => after.monitors.clone(),
    };
    let affected_names: Vec<String> = affected.iter().map(|id| monitor_name(names, *id)).collect();
    let subject = match (identity.kind, identity.monitor_id) {
        (IncidentKind::Auto, Some(id)) => format!("{} is down", monitor_name(names, id)),
        (IncidentKind::Auto, None) => "A monitor is down".to_string(),
        _ => after.title.clone(),
    };
    let title = match (on, change) {
        (NotifyOn::Opened, _) if identity.kind == IncidentKind::Auto => subject.clone(),
        (NotifyOn::Opened, _) => format!("Incident: {subject}"),
        (NotifyOn::Resolved, _) => format!("Resolved: {subject}"),
        (NotifyOn::Reopened, _) => format!("Reopened: {subject}"),
        (NotifyOn::Acknowledged, _) => format!("Acknowledged: {subject}"),
        (NotifyOn::Updated, _) => format!("Update: {subject}"),
        (NotifyOn::Maintenance, IncidentChange::Scheduled(_)) => {
            format!("Maintenance scheduled: {subject}")
        }
        (NotifyOn::Maintenance, IncidentChange::Cancelled) => {
            format!("Maintenance cancelled: {subject}")
        }
        (NotifyOn::Maintenance, _) => format!("Maintenance update: {subject}"),
        // Never an incident's: announcements render with `render_announcement`.
        (NotifyOn::Announcement, _) => format!("Announcement: {subject}"),
        (NotifyOn::Test, _) => "Test notification".to_string(),
    };

    let mut lines: Vec<String> = Vec::new();
    match change {
        IncidentChange::Opened(o) => {
            lines.push(format!("Impact: {}.", impact_word(o.impact)));
            lines.extend(o.message.clone());
        }
        IncidentChange::Update(u) => {
            lines.push(format!("{}: {}", progress_word(u.status), u.message))
        }
        IncidentChange::Resolved(r) => {
            lines.push(match r.by {
                crate::incident::ResolvedBy::Auto => "Recovered.".to_string(),
                crate::incident::ResolvedBy::User => "Resolved by a person.".to_string(),
            });
            lines.extend(r.message.clone());
        }
        IncidentChange::Reopened(r) => {
            lines.push("It is happening again.".to_string());
            lines.extend(r.message.clone());
        }
        IncidentChange::Merged(m) => {
            lines.push(format!("Merged into incident {}.", m.into));
        }
        IncidentChange::Scheduled(s) => {
            lines.push(format!(
                "From {} to {}.",
                TimestampMs(s.starts_at_ms).to_rfc3339(),
                TimestampMs(s.ends_at_ms).to_rfc3339()
            ));
            lines.extend(s.message.clone());
        }
        IncidentChange::Cancelled => {
            lines.push("The maintenance window was cancelled.".to_string())
        }
        IncidentChange::Acknowledged => lines.push("Someone is looking into it.".to_string()),
        IncidentChange::Confirmed | IncidentChange::Detected(_) => {
            lines.push("It has been down long enough to count as an incident.".to_string());
        }
    }
    if !affected_names.is_empty() {
        lines.push(format!("Monitors: {}.", affected_names.join(", ")));
    }
    Payload::fitted(
        &title,
        &lines.join("\n"),
        on,
        Some(identity.incident_id),
        occurred_at,
    )
}

fn impact_word(i: crate::incident::Impact) -> &'static str {
    match i {
        crate::incident::Impact::Minor => "minor",
        crate::incident::Impact::Major => "major",
        crate::incident::Impact::Critical => "critical",
    }
}

fn progress_word(p: crate::incident::Progress) -> &'static str {
    match p {
        crate::incident::Progress::Investigating => "Investigating",
        crate::incident::Progress::Identified => "Identified",
        crate::incident::Progress::Monitoring => "Monitoring",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{
        ConfigDocId, IncidentEventId, IncidentId, MonitorId, NodeId, OperationId, PrincipalId,
    };
    use crate::incident::{
        Impact, IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind, IncidentState,
        Lifecycle, MergedInto, Opened, Progress, Resolution, ResolvedBy, Scheduled, Update,
    };
    use crate::monitor::Author;
    use crate::time::{RevisionClock, TimestampMs};
    use std::collections::BTreeMap;
    use uuid::Uuid;

    fn mon(n: u128) -> MonitorId {
        MonitorId::from_uuid(Uuid::from_u128(n))
    }

    fn state(lifecycle: Lifecycle, confirmed: bool) -> IncidentState {
        IncidentState {
            lifecycle,
            progress: None,
            impact: None,
            title: String::new(),
            monitors: vec![],
            acknowledged: None,
            detected_at: None,
            episode_started_at: None,
            confirmed_at: confirmed.then_some(TimestampMs(5)),
            resolved_at: None,
            resolved_by: None,
            window: None,
            cancelled: false,
            cancelled_at: None,
        }
    }

    fn resolution(by: ResolvedBy) -> Resolution {
        Resolution { by, message: None }
    }

    fn update(message: &str) -> Update {
        Update {
            status: Progress::Identified,
            message: message.into(),
            impact: None,
            monitors: None,
        }
    }

    #[test]
    fn notifiable_table() {
        use IncidentKind::{Auto, Maintenance as Maint, Manual};
        use Lifecycle::{Open, Provisional, Resolved};
        let merged = IncidentChange::Merged(MergedInto {
            into: IncidentId::from_uuid(Uuid::from_u128(2)),
        });
        let opened = IncidentChange::Opened(Opened {
            title: "t".into(),
            impact: Impact::Major,
            monitors: vec![mon(1)],
            message: None,
        });
        let scheduled = IncidentChange::Scheduled(Scheduled {
            title: "m".into(),
            monitors: vec![mon(1)],
            starts_at_ms: 1,
            ends_at_ms: 2,
            message: None,
        });
        let detected = IncidentChange::Detected(crate::incident::Detected {
            state: "down".into(),
            reason: "rule_met".into(),
        });
        let o = Some(NotifyOn::Opened);
        let r = Some(NotifyOn::Resolved);
        // (kind, change, before lifecycle, confirmed, expected)
        let table: Vec<(
            IncidentKind,
            IncidentChange,
            Lifecycle,
            bool,
            Option<NotifyOn>,
        )> = vec![
            (Auto, detected.clone(), Provisional, false, None),
            (Auto, IncidentChange::Confirmed, Provisional, false, o),
            (Auto, IncidentChange::Confirmed, Open, true, None),
            (Auto, IncidentChange::Confirmed, Resolved, true, None),
            (Manual, opened.clone(), Open, false, o),
            // resolved: only from Open
            (
                Auto,
                IncidentChange::Resolved(resolution(ResolvedBy::Auto)),
                Open,
                true,
                r,
            ),
            (
                Auto,
                IncidentChange::Resolved(resolution(ResolvedBy::Auto)),
                Provisional,
                false,
                None,
            ),
            (
                Auto,
                IncidentChange::Resolved(resolution(ResolvedBy::Auto)),
                Resolved,
                true,
                None,
            ),
            (
                Manual,
                IncidentChange::Resolved(resolution(ResolvedBy::User)),
                Open,
                false,
                r,
            ),
            // reopened: only after a confirmation, or for a manual incident
            (
                Auto,
                IncidentChange::Reopened(resolution(ResolvedBy::Auto)),
                Resolved,
                true,
                Some(NotifyOn::Reopened),
            ),
            (
                Auto,
                IncidentChange::Reopened(resolution(ResolvedBy::Auto)),
                Resolved,
                false,
                None,
            ),
            (
                Manual,
                IncidentChange::Reopened(resolution(ResolvedBy::User)),
                Resolved,
                false,
                Some(NotifyOn::Reopened),
            ),
            (
                Manual,
                IncidentChange::Reopened(resolution(ResolvedBy::User)),
                Open,
                false,
                None,
            ),
            // acknowledged: only while open
            (
                Auto,
                IncidentChange::Acknowledged,
                Open,
                true,
                Some(NotifyOn::Acknowledged),
            ),
            (Auto, IncidentChange::Acknowledged, Provisional, false, None),
            (Auto, IncidentChange::Acknowledged, Resolved, true, None),
            (
                Manual,
                IncidentChange::Acknowledged,
                Open,
                false,
                Some(NotifyOn::Acknowledged),
            ),
            // updates
            (
                Manual,
                IncidentChange::Update(update("x")),
                Open,
                false,
                Some(NotifyOn::Updated),
            ),
            (
                Manual,
                IncidentChange::Update(update("x")),
                Resolved,
                false,
                Some(NotifyOn::Updated),
            ),
            (
                Maint,
                IncidentChange::Update(update("x")),
                Open,
                false,
                Some(NotifyOn::Maintenance),
            ),
            (
                Auto,
                IncidentChange::Update(update("x")),
                Provisional,
                false,
                None,
            ),
            (
                Auto,
                IncidentChange::Update(update("x")),
                Resolved,
                false,
                None,
            ),
            (Auto, IncidentChange::Update(update("x")), Open, false, None),
            (
                Auto,
                IncidentChange::Update(update("x")),
                Resolved,
                true,
                Some(NotifyOn::Updated),
            ),
            (
                Auto,
                IncidentChange::Update(update("x")),
                Open,
                true,
                Some(NotifyOn::Updated),
            ),
            (Auto, IncidentChange::Acknowledged, Resolved, false, None),
            (
                Auto,
                IncidentChange::Resolved(resolution(ResolvedBy::User)),
                Resolved,
                false,
                None,
            ),
            // maintenance
            (
                Maint,
                scheduled.clone(),
                Open,
                false,
                Some(NotifyOn::Maintenance),
            ),
            (
                Maint,
                IncidentChange::Cancelled,
                Open,
                false,
                Some(NotifyOn::Maintenance),
            ),
            (Manual, scheduled, Open, false, None),
            (Manual, IncidentChange::Cancelled, Open, false, None),
            // merged: the duplicate closes, but only if it had been announced
            (Auto, merged.clone(), Open, true, r),
            (Auto, merged.clone(), Provisional, false, None),
            (Auto, merged.clone(), Resolved, true, None),
        ];
        for (kind, change, lifecycle, confirmed, expected) in table {
            let before = state(lifecycle.clone(), confirmed);
            assert_eq!(
                notifiable(kind, &change, &before),
                expected,
                "{kind:?} {} from {lifecycle:?} confirmed={confirmed}",
                change.kind()
            );
        }
        // Nothing follows a merge.
        let before = state(
            Lifecycle::Merged {
                into: IncidentId::from_uuid(Uuid::from_u128(2)),
            },
            true,
        );
        assert_eq!(
            notifiable(Auto, &IncidentChange::Acknowledged, &before),
            None
        );
        assert_eq!(
            notifiable(
                Auto,
                &IncidentChange::Resolved(resolution(ResolvedBy::User)),
                &before
            ),
            None
        );
    }

    fn identity(kind: IncidentKind, monitor: Option<MonitorId>) -> IncidentIdentity {
        IncidentIdentity {
            incident_id: IncidentId::from_uuid(Uuid::from_u128(100)),
            kind,
            monitor_id: monitor,
            opened_at: TimestampMs(1_000),
            created_by_node: NodeId::from_uuid(Uuid::from_u128(7)),
            created_by: PrincipalId::system(),
            created_op: None::<OperationId>,
        }
    }

    fn names() -> BTreeMap<MonitorId, String> {
        BTreeMap::from([
            (mon(1), "API".to_string()),
            (mon(2), "Checkout".to_string()),
        ])
    }

    fn event(n: u128, clock: i64, change: IncidentChange) -> IncidentEvent {
        IncidentEvent {
            event_id: IncidentEventId::from_uuid(Uuid::from_u128(n)),
            incident_id: IncidentId::from_uuid(Uuid::from_u128(100)),
            clock: RevisionClock(clock),
            change,
            author: Author {
                node_id: NodeId::from_uuid(Uuid::from_u128(7)),
                principal: PrincipalId::system(),
            },
            created_at: TimestampMs(clock),
        }
    }

    /// A merge sorts right after the duplicate's opening, so the events before it never
    /// include the duplicate's own confirmation: it is judged against the duplicate's own
    /// history, and only the merge that applies is.
    #[test]
    fn a_merge_is_judged_against_the_duplicates_own_history() {
        use crate::incident::merged_event;
        let id = identity(IncidentKind::Auto, Some(mon(1)));
        let into = |n: u128| IncidentId::from_uuid(Uuid::from_u128(n));
        let detected = IncidentChange::Detected(crate::incident::Detected {
            state: "down".into(),
            reason: "rule_met".into(),
        });
        let on = |events: &[IncidentEvent]| -> Vec<Option<NotifyOn>> {
            let mut sorted = events.to_vec();
            sorted.sort_by_key(|e| (e.clock, e.event_id));
            (0..sorted.len())
                .map(|i| {
                    judged_against(&id, &sorted, i)
                        .and_then(|before| notifiable(id.kind, &sorted[i].change, &before))
                })
                .collect()
        };
        // Confirmed (announced) on its side, then merged: the merge announces the recovery.
        let merge = merged_event(&id, into(2));
        let announced = [
            event(1, 1_000, detected.clone()),
            merge.clone(),
            event(3, 61_000, IncidentChange::Confirmed),
        ];
        assert_eq!(
            on(&announced),
            vec![None, Some(NotifyOn::Resolved), None],
            "detected, merged, confirmed"
        );
        // Never confirmed: nothing to close.
        assert_eq!(
            on(&[event(1, 1_000, detected.clone()), merge.clone()]),
            vec![None, None]
        );
        // Resolved on its side: its own resolve closed it.
        let resolved = [
            announced.to_vec(),
            vec![event(
                4,
                90_000,
                IncidentChange::Resolved(resolution(ResolvedBy::Auto)),
            )],
        ]
        .concat();
        assert_eq!(on(&resolved), vec![None, None, None, None]);
        // Merged twice (into two canonicals seen on different sides): only the merge that
        // applies announces.
        let twice = [announced.to_vec(), vec![merged_event(&id, into(3))]].concat();
        let notified = on(&twice);
        assert_eq!(
            notified.iter().filter(|o| o.is_some()).count(),
            1,
            "{notified:?}"
        );
        // Every other event is judged against the fold before it.
        let mut sorted = announced.to_vec();
        sorted.sort_by_key(|e| (e.clock, e.event_id));
        assert_eq!(
            judged_against(&id, &sorted, 2).map(|s| s.lifecycle),
            Some(Lifecycle::Merged { into: into(2) })
        );
    }

    #[test]
    fn notification_ids_are_deterministic_and_distinct() {
        let ev = IncidentEventId::from_uuid(Uuid::from_u128(1));
        let inc = IncidentId::from_uuid(Uuid::from_u128(2));
        let src = NotificationSource::Incident {
            incident_id: inc,
            event_id: ev,
        };
        let (c1, c2) = (
            ConfigDocId::from_uuid(Uuid::from_u128(10)),
            ConfigDocId::from_uuid(Uuid::from_u128(11)),
        );
        let id = notification_id(&src, c1);
        assert_eq!(id, notification_id(&src, c1));
        assert_eq!(id.as_str().len(), 32);
        assert!(NotificationId::parse(id.as_str()).is_ok());
        assert_ne!(id, notification_id(&src, c2));
        let other = NotificationSource::Incident {
            incident_id: inc,
            event_id: IncidentEventId::from_uuid(Uuid::from_u128(3)),
        };
        assert_ne!(id, notification_id(&other, c1));
        // A test request with the same uuid bytes as an event does not collide with it.
        let test = NotificationSource::Test {
            request_id: Uuid::from_u128(1),
        };
        assert_ne!(id, notification_id(&test, c1));
    }

    #[test]
    fn incident_notifications_are_the_same_row_on_every_node() {
        let identity = identity(IncidentKind::Auto, Some(mon(1)));
        let ev = event(5, 9_000, IncidentChange::Confirmed);
        let after = state(Lifecycle::Open, true);
        let payload = render(
            &identity,
            &after,
            &ev.change,
            NotifyOn::Opened,
            &names(),
            TimestampMs(9_000),
        );
        let channel = ConfigDocId::from_uuid(Uuid::from_u128(10));
        let a = Notification::for_incident(
            channel,
            &identity,
            &ev,
            NotifyOn::Opened,
            vec![mon(1)],
            payload.clone(),
        );
        let mut other_node_event = ev.clone();
        other_node_event.created_at = TimestampMs(77_000);
        let b = Notification::for_incident(
            channel,
            &identity,
            &other_node_event,
            NotifyOn::Opened,
            vec![mon(1)],
            payload,
        );
        assert_eq!(a, b);
        assert_eq!(a.created_at, TimestampMs(9_000));
        assert_eq!(a.created_by_node, ev.author.node_id);
        assert_eq!(
            a.source,
            NotificationSource::Incident {
                incident_id: identity.incident_id,
                event_id: ev.event_id
            }
        );
        assert_eq!(a.notification_id, notification_id(&a.source, channel));

        let req = Uuid::from_u128(42);
        let t = Notification::for_test(
            channel,
            req,
            NodeId::from_uuid(Uuid::from_u128(7)),
            TimestampMs(3),
            render_test(TimestampMs(3)),
        );
        assert_eq!(t.on, NotifyOn::Test);
        assert!(t.monitor_ids.is_empty());
        assert_eq!(
            t.notification_id,
            notification_id(&NotificationSource::Test { request_id: req }, channel)
        );
    }

    #[test]
    fn render_table() {
        let auto = identity(IncidentKind::Auto, Some(mon(1)));
        let manual = identity(IncidentKind::Manual, None);
        let maint = identity(IncidentKind::Maintenance, None);
        let open = state(Lifecycle::Open, true);
        let mut manual_state = state(Lifecycle::Open, false);
        manual_state.title = "Checkout slow".into();
        manual_state.monitors = vec![mon(2), mon(1)];
        let mut maint_state = state(Lifecycle::Open, false);
        maint_state.title = "DB upgrade".into();
        maint_state.monitors = vec![mon(1)];

        let p = render(
            &auto,
            &open,
            &IncidentChange::Confirmed,
            NotifyOn::Opened,
            &names(),
            TimestampMs(1),
        );
        assert_eq!(p.title, "API is down");
        assert_eq!(p.status, NotifyOn::Opened);
        assert_eq!(p.incident_id, Some(auto.incident_id));
        assert!(p.text.contains("API"));

        let p = render(
            &auto,
            &state(Lifecycle::Resolved, true),
            &IncidentChange::Resolved(resolution(ResolvedBy::Auto)),
            NotifyOn::Resolved,
            &names(),
            TimestampMs(1),
        );
        assert_eq!(p.title, "Resolved: API is down");

        let p = render(
            &manual,
            &manual_state,
            &IncidentChange::Opened(Opened {
                title: "Checkout slow".into(),
                impact: Impact::Major,
                monitors: vec![mon(2), mon(1)],
                message: Some("Looking now.".into()),
            }),
            NotifyOn::Opened,
            &names(),
            TimestampMs(1),
        );
        assert_eq!(p.title, "Incident: Checkout slow");
        assert!(p.text.contains("Looking now."));
        assert!(p.text.contains("Checkout") && p.text.contains("API"));

        let p = render(
            &manual,
            &manual_state,
            &IncidentChange::Update(update("Found the cause")),
            NotifyOn::Updated,
            &names(),
            TimestampMs(1),
        );
        assert_eq!(p.title, "Update: Checkout slow");
        assert!(p.text.contains("Found the cause"));

        let p = render(
            &manual,
            &manual_state,
            &IncidentChange::Acknowledged,
            NotifyOn::Acknowledged,
            &names(),
            TimestampMs(1),
        );
        assert_eq!(p.title, "Acknowledged: Checkout slow");

        let p = render(
            &maint,
            &maint_state,
            &IncidentChange::Cancelled,
            NotifyOn::Maintenance,
            &names(),
            TimestampMs(1),
        );
        assert_eq!(p.title, "Maintenance cancelled: DB upgrade");

        let sched = IncidentChange::Scheduled(Scheduled {
            title: "DB upgrade".into(),
            monitors: vec![mon(1)],
            starts_at_ms: 1_000_000,
            ends_at_ms: 2_000_000,
            message: None,
        });
        let p = render(
            &maint,
            &maint_state,
            &sched,
            NotifyOn::Maintenance,
            &names(),
            TimestampMs(1),
        );
        assert_eq!(p.title, "Maintenance scheduled: DB upgrade");
        assert!(p.text.contains("1970-01-01T00:16:40.000Z"));

        let merged = IncidentChange::Merged(MergedInto {
            into: IncidentId::from_uuid(Uuid::from_u128(2)),
        });
        let p = render(
            &auto,
            &state(
                Lifecycle::Merged {
                    into: IncidentId::from_uuid(Uuid::from_u128(2)),
                },
                true,
            ),
            &merged,
            NotifyOn::Resolved,
            &names(),
            TimestampMs(1),
        );
        assert_eq!(p.title, "Resolved: API is down");
        assert!(
            p.text
                .starts_with("Merged into incident 00000000-0000-0000-0000-000000000002."),
            "{}",
            p.text
        );

        // An unknown monitor never leaks an id.
        let p = render(
            &identity(IncidentKind::Auto, Some(mon(99))),
            &open,
            &IncidentChange::Confirmed,
            NotifyOn::Opened,
            &names(),
            TimestampMs(1),
        );
        assert!(!p.title.contains(&mon(99).to_string()) && !p.text.contains(&mon(99).to_string()));

        let t = render_test(TimestampMs(5));
        assert_eq!((t.status, t.incident_id), (NotifyOn::Test, None));
    }

    #[test]
    fn payloads_stay_within_their_budget() {
        let manual = identity(IncidentKind::Manual, None);
        let mut st = state(Lifecycle::Open, false);
        st.title = "é".repeat(200);
        st.monitors = vec![mon(1)];
        let nm = BTreeMap::from([(mon(1), "ü".repeat(100))]);
        // 1500 four-byte characters would be 6000 bytes of text.
        let change = IncidentChange::Update(update(&"😀".repeat(1500)));
        let p = render(
            &manual,
            &st,
            &change,
            NotifyOn::Updated,
            &nm,
            TimestampMs(1),
        );
        p.validate().unwrap();
        let json = p.canonical_json().unwrap();
        assert!(json.len() <= MAX_PAYLOAD_BYTES);
        assert!(p.title.chars().count() <= MAX_PAYLOAD_TITLE_CHARS);
        assert!(p.text.chars().count() <= MAX_PAYLOAD_TEXT_CHARS);
        assert_eq!(Payload::parse_canonical(&json).unwrap(), p);

        // The encoder refuses what the parser would reject.
        let over = Payload {
            title: "t".into(),
            text: "😀".repeat(1500),
            status: NotifyOn::Updated,
            incident_id: None,
            occurred_at: TimestampMs(1),
        };
        assert!(over.canonical_json().is_err());
        assert!(Payload::parse_canonical(&format!("{} ", json)).is_err());
        let loud = Payload {
            title: "t\nx".into(),
            ..p
        };
        assert!(loud.validate().is_err());
    }

    #[test]
    fn rendered_text_never_carries_targets_or_probe_messages() {
        // The renderer sees only identity, state, change and names: a Detected event's
        // probe-derived fields and any URL in a monitor name are not copied from elsewhere.
        let auto = identity(IncidentKind::Auto, Some(mon(1)));
        let detected = IncidentChange::Detected(crate::incident::Detected {
            state: "down".into(),
            reason: "rule_met".into(),
        });
        let p = render(
            &auto,
            &state(Lifecycle::Provisional, false),
            &detected,
            NotifyOn::Opened,
            &names(),
            TimestampMs(1),
        );
        assert!(!p.text.contains("rule_met") && !p.text.contains("://"));
    }

    #[test]
    fn notify_on_strings() {
        assert_eq!(NotifyOn::Announcement.as_str(), "announcement");
        for o in [
            NotifyOn::Opened,
            NotifyOn::Resolved,
            NotifyOn::Reopened,
            NotifyOn::Acknowledged,
            NotifyOn::Updated,
            NotifyOn::Maintenance,
            NotifyOn::Announcement,
            NotifyOn::Test,
        ] {
            assert_eq!(NotifyOn::parse(o.as_str()), Some(o));
            assert_eq!(
                serde_json::to_string(&o).unwrap(),
                format!("\"{}\"", o.as_str())
            );
        }
        assert_eq!(NotifyOn::parse("exploded"), None);
    }

    mod announcements {
        use super::super::*;
        use crate::config_doc::{ConfigDocEvent, ConfigDocIdentity, DocChange, DocType};
        use crate::ids::{
            ConfigDocEventId, ConfigDocId, IncidentEventId, IncidentId, NodeId, PrincipalId,
        };
        use crate::monitor::Author;
        use crate::status::{AnnouncementSpec, PageSelector, Severity};
        use crate::time::{RevisionClock, TimestampMs};
        use sha2::{Digest, Sha256};
        use uuid::Uuid;

        const T: i64 = 1_800_000_000_000;

        fn doc(n: u128) -> ConfigDocId {
            ConfigDocId::from_uuid(Uuid::from_u128(n))
        }

        fn identity(doc_type: DocType) -> ConfigDocIdentity {
            ConfigDocIdentity {
                doc_id: doc(1),
                doc_type,
                created_at: TimestampMs(T),
                created_by_node: NodeId::from_uuid(Uuid::from_u128(7)),
                created_by: PrincipalId::cli(),
                created_op: None,
            }
        }

        fn spec(published: bool, notify: bool) -> AnnouncementSpec {
            AnnouncementSpec {
                title: "Planned upgrade".into(),
                body: "We upgrade the database.\nExpect brief errors.".into(),
                severity: Severity::Warning,
                pages: PageSelector::All,
                published,
                starts_at_ms: None,
                ends_at_ms: None,
                notify,
            }
        }

        fn set(n: u128, clock: i64, s: &AnnouncementSpec) -> ConfigDocEvent {
            event(n, clock, DocChange::Set(s.canonical_json().unwrap()))
        }

        fn event(n: u128, clock: i64, change: DocChange) -> ConfigDocEvent {
            ConfigDocEvent {
                event_id: ConfigDocEventId::from_uuid(Uuid::from_u128(n)),
                doc_id: doc(1),
                clock: RevisionClock(clock),
                change,
                author: Author {
                    node_id: NodeId::from_uuid(Uuid::from_u128(8)),
                    principal: PrincipalId::cli(),
                },
                created_at: TimestampMs(clock),
            }
        }

        /// The publication's event id among `events`, given in every rotation.
        fn published(events: &[ConfigDocEvent]) -> Option<u128> {
            let id = identity(DocType::Announcement);
            let mut picked = Vec::new();
            for r in 0..events.len().max(1) {
                let mut rotated = events.to_vec();
                rotated.rotate_left(r);
                picked.push(publication(&id, &rotated).map(|e| e.event_id.as_uuid().as_u128()));
                rotated.reverse();
                picked.push(publication(&id, &rotated).map(|e| e.event_id.as_uuid().as_u128()));
            }
            picked.dedup();
            assert_eq!(
                picked.len(),
                1,
                "the input order changed the pick: {picked:?}"
            );
            picked[0]
        }

        #[test]
        fn publication_is_the_first_published_notifying_set_in_fold_order() {
            let draft = spec(false, true);
            let live = spec(true, true);
            let quiet = spec(true, false);
            // Created published with notify: its first set.
            assert_eq!(published(&[set(1, 10, &live)]), Some(1));
            // A draft, then published: the publishing set. Two at one clock fold by event id.
            let events = [set(1, 10, &draft), set(3, 20, &live), set(2, 20, &live)];
            assert_eq!(published(&events), Some(2));
            // Unpublished and published again: still the first publication.
            let again = [set(1, 10, &live), set(2, 20, &draft), set(3, 30, &live)];
            assert_eq!(published(&again), Some(1));
            // Published without notify, unpublished, then published with it: that one.
            let later = [set(1, 10, &quiet), set(2, 20, &draft), set(3, 30, &live)];
            assert_eq!(published(&later), Some(3));
            // Never published with notify.
            assert_eq!(published(&[set(1, 10, &draft), set(2, 20, &quiet)]), None);
            assert_eq!(published(&[]), None);
            // A deletion is terminal: what came before it in fold order stands, nothing after.
            let deleted_after = [set(1, 10, &live), event(2, 30, DocChange::Deleted)];
            assert_eq!(published(&deleted_after), Some(1));
            let deleted_first = [event(2, 5, DocChange::Deleted), set(1, 10, &live)];
            assert_eq!(published(&deleted_first), None);
            // A set that does not parse counts as no spec.
            let garbled = [set(1, 10, &live), event(2, 5, DocChange::Set("{}".into()))];
            assert_eq!(published(&garbled), Some(1));
            // Only this document's events count, and only for an announcement.
            let mut foreign = set(9, 1, &live);
            foreign.doc_id = doc(2);
            assert_eq!(published(&[foreign, set(1, 10, &draft)]), None);
            let channel = identity(DocType::Channel);
            assert!(publication(&channel, &[set(1, 10, &live)]).is_none());
        }

        #[test]
        fn edits_and_a_late_notify_do_not_notify_again() {
            let live = spec(true, true);
            let mut edited = live.clone();
            edited.title = "Planned upgrade (moved)".into();
            edited.body = "A typo fixed.".into();
            // Edits of a published announcement keep the first publication.
            let edits = [set(1, 10, &live), set(2, 20, &edited), set(3, 30, &live)];
            assert_eq!(published(&edits), Some(1));
            // Turning notify on after publication does not notify.
            let late = [set(1, 10, &spec(true, false)), set(2, 20, &live)];
            assert_eq!(published(&late), None);
            // Turning it off later does not take the publication back.
            let off = [set(1, 10, &live), set(2, 20, &spec(true, false))];
            assert_eq!(published(&off), Some(1));
        }

        #[test]
        fn announcement_notification_ids_are_deterministic() {
            let id = identity(DocType::Announcement);
            let ev = set(5, T + 9_000, &spec(true, true));
            let channel = doc(10);
            let payload = render_announcement(&spec(true, true), TimestampMs(ev.clock.0));
            let a = Notification::for_announcement(channel, &id, &ev, payload.clone());
            let b = Notification::for_announcement(channel, &id, &ev.clone(), payload.clone());
            assert_eq!(a, b);
            let source = NotificationSource::Announcement {
                announcement_id: id.doc_id,
                event_id: ev.event_id,
            };
            assert_eq!(a.source, source);
            assert_eq!(a.notification_id, notification_id(&source, channel));
            assert_eq!(a.on, NotifyOn::Announcement);
            assert!(a.monitor_ids.is_empty());
            assert_eq!(a.created_at, TimestampMs(T + 9_000), "the event's clock");
            assert_eq!(a.created_by_node, ev.author.node_id, "the event's author");
            assert_eq!(a.payload.incident_id, None);
            // `hex(SHA-256(tag ‖ "a" ‖ event id ‖ channel id)[..16])`.
            let digest = Sha256::new()
                .chain_update(b"meshuptime/notification/v1\0")
                .chain_update(b"a")
                .chain_update(ev.event_id.as_uuid().as_bytes())
                .chain_update(channel.as_uuid().as_bytes())
                .finalize();
            assert_eq!(a.notification_id.as_str(), hex::encode(&digest[..16]));
            // Distinct per channel and per event, and from other sources with the same bytes.
            assert_ne!(a.notification_id, notification_id(&source, doc(11)));
            let other = NotificationSource::Announcement {
                announcement_id: id.doc_id,
                event_id: ConfigDocEventId::from_uuid(Uuid::from_u128(6)),
            };
            assert_ne!(a.notification_id, notification_id(&other, channel));
            let incident = NotificationSource::Incident {
                incident_id: IncidentId::from_uuid(Uuid::from_u128(1)),
                event_id: IncidentEventId::from_uuid(Uuid::from_u128(5)),
            };
            assert_ne!(a.notification_id, notification_id(&incident, channel));
            let test = NotificationSource::Test {
                request_id: Uuid::from_u128(5),
            };
            assert_ne!(a.notification_id, notification_id(&test, channel));
        }

        #[test]
        fn announcement_payload_fits_and_names_the_window() {
            let at = TimestampMs(T);
            let mut s = spec(true, true);
            let p = render_announcement(&s, at);
            assert_eq!(p.title, "Announcement: Planned upgrade");
            assert_eq!(
                p.text,
                "We upgrade the database.\nExpect brief errors.\n\nSeverity: warning."
            );
            assert_eq!(
                (p.status, p.incident_id, p.occurred_at),
                (NotifyOn::Announcement, None, at)
            );
            assert_eq!(render_announcement(&s, at), p, "the same everywhere");

            s.starts_at_ms = Some(1_000_000);
            s.ends_at_ms = Some(2_000_000);
            let p = render_announcement(&s, at);
            assert!(
                p.text.ends_with(
                    "\n\nSeverity: warning.\nFrom 1970-01-01T00:16:40.000Z until 1970-01-01T00:33:20.000Z."
                ),
                "{}",
                p.text
            );
            s.ends_at_ms = None;
            assert!(
                render_announcement(&s, at)
                    .text
                    .ends_with("\nFrom 1970-01-01T00:16:40.000Z.")
            );
            s.starts_at_ms = None;
            s.ends_at_ms = Some(2_000_000);
            assert!(
                render_announcement(&s, at)
                    .text
                    .ends_with("\nUntil 1970-01-01T00:33:20.000Z.")
            );

            // The largest text: the body shrinks, the severity and the window stay.
            s.title = "😀".repeat(120);
            s.body = "😀".repeat(2000);
            s.severity = Severity::Critical;
            s.starts_at_ms = Some(1_000_000);
            let p = render_announcement(&s, at);
            p.validate().unwrap();
            let json = p.canonical_json().unwrap();
            assert!(json.len() <= MAX_PAYLOAD_BYTES);
            assert!(json.len() > MAX_PAYLOAD_BYTES - 8, "{}", json.len());
            assert_eq!(Payload::parse_canonical(&json).unwrap(), p);
            assert_eq!(p.title, format!("Announcement: {}", "😀".repeat(120)));
            assert!(p.text.starts_with("😀😀"));
            assert!(
                p.text.ends_with(
                    "…\n\nSeverity: critical.\nFrom 1970-01-01T00:16:40.000Z until 1970-01-01T00:33:20.000Z."
                ),
                "{}",
                p.text
            );
            // Long in characters rather than bytes: cut to the character budget.
            s.title = "t".into();
            s.body = "b".repeat(2000);
            let p = render_announcement(&s, at);
            assert_eq!(p.text.chars().count(), MAX_PAYLOAD_TEXT_CHARS);
            assert!(p.text.contains("b…\n\nSeverity: critical."));
            p.canonical_json().unwrap();
        }
    }
}
