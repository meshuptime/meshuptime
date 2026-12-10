//! A status page's feed and incident pages (design D20): what `{base}/feed.rss`,
//! `{base}/feed.atom` and `{base}/incidents/{id}` are rendered from.
//!
//! - **Feed items** are the page's incidents and maintenance windows active within the last
//!   [`FEED_WINDOW_MS`] (90 days), and its announcements published and started within it, newest
//!   first by their latest public event, at most [`MAX_FEED_ITEMS`].
//!   - Incidents are chosen as the summary chooses them: automatic ones once confirmed, and
//!     manual ones; not merged; affecting one of the page's monitors. An open one is in, and a
//!     resolved one while its resolution is within the window.
//!   - A maintenance window over one of the page's monitors is in from when the page lists it
//!     as upcoming (7 days ahead), while it is in progress, and until its end or its
//!     cancellation is older than the window. A feed reaches further back than the page, never
//!     further ahead.
//!   - A published announcement scoped to the page is in from its start (without one, its
//!     creation: F19) until that is older than the window, expired or not.
//! - **Times.** An incident is published at its start, a window at its first public update (its
//!   scheduling), an announcement as above. Each is updated at its latest public event: an
//!   incident's or window's latest public update (else its publication), an announcement's
//!   latest version, or its start when that is later (it became public then). Nothing is read
//!   for an announcement beyond its head: the catalog holds no more (F19).
//! - **Text.** An incident's or window's public updates as plain text, newest first, at most
//!   [`MAX_FEED_TEXT_UPDATES`] (a window's text begins with the window); an announcement's body.
//! - **Incident pages.** A [`PublicIncidentDetail`] for each incident and window in the feed, and
//!   each one the page's summary lists, with up to [`MAX_DETAIL_UPDATES`] updates.
//!
//! Nothing here is beyond the summary's kinds of data (design D12): titles, display names of
//! this page's components, published messages, statuses and the times of public events; never
//! authors, acknowledgements, detections, confirmations or reasons. Every list is in a total
//! order, so the same inputs give the same items on every node.

use super::summary::{
    Shown, incident_status, incident_title, merged, monitors_of, public_updates, rfc3339,
    rfc3339_opt,
};
use super::uptime::DAY_MS;
use super::{
    AnnouncementDoc, AnnouncementState, MAX_SUMMARY_UPDATES, PublicIncidentStatus, PublicSummary,
    PublicUpdate, PublicUpdateStatus, StatusPageSpec, UPCOMING_MAINTENANCE_MS,
};
use crate::ids::{ConfigDocId, IncidentId};
use crate::incident::{
    Impact, IncidentDetail, IncidentKind, Lifecycle, MaintenancePhase, effective_lifecycle,
    maintenance_phase,
};
use crate::time::TimestampMs;
use serde::{Serialize, Serializer};
use std::borrow::Cow;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use uuid::Uuid;

/// How far back a feed reaches.
pub const FEED_WINDOW_MS: i64 = 90 * DAY_MS;
/// Items a feed holds at most.
pub const MAX_FEED_ITEMS: usize = 50;
/// Updates an incident page lists at most, newest first.
pub const MAX_DETAIL_UPDATES: usize = 100;
/// Updates a feed item's text holds at most, newest first: as many as the page lists.
pub const MAX_FEED_TEXT_UPDATES: usize = MAX_SUMMARY_UPDATES;

/// What a feed item, or an incident page, is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedItemKind {
    Incident,
    Maintenance,
    Announcement,
}

/// Where a feed item stands: an incident's status, a maintenance window's phase, or whether an
/// announcement is still shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FeedStatus {
    Investigating,
    Identified,
    Monitoring,
    Resolved,
    Scheduled,
    InProgress,
    Completed,
    Cancelled,
    Active,
    Expired,
}

impl From<PublicIncidentStatus> for FeedStatus {
    fn from(s: PublicIncidentStatus) -> FeedStatus {
        match s {
            PublicIncidentStatus::Investigating => FeedStatus::Investigating,
            PublicIncidentStatus::Identified => FeedStatus::Identified,
            PublicIncidentStatus::Monitoring => FeedStatus::Monitoring,
            PublicIncidentStatus::Resolved => FeedStatus::Resolved,
        }
    }
}

fn shared_str<S: Serializer>(t: &Arc<str>, s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(t)
}

fn shared_updates<S: Serializer>(u: &Arc<[PublicUpdate]>, s: S) -> Result<S::Ok, S::Error> {
    u.as_ref().serialize(s)
}

/// One entry of a page's feed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FeedItem {
    /// The incident's or the announcement's id (the feed's GUID is `urn:uuid:{id}`).
    pub id: Uuid,
    pub kind: FeedItemKind,
    pub title: String,
    pub status: FeedStatus,
    /// Its latest public event.
    #[serde(serialize_with = "rfc3339")]
    pub updated_at: TimestampMs,
    #[serde(serialize_with = "rfc3339")]
    pub published_at: TimestampMs,
    /// Plain text (see the module doc). Shared by every page that shows the incident.
    #[serde(serialize_with = "shared_str")]
    pub text: Arc<str>,
}

/// An incident or maintenance window as its own page shows it: like
/// [`PublicIncident`](super::PublicIncident), with up to [`MAX_DETAIL_UPDATES`] updates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PublicIncidentDetail {
    pub id: IncidentId,
    /// `incident` or `maintenance`.
    pub kind: FeedItemKind,
    /// The operator's, or `"{display name} outage"` for an automatic incident.
    pub title: String,
    /// An incident's impact; `None` for a window.
    pub impact: Option<Impact>,
    /// An incident's status, or a window's phase.
    pub status: FeedStatus,
    /// An incident's start, or a window's.
    #[serde(serialize_with = "rfc3339")]
    pub started_at: TimestampMs,
    /// A window's end; `None` for an incident.
    #[serde(serialize_with = "rfc3339_opt")]
    pub ends_at: Option<TimestampMs>,
    /// When a resolved incident was resolved; `None` otherwise, and for a window.
    #[serde(serialize_with = "rfc3339_opt")]
    pub resolved_at: Option<TimestampMs>,
    /// Display names of this page's components it affects, in page order.
    pub components: Vec<String>,
    /// Newest first. Shared by every page that shows the incident.
    #[serde(serialize_with = "shared_updates")]
    pub updates: Arc<[PublicUpdate]>,
}

/// What a page's feed and incident pages are computed from.
pub struct FeedInput<'a> {
    pub page_id: ConfigDocId,
    pub spec: &'a StatusPageSpec,
    /// The incidents and maintenance windows that may concern the page, in any order.
    pub incidents: &'a [IncidentDetail],
    /// Their public histories ([`PublicHistories::new`] over the same incidents).
    pub histories: &'a PublicHistories,
    /// Live announcements, in any order.
    pub announcements: &'a [AnnouncementDoc],
    pub now: TimestampMs,
}

/// A page's feed items, and the incident pages it may serve.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PageFeed {
    pub items: Vec<FeedItem>,
    pub details: BTreeMap<IncidentId, PublicIncidentDetail>,
}

/// One incident's public history, the same on every page.
#[derive(Clone, Debug)]
struct History {
    /// Newest first, at most [`MAX_DETAIL_UPDATES`].
    updates: Arc<[PublicUpdate]>,
    /// Its latest and earliest public updates, of all of them.
    latest: Option<TimestampMs>,
    earliest: Option<TimestampMs>,
    text: Arc<str>,
    /// The events it was computed from: an incident with more is computed again.
    events: usize,
}

/// The public history of each incident, computed once and shared by every page that shows it:
/// a page's feed and incident pages copy no update text.
#[derive(Debug, Default)]
pub struct PublicHistories {
    by_id: BTreeMap<IncidentId, History>,
}

impl PublicHistories {
    pub fn new(incidents: &[IncidentDetail]) -> PublicHistories {
        PublicHistories {
            by_id: incidents
                .iter()
                .filter(|d| !merged(d))
                .map(|d| (d.identity.incident_id, history(d)))
                .collect(),
        }
    }

    /// `d`'s history: kept, or computed now when it is not kept as `d` is (events are only
    /// ever added).
    fn of(&self, d: &IncidentDetail) -> Cow<'_, History> {
        match self.by_id.get(&d.identity.incident_id) {
            Some(h) if h.events == d.events.len() => Cow::Borrowed(h),
            _ => Cow::Owned(history(d)),
        }
    }
}

fn history(d: &IncidentDetail) -> History {
    let mut updates = Vec::new();
    let (mut latest, mut earliest) = (None, None);
    for u in public_updates(d) {
        latest.get_or_insert(u.at);
        earliest = Some(u.at);
        if updates.len() < MAX_DETAIL_UPDATES {
            updates.push(u);
        }
    }
    let text = feed_text(d, &updates[..updates.len().min(MAX_FEED_TEXT_UPDATES)]);
    History {
        updates: updates.into(),
        latest,
        earliest,
        text: text.into(),
        events: d.events.len(),
    }
}

/// `2026-12-07 14:03 UTC`.
fn plain_time(t: TimestampMs) -> String {
    jiff::Timestamp::from_millisecond(t.0).map_or_else(
        |_| t.0.to_string(),
        |t| t.strftime("%Y-%m-%d %H:%M UTC").to_string(),
    )
}

fn update_label(s: PublicUpdateStatus) -> &'static str {
    match s {
        PublicUpdateStatus::Investigating => "Investigating",
        PublicUpdateStatus::Identified => "Identified",
        PublicUpdateStatus::Monitoring => "Monitoring",
        PublicUpdateStatus::Resolved => "Resolved",
        PublicUpdateStatus::Reopened => "Reopened",
        PublicUpdateStatus::Scheduled => "Scheduled",
        PublicUpdateStatus::Cancelled => "Cancelled",
    }
}

/// The plain text of a feed item: a window's times, then each update's status, time and
/// message, newest first, separated by blank lines.
fn feed_text(d: &IncidentDetail, updates: &[PublicUpdate]) -> String {
    let mut parts = Vec::with_capacity(updates.len() + 1);
    if d.identity.kind == IncidentKind::Maintenance
        && let Some(w) = d.state.window
    {
        parts.push(format!(
            "Maintenance window: {} to {}",
            plain_time(w.starts_at),
            plain_time(w.ends_at)
        ));
    }
    for u in updates {
        let head = format!("{} — {}", update_label(u.status), plain_time(u.at));
        parts.push(match &u.message {
            Some(message) => format!("{head}\n{message}"),
            None => head,
        });
    }
    parts.join("\n\n")
}

/// Where a candidate comes from.
enum Source<'a> {
    Incident {
        d: &'a IncidentDetail,
        history: Cow<'a, History>,
        resolved_at: Option<TimestampMs>,
    },
    Announcement(&'a AnnouncementDoc),
}

/// An item the page could list, before the cut.
struct Pick<'a> {
    kind: FeedItemKind,
    id: Uuid,
    status: FeedStatus,
    published_at: TimestampMs,
    updated_at: TimestampMs,
    source: Source<'a>,
}

impl Pick<'_> {
    /// Newest first by the latest public event, then by kind and id: a total order.
    fn order(&self) -> (Reverse<TimestampMs>, FeedItemKind, Uuid) {
        (Reverse(self.updated_at), self.kind, self.id)
    }
}

fn pick_incident<'a>(
    d: &'a IncidentDetail,
    shown: &Shown<'_>,
    histories: &'a PublicHistories,
    now: TimestampMs,
) -> Option<Pick<'a>> {
    if merged(d) {
        return None;
    }
    let since = now.0.saturating_sub(FEED_WINDOW_MS);
    let (kind, status, resolved_at, monitors) = match d.identity.kind {
        IncidentKind::Auto if d.state.confirmed_at.is_none() => return None,
        IncidentKind::Auto | IncidentKind::Manual => {
            let (lifecycle, resolved_at) = effective_lifecycle(&d.state, d.identity.kind, now);
            let resolved = match lifecycle {
                Lifecycle::Provisional | Lifecycle::Open => false,
                Lifecycle::Resolved => true,
                Lifecycle::Merged { .. } => return None,
            };
            if resolved && !resolved_at.is_some_and(|r| r.0 >= since) {
                return None;
            }
            (
                FeedItemKind::Incident,
                FeedStatus::from(incident_status(d, resolved)),
                resolved_at.filter(|_| resolved),
                Cow::Owned(monitors_of(d)),
            )
        }
        IncidentKind::Maintenance => {
            let window = d.state.window?;
            // Never further ahead than the page lists upcoming windows.
            let listed_ahead = window.starts_at.0 <= now.0.saturating_add(UPCOMING_MAINTENANCE_MS);
            let status = match maintenance_phase(&d.state, now)? {
                MaintenancePhase::Scheduled if listed_ahead => FeedStatus::Scheduled,
                MaintenancePhase::InProgress => FeedStatus::InProgress,
                MaintenancePhase::Completed if window.ends_at.0 >= since => FeedStatus::Completed,
                MaintenancePhase::Cancelled
                    if listed_ahead && d.state.cancelled_at.is_some_and(|c| c.0 >= since) =>
                {
                    FeedStatus::Cancelled
                }
                _ => return None,
            };
            (
                FeedItemKind::Maintenance,
                status,
                None,
                Cow::Borrowed(d.state.monitors.as_slice()),
            )
        }
    };
    if !shown.shows_any(&monitors) {
        return None;
    }
    let history = histories.of(d);
    let published_at = match kind {
        FeedItemKind::Maintenance => history.earliest.unwrap_or(d.identity.opened_at),
        _ => d.identity.opened_at,
    };
    let updated_at = history.latest.map_or(published_at, |l| l.max(published_at));
    Some(Pick {
        kind,
        id: d.identity.incident_id.as_uuid(),
        status,
        published_at,
        updated_at,
        source: Source::Incident {
            d,
            history,
            resolved_at,
        },
    })
}

fn pick_announcement(a: &AnnouncementDoc, page: ConfigDocId, now: TimestampMs) -> Option<Pick<'_>> {
    if !a.spec.published || !a.spec.pages.covers(page) {
        return None;
    }
    // F19: published at its start, else its creation.
    let published_at = a.spec.starts_at_ms.map_or(a.created_at, TimestampMs);
    if published_at > now || published_at.0 < now.0.saturating_sub(FEED_WINDOW_MS) {
        return None;
    }
    let status = match a.spec.state(now) {
        AnnouncementState::Active => FeedStatus::Active,
        AnnouncementState::Expired => FeedStatus::Expired,
        AnnouncementState::Draft | AnnouncementState::Scheduled => return None,
    };
    Some(Pick {
        kind: FeedItemKind::Announcement,
        id: a.id.as_uuid(),
        status,
        published_at,
        updated_at: a.updated_at.max(published_at),
        source: Source::Announcement(a),
    })
}

/// The feed of `input`'s page, and a detail for each of its incidents and windows and for each
/// in `listed`.
fn feed_of(input: &FeedInput<'_>, listed: &BTreeSet<IncidentId>) -> PageFeed {
    let shown = Shown::of(input.spec);
    let mut picks: Vec<Pick<'_>> = input
        .incidents
        .iter()
        .filter_map(|d| pick_incident(d, &shown, input.histories, input.now))
        .chain(
            input
                .announcements
                .iter()
                .filter_map(|a| pick_announcement(a, input.page_id, input.now)),
        )
        .collect();
    picks.sort_by_key(Pick::order);
    let mut feed = PageFeed::default();
    for (n, pick) in picks.into_iter().enumerate() {
        let in_feed = n < MAX_FEED_ITEMS;
        let (title, text) = match &pick.source {
            Source::Incident { d, history, .. } => {
                let wanted = in_feed || listed.contains(&d.identity.incident_id);
                if !wanted {
                    continue;
                }
                (incident_title(d, &shown), history.text.clone())
            }
            Source::Announcement(a) => {
                if !in_feed {
                    continue;
                }
                (a.spec.title.clone(), Arc::from(a.spec.body.as_str()))
            }
        };
        if let Source::Incident {
            d,
            history,
            resolved_at,
        } = &pick.source
        {
            let window = d
                .state
                .window
                .filter(|_| pick.kind == FeedItemKind::Maintenance);
            let components = match pick.kind {
                FeedItemKind::Maintenance => shown.names(&d.state.monitors),
                _ => shown.names(&monitors_of(d)),
            };
            feed.details.insert(
                d.identity.incident_id,
                PublicIncidentDetail {
                    id: d.identity.incident_id,
                    kind: pick.kind,
                    title: title.clone(),
                    impact: d.state.impact.filter(|_| window.is_none()),
                    status: pick.status,
                    started_at: window.map_or(d.identity.opened_at, |w| w.starts_at),
                    ends_at: window.map(|w| w.ends_at),
                    resolved_at: *resolved_at,
                    components,
                    updates: history.updates.clone(),
                },
            );
        }
        if in_feed {
            feed.items.push(FeedItem {
                id: pick.id,
                kind: pick.kind,
                title,
                status: pick.status,
                updated_at: pick.updated_at,
                published_at: pick.published_at,
                text,
            });
        }
    }
    feed
}

/// The page's feed items, and a [`PublicIncidentDetail`] for each incident and window among
/// them and each one `summary` (the page's own) lists: every incident page the page links to.
pub fn page_feed(input: &FeedInput<'_>, summary: &PublicSummary) -> PageFeed {
    let listed: BTreeSet<IncidentId> = summary
        .incidents
        .active
        .iter()
        .chain(&summary.incidents.recent)
        .map(|i| i.id)
        .chain(
            summary
                .maintenance
                .active
                .iter()
                .chain(&summary.maintenance.upcoming)
                .map(|m| m.id),
        )
        .collect();
    feed_of(input, &listed)
}

/// The feed items of page `page_id` (see the module doc).
pub fn feed_items(
    page_id: ConfigDocId,
    spec: &StatusPageSpec,
    incidents: &[IncidentDetail],
    announcements: &[AnnouncementDoc],
    now: TimestampMs,
) -> Vec<FeedItem> {
    let histories = PublicHistories::new(incidents);
    feed_of(
        &FeedInput {
            page_id,
            spec,
            incidents,
            histories: &histories,
            announcements,
            now,
        },
        &BTreeSet::new(),
    )
    .items
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::{ConfigDocId, MonitorId};
    use crate::incident::{Impact, IncidentDetail, Progress};
    use crate::status::fixtures::{
        DAY, HOUR, MINUTE, T0, auto, incident_id, maintenance, manual, monitor,
    };
    use crate::status::{
        AnnouncementDoc, AnnouncementSpec, Component, PageSelector, Section, Severity,
        StatusPageInput, StatusPageSpec, SummaryInput, summarize,
    };
    use crate::time::TimestampMs;
    use std::collections::BTreeMap;
    use uuid::Uuid;

    const NOW: i64 = T0 + 12 * HOUR;

    fn page_id(n: u128) -> ConfigDocId {
        ConfigDocId::from_uuid(Uuid::from_u128(0xFA6E_0000 + n))
    }

    fn spec(components: &[(MonitorId, &str)]) -> StatusPageSpec {
        StatusPageInput {
            slug: "status".into(),
            title: "Acme status".into(),
            description: String::new(),
            home_url: None,
            public: true,
            uptime_days: 0,
            domains: vec![],
            sections: vec![Section {
                name: "Services".into(),
                components: components
                    .iter()
                    .map(|(m, n)| Component {
                        monitor_id: *m,
                        name: (*n).into(),
                    })
                    .collect(),
            }],
        }
        .into_spec()
        .unwrap()
    }

    /// An announcement created at `created`, last written at `head`, over `[starts, ends)`.
    fn notice(
        n: u128,
        created: i64,
        head: i64,
        starts: Option<i64>,
        ends: Option<i64>,
        pages: PageSelector,
    ) -> AnnouncementDoc {
        AnnouncementDoc {
            id: ConfigDocId::from_uuid(Uuid::from_u128(0xA770_0000 + n)),
            created_at: TimestampMs(created),
            updated_at: TimestampMs(head),
            spec: AnnouncementSpec {
                title: format!("Notice {n}"),
                body: format!("Body of notice {n}"),
                severity: Severity::Info,
                pages,
                published: true,
                starts_at_ms: starts,
                ends_at_ms: ends,
                notify: false,
            },
        }
    }

    fn notice_id(n: u128) -> Uuid {
        Uuid::from_u128(0xA770_0000 + n)
    }

    fn summary(
        page: ConfigDocId,
        spec: &StatusPageSpec,
        incidents: &[IncidentDetail],
        announcements: &[AnnouncementDoc],
    ) -> crate::status::PublicSummary {
        summarize(&SummaryInput {
            page_id: page,
            spec,
            health: &BTreeMap::new(),
            incidents,
            announcements,
            monitor_created: &BTreeMap::new(),
            now: TimestampMs(NOW),
            as_of_minute: TimestampMs(NOW),
        })
    }

    #[test]
    fn feed_items_window_order_and_cap() {
        use FeedItemKind::{Announcement as A, Incident as I, Maintenance as M};
        use FeedStatus as S;
        let (a, b) = (monitor(1), monitor(2));
        let spec = spec(&[(a, "API"), (b, "CDN")]);
        let page = page_id(1);
        let incidents = vec![
            // Opened 10 days ago, updated, resolved 9 days ago: in.
            manual(1, NOW - 10 * DAY, "Slow API", Impact::Minor, &[a])
                .update(NOW - 10 * DAY + HOUR, Progress::Identified, "Found it")
                .resolved_saying(NOW - 9 * DAY, "Fixed")
                .detail(),
            // Resolved 91 days ago: out.
            manual(2, NOW - 100 * DAY, "Old", Impact::Minor, &[a])
                .resolved(NOW - 91 * DAY)
                .detail(),
            // Opened 100 days ago, resolved 89 days ago: active within the window, in.
            manual(3, NOW - 100 * DAY, "Long", Impact::Major, &[b])
                .resolved(NOW - 89 * DAY)
                .detail(),
            // Confirmed and open for 120 days, without a public update: in, at its start.
            auto(4, a, NOW - 120 * DAY)
                .confirmed(NOW - 120 * DAY + MINUTE)
                .detail(),
            // Never confirmed: out.
            auto(5, b, NOW - HOUR).detail(),
            // A window completed 30 days ago: in.
            maintenance(
                6,
                NOW - 40 * DAY,
                "DB upgrade",
                &[a],
                NOW - 31 * DAY,
                NOW - 30 * DAY,
            )
            .detail(),
            // Completed 91 days ago: out.
            maintenance(
                7,
                NOW - 100 * DAY,
                "Older",
                &[a],
                NOW - 92 * DAY,
                NOW - 91 * DAY,
            )
            .detail(),
            // Starting in 3 days, as the page shows it: in.
            maintenance(
                8,
                NOW - 2 * DAY,
                "Soon",
                &[b],
                NOW + 3 * DAY,
                NOW + 3 * DAY + HOUR,
            )
            .detail(),
            // Starting in 30 days, beyond what the page shows: out.
            maintenance(
                9,
                NOW - DAY,
                "Later",
                &[b],
                NOW + 30 * DAY,
                NOW + 30 * DAY + HOUR,
            )
            .detail(),
            // In progress: in.
            maintenance(10, NOW - 3 * DAY, "Now", &[a], NOW - HOUR, NOW + HOUR).detail(),
            // Cancelled two days ago: in.
            maintenance(
                11,
                NOW - 5 * DAY,
                "Called off",
                &[a],
                NOW + DAY,
                NOW + DAY + HOUR,
            )
            .cancelled(NOW - 2 * DAY)
            .detail(),
        ];
        let all = PageSelector::All;
        let announcements = vec![
            // Published without a start 5 days ago, last written 4 days ago: in.
            notice(1, NOW - 5 * DAY, NOW - 4 * DAY, None, None, all.clone()),
            // Started 95 days ago: out.
            notice(
                2,
                NOW - 96 * DAY,
                NOW - 96 * DAY,
                Some(NOW - 95 * DAY),
                None,
                all.clone(),
            ),
            // Starts tomorrow: out.
            notice(3, NOW - DAY, NOW - DAY, Some(NOW + DAY), None, all.clone()),
            // Over 20 to 10 days ago, written before it started: in, expired.
            notice(
                4,
                NOW - 22 * DAY,
                NOW - 21 * DAY,
                Some(NOW - 20 * DAY),
                Some(NOW - 10 * DAY),
                all.clone(),
            ),
            // Written yesterday to start 6 hours ago: in, at its start.
            notice(
                5,
                NOW - DAY,
                NOW - DAY,
                Some(NOW - 6 * HOUR),
                None,
                all.clone(),
            ),
        ];
        let items = feed_items(page, &spec, &incidents, &announcements, TimestampMs(NOW));
        let got: Vec<(FeedItemKind, Uuid, FeedStatus)> =
            items.iter().map(|i| (i.kind, i.id, i.status)).collect();
        let inc = |n: u128| incident_id(n).as_uuid();
        assert_eq!(
            got,
            vec![
                (A, notice_id(5), S::Active),
                // A tie on the latest public event: by kind, then id.
                (M, inc(8), S::Scheduled),
                (M, inc(11), S::Cancelled),
                (M, inc(10), S::InProgress),
                (A, notice_id(1), S::Active),
                (I, inc(1), S::Resolved),
                (A, notice_id(4), S::Expired),
                (M, inc(6), S::Completed),
                (I, inc(3), S::Resolved),
                (I, inc(4), S::Investigating),
            ]
        );
        let by_id = |id: Uuid| items.iter().find(|i| i.id == id).unwrap();
        // Times: published at the start (or creation), updated at the latest public event.
        let at = |i: &FeedItem| (i.published_at.0, i.updated_at.0);
        assert_eq!(at(by_id(inc(1))), (NOW - 10 * DAY, NOW - 9 * DAY));
        assert_eq!(at(by_id(inc(4))), (NOW - 120 * DAY, NOW - 120 * DAY));
        assert_eq!(at(by_id(inc(11))), (NOW - 5 * DAY, NOW - 2 * DAY));
        assert_eq!(at(by_id(notice_id(1))), (NOW - 5 * DAY, NOW - 4 * DAY));
        assert_eq!(at(by_id(notice_id(4))), (NOW - 20 * DAY, NOW - 20 * DAY));
        assert_eq!(at(by_id(notice_id(5))), (NOW - 6 * HOUR, NOW - 6 * HOUR));
        // Titles: the operator's, or the component's display name for an automatic incident.
        assert_eq!(by_id(inc(1)).title, "Slow API");
        assert_eq!(by_id(inc(4)).title, "API outage");
        assert_eq!(by_id(notice_id(1)).title, "Notice 1");
        // Plain text of the public updates, newest first; an announcement's body.
        assert_eq!(
            &*by_id(inc(1)).text,
            "Resolved — 2027-01-06 12:00 UTC\nFixed\n\n\
             Identified — 2027-01-05 13:00 UTC\nFound it\n\n\
             Investigating — 2027-01-05 12:00 UTC\nSlow API opened"
        );
        assert_eq!(
            &*by_id(inc(10)).text,
            "Maintenance window: 2027-01-15 11:00 UTC to 2027-01-15 13:00 UTC\n\n\
             Scheduled — 2027-01-12 12:00 UTC\nNow scheduled"
        );
        assert_eq!(&*by_id(inc(4)).text, "");
        assert_eq!(&*by_id(notice_id(1)).text, "Body of notice 1");

        // At most 50, the newest; a text holds at most 20 updates.
        let mut many: Vec<IncidentDetail> = (1..=60)
            .map(|n| {
                manual(
                    100 + n,
                    NOW - i64::try_from(n).unwrap() * HOUR,
                    "Busy",
                    Impact::Minor,
                    &[a],
                )
                .detail()
            })
            .collect();
        let mut chatty = manual(200, NOW - 30 * MINUTE, "Chatty", Impact::Minor, &[a]);
        for u in 0..25 {
            chatty = chatty.update(NOW - 29 * MINUTE + u, Progress::Monitoring, "still");
        }
        many.push(chatty.detail());
        let items = feed_items(page, &spec, &many, &[], TimestampMs(NOW));
        assert_eq!(items.len(), MAX_FEED_ITEMS);
        assert_eq!(items[0].id, inc(200));
        assert_eq!(items[0].text.matches(" UTC\n").count(), 20);
        assert_eq!(items[MAX_FEED_ITEMS - 1].id, inc(100 + 49));
        // The same inputs, the same items, in any input order.
        many.reverse();
        assert_eq!(feed_items(page, &spec, &many, &[], TimestampMs(NOW)), items);
    }

    #[test]
    fn feed_items_respect_the_page_and_publication() {
        let (a, other) = (monitor(1), monitor(2));
        let spec = spec(&[(a, "API")]);
        let (page, elsewhere) = (page_id(1), page_id(2));
        let incidents = vec![
            // Only another page's monitor: out.
            manual(1, NOW - DAY, "Not here", Impact::Major, &[other]).detail(),
            // Merged into another incident: out.
            manual(2, NOW - DAY, "Duplicate", Impact::Major, &[a])
                .merged_into(incident_id(3))
                .detail(),
            // Detected with a probe reason, confirmed, acknowledged by a user: shown, without
            // any of that.
            auto(3, a, NOW - 2 * HOUR)
                .detected_as(NOW - 2 * HOUR, "down", "secret_probe_reason")
                .confirmed(NOW - 2 * HOUR + MINUTE)
                .acknowledged(NOW - HOUR)
                .resolved(NOW - 30 * MINUTE)
                .detail(),
            // A window over another page's monitor only: out.
            maintenance(4, NOW - DAY, "Elsewhere", &[other], NOW - HOUR, NOW + HOUR).detail(),
        ];
        let draft = AnnouncementDoc {
            spec: AnnouncementSpec {
                published: false,
                ..notice(1, NOW - DAY, NOW - DAY, None, None, PageSelector::All).spec
            },
            ..notice(1, NOW - DAY, NOW - DAY, None, None, PageSelector::All)
        };
        let announcements = vec![
            draft,
            notice(
                2,
                NOW - DAY,
                NOW - DAY,
                None,
                None,
                PageSelector::Only(vec![elsewhere]),
            ),
            notice(
                3,
                NOW - DAY,
                NOW - DAY,
                None,
                None,
                PageSelector::Only(vec![page]),
            ),
            notice(4, NOW - DAY, NOW - DAY, None, None, PageSelector::All),
        ];
        let items = feed_items(page, &spec, &incidents, &announcements, TimestampMs(NOW));
        let ids: Vec<Uuid> = items.iter().map(|i| i.id).collect();
        // The resolved automatic incident, then the two announcements this page shows (a tie on
        // the latest public event: by id).
        assert_eq!(
            ids,
            vec![incident_id(3).as_uuid(), notice_id(3), notice_id(4)]
        );
        let shown = &items[0];
        assert_eq!(shown.title, "API outage");
        assert_eq!(shown.status, FeedStatus::Resolved);
        // Its public events only: the resolution; not the detection, its reason, the
        // confirmation, the acknowledgement or anyone who wrote them.
        assert_eq!(&*shown.text, "Resolved — 2027-01-15 11:30 UTC");
        let json = serde_json::to_string(&items).unwrap();
        for secret in [
            "secret_probe_reason",
            "rule_met",
            "user:",
            "system",
            "acknowledg",
            "Not here",
            "Duplicate",
            "Elsewhere",
            "Notice 1",
            "Notice 2",
        ] {
            assert!(!json.contains(secret), "{secret} in {json}");
        }
        // Another page over the other monitor sees what this one does not.
        let theirs = spec_for_other(other);
        let items = feed_items(
            elsewhere,
            &theirs,
            &incidents,
            &announcements,
            TimestampMs(NOW),
        );
        let ids: Vec<Uuid> = items.iter().map(|i| i.id).collect();
        // All four were last updated a day ago: incidents, windows, announcements; then by id.
        assert_eq!(
            ids,
            vec![
                incident_id(1).as_uuid(),
                incident_id(4).as_uuid(),
                notice_id(2),
                notice_id(4)
            ]
        );
    }

    fn spec_for_other(m: MonitorId) -> StatusPageSpec {
        spec(&[(m, "Other")])
    }

    #[test]
    fn incident_details_cover_the_feed_and_the_page() {
        let a = monitor(1);
        let spec = spec(&[(a, "API")]);
        let page = page_id(1);
        // 55 incidents resolved within the window push an old open one out of the feed; the
        // page still lists it, so it has a page of its own.
        let mut incidents: Vec<IncidentDetail> = (1..=55)
            .map(|n| {
                manual(n, NOW - 3 * DAY, "Busy", Impact::Minor, &[a])
                    .resolved(NOW - 2 * DAY + i64::try_from(n).unwrap() * MINUTE)
                    .detail()
            })
            .collect();
        incidents.push(manual(60, NOW - 80 * DAY, "Lingering", Impact::Major, &[a]).detail());
        let mut long = manual(61, NOW - DAY, "Long", Impact::Critical, &[a]);
        for u in 0..120 {
            long = long.update(
                NOW - DAY + 1 + u,
                Progress::Monitoring,
                &format!("update {u}"),
            );
        }
        incidents.push(long.detail());
        incidents
            .push(maintenance(62, NOW - DAY, "Window", &[a], NOW + DAY, NOW + DAY + HOUR).detail());
        // Not shown: never confirmed.
        incidents.push(auto(63, a, NOW - HOUR).detail());
        let histories = PublicHistories::new(&incidents);
        let listed = summary(page, &spec, &incidents, &[]);
        let feed = page_feed(
            &FeedInput {
                page_id: page,
                spec: &spec,
                incidents: &incidents,
                histories: &histories,
                announcements: &[],
                now: TimestampMs(NOW),
            },
            &listed,
        );
        assert_eq!(feed.items.len(), MAX_FEED_ITEMS);
        assert_eq!(
            feed.items,
            feed_items(page, &spec, &incidents, &[], TimestampMs(NOW)),
            "the same items as feed_items"
        );
        let lingering = incident_id(60);
        assert!(feed.items.iter().all(|i| i.id != lingering.as_uuid()));
        assert!(listed.incidents.active.iter().any(|i| i.id == lingering));
        // A detail for every incident and window of the feed, and every one the page lists;
        // nothing else.
        let mut expected: Vec<IncidentId> = feed
            .items
            .iter()
            .filter(|i| i.kind != FeedItemKind::Announcement)
            .map(|i| IncidentId::from_uuid(i.id))
            .collect();
        expected.push(lingering);
        expected.sort();
        assert_eq!(feed.details.keys().copied().collect::<Vec<_>>(), expected);
        assert!(!feed.details.contains_key(&incident_id(63)));
        // Up to 100 updates, newest first.
        let detail = &feed.details[&incident_id(61)];
        assert_eq!(detail.updates.len(), MAX_DETAIL_UPDATES);
        assert_eq!(detail.updates[0].message.as_deref(), Some("update 119"));
        assert_eq!(detail.kind, FeedItemKind::Incident);
        assert_eq!(detail.title, "Long");
        assert_eq!(detail.impact, Some(Impact::Critical));
        assert_eq!(detail.status, FeedStatus::Monitoring);
        assert_eq!(detail.started_at, TimestampMs(NOW - DAY));
        assert_eq!((detail.ends_at, detail.resolved_at), (None, None));
        assert_eq!(detail.components, ["API"]);
        // A window: its own times, no impact.
        let window = &feed.details[&incident_id(62)];
        assert_eq!(window.kind, FeedItemKind::Maintenance);
        assert_eq!(window.status, FeedStatus::Scheduled);
        assert_eq!(window.impact, None);
        assert_eq!(
            (window.started_at, window.ends_at),
            (TimestampMs(NOW + DAY), Some(TimestampMs(NOW + DAY + HOUR)))
        );
        // A resolved incident's time of resolution.
        assert_eq!(
            feed.details[&incident_id(55)].resolved_at,
            Some(TimestampMs(NOW - 2 * DAY + 55 * MINUTE))
        );
        // The histories are shared: every page showing an incident holds the same updates.
        let again = page_feed(
            &FeedInput {
                page_id: page_id(2),
                spec: &spec,
                incidents: &incidents,
                histories: &histories,
                announcements: &[],
                now: TimestampMs(NOW),
            },
            &summary(page_id(2), &spec, &incidents, &[]),
        );
        assert!(std::sync::Arc::ptr_eq(
            &detail.updates,
            &again.details[&incident_id(61)].updates
        ));
        assert!(std::sync::Arc::ptr_eq(
            &feed.items[0].text,
            &again.items[0].text
        ));
    }
}
