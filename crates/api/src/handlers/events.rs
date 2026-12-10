//! `GET /api/v1/events`: this node's live events as Server-Sent Events (design Part B §B2).
//!
//! A stream subscribes to the node's event hub for topics its caller may read, and holds one
//! of the node's stream slots (and one of its caller's) until it is dropped. It ends after its
//! lifetime, when its credential no longer authenticates or covers its topics at a re-check,
//! after the `resync` of a client that fell behind, when the node shuts down, or when the
//! client goes away. Limits and timings come from [`StreamSettings`](crate::StreamSettings)
//! (config `[streams]`). Nothing on the way buffers or compresses a stream: each frame is
//! written when it is produced.

use crate::dto::events::EventsQuery;
use crate::extract::ApiQuery;
use crate::streams::Slot;
use crate::{ApiError, AppState, Auth, Problem};
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderName, HeaderValue, header};
use axum::response::Response;
use futures::StreamExt;
use meshuptime_application::{AppError, AuthService, Event, Item, Principal, Subscription, Topic};
use meshuptime_domain::auth::Scope;
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, Interval, MissedTickBehavior, Sleep};
use tokio_util::sync::WaitForCancellationFutureOwned;

const LAST_EVENT_ID: &str = "last-event-id";
const TOPICS: [Topic; 5] = [
    Topic::Health,
    Topic::Incidents,
    Topic::Mesh,
    Topic::StatusPages,
    Topic::Announcements,
];

const KEEP_ALIVE: &[u8] = b": keep-alive\n\n";
const RESYNC: &[u8] = b"event: resync\ndata: {}\n\n";
const END: &[u8] = b"event: end\ndata: {}\n\n";
const REVOKED: &[u8] = b"event: revoked\ndata: {}\n\n";

/// The permission a topic needs: that of the REST reads its events mirror.
fn read_scope(topic: Topic) -> Scope {
    match topic {
        Topic::Health => Scope::MonitorsRead,
        Topic::Incidents => Scope::IncidentsRead,
        Topic::Mesh => Scope::MeshRead,
        Topic::StatusPages => Scope::StatusPagesRead,
        Topic::Announcements => Scope::AnnouncementsRead,
    }
}

/// `principal` may read every one of `topics`; otherwise 403 naming the first scope it lacks.
fn covers(principal: &Principal, topics: &BTreeSet<Topic>) -> Result<(), AppError> {
    topics
        .iter()
        .try_for_each(|t| principal.require(read_scope(*t)))
}

/// The topics named in `requested` (comma-separated; 400 for an unknown one), or without it
/// every topic `principal` may read; 403 naming the first scope missing.
fn topics(principal: &Principal, requested: Option<&str>) -> Result<BTreeSet<Topic>, ApiError> {
    let topics: BTreeSet<Topic> = match requested {
        Some(list) => list
            .split(',')
            .map(|name| {
                Topic::parse(name).ok_or_else(|| {
                    ApiError::InvalidRequest(format!(
                        "unknown topic {name:?}: topics are health, incidents, mesh, status_pages and announcements"
                    ))
                })
            })
            .collect::<Result<_, _>>()?,
        None => TOPICS
            .into_iter()
            .filter(|t| principal.permissions().allows(read_scope(*t)))
            .collect(),
    };
    if topics.is_empty() {
        // Nothing readable: name what the first topic needs.
        return Err(ApiError::Forbidden {
            scope: read_scope(TOPICS[0]).to_string(),
        });
    }
    covers(principal, &topics)?;
    Ok(topics)
}

/// Stream live events.
#[utoipa::path(
    get,
    path = "/api/v1/events",
    tag = "events",
    description = "Server-Sent Events of this node's changes, for EventSource or any streaming \
HTTP client. Choose topics with `topics` (comma-separated): `health` needs `monitors:read`, \
`incidents` needs `incidents:read`, `mesh` needs `mesh:read`, `status_pages` needs `status_pages:read`, \
and `announcements` needs `announcements:read`; without it, every topic the \
caller may read. An unknown topic is a 400 and a topic without its permission a 403, before \
anything is streamed. Events are emitted only when something changed; their data repeats only \
what the REST reads of the topic show.\n\n\
Each event is an `id` (`<boot>-<seq>`, increasing), an `event` (its kind) and one line of JSON \
`data`:\n\
- `monitor.health` (`HealthEvent`): a monitor's name, state, reason, counted or failing changed, \
or it appeared;\n\
- `monitor.removed` (`MonitorRemovedEvent`): a monitor is no longer watched;\n\
- `health.reload` (`HealthReloadEvent`): one health evaluation changed more than 128 monitors, \
fetch the health list again;\n\
- `incident.changed` (`IncidentChangedEvent`): an incident gained events;\n\
- `incidents.reload` (`IncidentsReloadEvent`): this node missed incident changes, fetch the list \
again;\n\
- `mesh.member` (`MeshMemberEvent`): a peer's liveness changed, it appeared or it left the view;\n\
- `mesh.local` (`MeshLocalEvent`): this node's isolation started or ended;\n\
- `status_page.changed`, `status_page.removed`, `status_pages.reload`: the page document or its public status changed;\n\
- `announcement.changed`, `announcement.removed`, `announcements.reload`: the announcement document or its scheduled state changed.\n\n\
Control events carry `{}` and no id: `resync` (events were missed: fetch a snapshot; if the \
client fell behind, the stream ends after it), `end` (the stream reached its lifetime, one hour \
by default, the node is shutting down, or the credential could not be checked: reconnect), \
`revoked` (the credential was revoked or no longer covers the topics: do not reconnect with \
it). The credential is checked every minute by default. A comment (`: keep-alive`) is sent \
every 15 seconds by default.\n\n\
To resume, reconnect with the last `id` received in `Last-Event-ID` (as EventSource does) or \
`last_event_id`: the events since then are replayed in order while this node still holds them \
(its last 1024, since it started); otherwise the stream starts with `resync`. Ids belong to the \
node: after switching nodes, expect `resync`. A node serves at most 1000 streams at once, and \
at most 100 for one caller (a user, all its sessions and tokens together), by default: beyond \
either it answers 429 `too-many-streams` with `Retry-After`.",
    params(
        EventsQuery,
        ("Last-Event-ID" = Option<String>, Header, description = "The `id` of the last event received (sent by EventSource when it reconnects)"),
    ),
    responses(
        (status = 200, description = "The event stream; it is never buffered or compressed", content_type = "text/event-stream", body = String,
            headers(
                ("Cache-Control" = String, description = "`no-cache`"),
                ("X-Accel-Buffering" = String, description = "`no`: proxies must not buffer the stream"),
            )),
        (status = 400, description = "Unknown topic, or a malformed query", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing the permission of a requested topic, or of every topic", body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "`too-many-streams`: this node, or this caller on this node, holds as many streams as it may", body = Problem, content_type = "application/problem+json",
            headers(("Retry-After" = u64, description = "Seconds to wait before reconnecting"))),
        (status = 503, description = "Local storage unavailable, server overloaded, or the request timed out", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn events(
    auth: Auth,
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiQuery(query): ApiQuery<EventsQuery>,
) -> Result<Response, ApiError> {
    if matches!(auth.principal, Principal::Anonymous) {
        return Err(ApiError::Unauthorized);
    }
    let topics = topics(&auth.principal, query.topics.as_deref())?;
    let slot = state.streams.acquire(auth.principal.actor_id())?;
    // An id that is not text cannot be one of ours: it resyncs like any unknown id.
    let last_event_id = match headers.get(LAST_EVENT_ID) {
        Some(v) => Some(v.to_str().unwrap_or_default().to_string()),
        None => query.last_event_id,
    };
    let subscription = state
        .events
        .subscribe(topics.clone(), last_event_id.as_deref());
    let now = Instant::now();
    let every = |period: Duration| {
        let mut interval = tokio::time::interval_at(now + period, period);
        interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
        interval
    };
    let settings = state.streams.settings();
    let stream = EventStream {
        events: subscription,
        topics,
        caller: auth,
        auth: state.auth.clone(),
        heartbeat: every(settings.keepalive),
        recheck: every(settings.recheck),
        ends: Box::pin(tokio::time::sleep_until(now + settings.lifetime)),
        closing: Box::pin(state.streams.closing().cancelled_owned()),
        _slot: slot,
        over: false,
    };
    let mut response = Response::new(Body::from_stream(stream.frames()));
    let h = response.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream"),
    );
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    h.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    Ok(response)
}

/// `id:`, `event:` and `data:`; the data is compact JSON, which escapes line breaks, so it is
/// one line.
fn event_frame(event: &Event) -> Bytes {
    Bytes::from(format!(
        "id: {}\nevent: {}\ndata: {}\n\n",
        event.id, event.kind, event.data
    ))
}

/// One open stream.
struct EventStream {
    events: Subscription,
    topics: BTreeSet<Topic>,
    /// Who opened it, with the credential they presented (checked again every `recheck`).
    caller: Auth,
    auth: Arc<AuthService>,
    heartbeat: Interval,
    recheck: Interval,
    ends: Pin<Box<Sleep>>,
    /// The node is shutting down.
    closing: Pin<Box<WaitForCancellationFutureOwned>>,
    /// The stream's place in the node's and its caller's limits, given back when it is dropped.
    _slot: Slot,
    /// The last frame was sent.
    over: bool,
}

impl EventStream {
    /// The stream's frames. It owns the stream: when it ends, or the client drops it, the
    /// subscription and the slot go with it.
    fn frames(self) -> impl futures::Stream<Item = Result<Bytes, Infallible>> + Send + 'static {
        futures::stream::unfold(self, |mut stream| async move {
            let frame = stream.next_frame().await?;
            Some((Ok(frame), stream))
        })
    }

    /// The next frame to send, or `None` when the stream is over. Shutdown, the lifetime and
    /// the re-check come first, so a busy hub cannot hold them off; the heartbeat comes last,
    /// as it is only needed when there is nothing else to send.
    async fn next_frame(&mut self) -> Option<Bytes> {
        if self.over {
            return None;
        }
        loop {
            tokio::select! {
                biased;
                () = &mut self.closing => return self.last(END),
                () = &mut self.ends => return self.last(END),
                _ = self.recheck.tick() => match self.check().await {
                    Ok(()) => {}
                    Err(AppError::Unauthenticated | AppError::Forbidden { .. }) => {
                        return self.last(REVOKED);
                    }
                    Err(e) => {
                        // Not known to be revoked, but not known to be valid either: end, and
                        // let the client reconnect (it is refused while storage is down).
                        tracing::warn!(error = ?e, "an event stream could not check its credential; ending it");
                        return self.last(END);
                    }
                },
                item = self.events.next() => return match item {
                    Some(Item::Event(event)) => Some(event_frame(&event)),
                    // After a lag the subscription ends next, and so does the stream.
                    Some(Item::Resync) => Some(Bytes::from_static(RESYNC)),
                    None => None,
                },
                _ = self.heartbeat.tick() => return Some(Bytes::from_static(KEEP_ALIVE)),
            }
        }
    }

    fn last(&mut self, frame: &'static [u8]) -> Option<Bytes> {
        self.over = true;
        Some(Bytes::from_static(frame))
    }

    /// The caller's credential still authenticates, and still covers the stream's topics.
    async fn check(&self) -> Result<(), AppError> {
        let principal = self.caller.reauthenticate(&self.auth).await?;
        covers(&principal, &self.topics)
    }
}
