//! What feeds the hub: the health watcher, the incident projection and this node's mesh view,
//! each turned into events only when something a client shows changed. Each source is a future
//! the caller spawns; it runs until `cancel` fires. Events carry only what the REST reads of
//! their topic already expose: no probe messages, no per-probe detail.

use super::hub::{EventHub, Topic};
use crate::incidents::{IncidentProjection, IncidentTouched};
use crate::ports::MeshViewProvider;
use crate::watcher::HealthSnapshot;
use meshuptime_domain::ids::{IncidentId, MonitorId, NodeId};
use meshuptime_domain::incident::Lifecycle;
use meshuptime_domain::liveness::Liveness;
use meshuptime_domain::mesh::MeshView;
use meshuptime_domain::monitor::{HealthReason, HealthState, MonitorHealth};
use meshuptime_domain::time::TimestampMs;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// How often the mesh source reads the mesh view.
pub const MESH_POLL: Duration = Duration::from_secs(1);

fn publish(hub: &EventHub, topic: Topic, kind: &'static str, data: impl Serialize) {
    match serde_json::to_value(data) {
        Ok(data) => {
            hub.publish(topic, kind, data);
        }
        Err(e) => tracing::warn!(error = %e, kind, "an event did not serialize; dropped"),
    }
}

/// One health snapshot that changes more monitors than this publishes a single
/// `health.reload` instead of an event per monitor. A node that joins or leaves changes
/// `counted` for every monitor it probes, so at thousands of monitors one snapshot would
/// otherwise overflow every client's queue ([`EVENT_CLIENT_QUEUE`](super::EVENT_CLIENT_QUEUE),
/// 256) at once, and push most of the ring (1024) out. Half a client's queue leaves room for
/// the other topics' events of the same moment.
pub const HEALTH_RELOAD_ABOVE: usize = 128;

/// The part of a monitor's health its events report; another event needs one of these to
/// change.
#[derive(PartialEq, Eq)]
struct HealthSummary {
    name: String,
    state: HealthState,
    reason: Option<HealthReason>,
    counted: u16,
    failing: u16,
}

impl HealthSummary {
    fn of(name: &str, h: &MonitorHealth) -> HealthSummary {
        HealthSummary {
            name: name.to_string(),
            state: h.state,
            reason: h.reason,
            counted: h.counted,
            failing: h.failing,
        }
    }
}

/// `at` is when this node computed the health, in RFC 3339 like the REST API's instants.
#[derive(Serialize)]
struct MonitorHealthData<'a> {
    monitor_id: MonitorId,
    name: &'a str,
    state: HealthState,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<HealthReason>,
    counted: u16,
    failing: u16,
    at: &'a str,
}

#[derive(Serialize)]
struct MonitorRemovedData<'a> {
    monitor_id: MonitorId,
    at: &'a str,
}

/// `monitor.health` for every monitor whose name, state, reason, counted or failing differs
/// from what was last reported (or that is new), and `monitor.removed` for one that left the
/// snapshot; or one `health.reload` (`{}`) when that would be more than
/// [`HEALTH_RELOAD_ABOVE`] events.
fn publish_health(
    hub: &EventHub,
    reported: &mut BTreeMap<MonitorId, HealthSummary>,
    snapshot: &HealthSnapshot,
) {
    let changed: Vec<(MonitorId, &MonitorHealth, HealthSummary)> = snapshot
        .monitors
        .iter()
        .map(|(id, w)| (*id, &w.health, HealthSummary::of(&w.name, &w.health)))
        .filter(|(id, _, summary)| reported.get(id) != Some(summary))
        .collect();
    let gone: Vec<MonitorId> = reported
        .keys()
        .filter(|id| !snapshot.monitors.contains_key(id))
        .copied()
        .collect();
    for id in &gone {
        reported.remove(id);
    }
    if changed.len() + gone.len() > HEALTH_RELOAD_ABOVE {
        tracing::debug!(
            changed = changed.len(),
            removed = gone.len(),
            "one health snapshot changed many monitors; asking clients to reload"
        );
        reported.extend(changed.into_iter().map(|(id, _, summary)| (id, summary)));
        publish(hub, Topic::Health, "health.reload", serde_json::Map::new());
        return;
    }
    let at = TimestampMs(snapshot.at_ms).to_rfc3339();
    for (id, h, summary) in changed {
        publish(
            hub,
            Topic::Health,
            "monitor.health",
            MonitorHealthData {
                monitor_id: id,
                name: &summary.name,
                state: h.state,
                reason: h.reason,
                counted: h.counted,
                failing: h.failing,
                at: &at,
            },
        );
        reported.insert(id, summary);
    }
    for id in gone {
        publish(
            hub,
            Topic::Health,
            "monitor.removed",
            MonitorRemovedData {
                monitor_id: id,
                at: &at,
            },
        );
    }
}

/// Publishes the health changes of every snapshot `health` receives, starting with the one it
/// holds (compared with nothing: the watcher's empty start reports nothing).
pub async fn health_source(
    mut health: watch::Receiver<Arc<HealthSnapshot>>,
    hub: Arc<EventHub>,
    cancel: CancellationToken,
) {
    let mut reported: BTreeMap<MonitorId, HealthSummary> = BTreeMap::new();
    loop {
        let snapshot = health.borrow_and_update().clone();
        publish_health(&hub, &mut reported, &snapshot);
        tokio::select! {
            () = cancel.cancelled() => break,
            changed = health.changed() => if changed.is_err() { break },
        }
    }
}

#[derive(Serialize)]
struct IncidentChangedData {
    incident_id: IncidentId,
    /// `auto`, `manual` or `maintenance`.
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    monitor_id: Option<MonitorId>,
    lifecycle: &'static str,
    new_event_kinds: Vec<&'static str>,
}

fn lifecycle_str(l: &Lifecycle) -> &'static str {
    match l {
        Lifecycle::Provisional => "provisional",
        Lifecycle::Open => "open",
        Lifecycle::Resolved => "resolved",
        Lifecycle::Merged { .. } => "merged",
    }
}

impl From<IncidentTouched> for IncidentChangedData {
    fn from(t: IncidentTouched) -> Self {
        IncidentChangedData {
            incident_id: t.incident_id,
            kind: t.kind.as_str(),
            monitor_id: t.monitor_id,
            lifecycle: lifecycle_str(&t.lifecycle),
            new_event_kinds: t.new_event_kinds,
        }
    }
}

/// `incident.changed` for every incident the projection announces (new events, including a
/// note that leaves the fold as it was). When announcements were lost to lag, `incidents.reload`
/// (`{}`) tells clients to refetch the list. It starts once the projection has completed its
/// first full load, and announces nothing that load read: a node that starts would otherwise
/// announce every incident it holds.
pub async fn incident_source(
    projection: Arc<IncidentProjection>,
    hub: Arc<EventHub>,
    cancel: CancellationToken,
) {
    let changes = tokio::select! {
        () = cancel.cancelled() => return,
        changes = projection.changes_after_load() => changes,
    };
    // The feed is all the source needs from now on.
    drop(projection);
    let Some(mut changes) = changes else {
        return;
    };
    loop {
        let next = tokio::select! {
            () = cancel.cancelled() => break,
            next = changes.recv() => next,
        };
        match next {
            Ok(touched) => publish(
                &hub,
                Topic::Incidents,
                "incident.changed",
                IncidentChangedData::from(touched),
            ),
            Err(RecvError::Lagged(missed)) => {
                tracing::debug!(
                    missed,
                    "the incident change feed lagged; asking clients to reload"
                );
                publish(
                    &hub,
                    Topic::Incidents,
                    "incidents.reload",
                    serde_json::Map::new(),
                );
            }
            Err(RecvError::Closed) => break,
        }
    }
}

struct Member {
    name: String,
    region: String,
    liveness: Liveness,
}

/// `id` is the peer's node id, named as in `GET /api/v1/mesh`. `liveness` is `None` for a peer
/// that left the view, `previous` for one that just appeared.
#[derive(Serialize)]
struct MemberData<'a> {
    id: NodeId,
    name: &'a str,
    region: &'a str,
    liveness: Option<Liveness>,
    previous: Option<Liveness>,
}

#[derive(Serialize)]
struct LocalData {
    isolated: bool,
}

/// `mesh.local` when this node's isolation flips, and `mesh.member` for every peer whose
/// liveness changed, that appeared, or that left the view.
fn publish_mesh(
    hub: &EventHub,
    members: &mut BTreeMap<NodeId, Member>,
    isolated: &mut bool,
    view: &MeshView,
) {
    if view.local_isolated != *isolated {
        *isolated = view.local_isolated;
        publish(
            hub,
            Topic::Mesh,
            "mesh.local",
            LocalData {
                isolated: *isolated,
            },
        );
    }
    for p in &view.peers {
        let member = Member {
            name: p.name.clone(),
            region: p.region.clone(),
            liveness: p.liveness,
        };
        let previous = members.insert(p.node_id, member).map(|m| m.liveness);
        if previous != Some(p.liveness) {
            publish(
                hub,
                Topic::Mesh,
                "mesh.member",
                MemberData {
                    id: p.node_id,
                    name: &p.name,
                    region: &p.region,
                    liveness: Some(p.liveness),
                    previous,
                },
            );
        }
    }
    let present: BTreeSet<NodeId> = view.peers.iter().map(|p| p.node_id).collect();
    let gone: Vec<NodeId> = members
        .keys()
        .filter(|id| !present.contains(id))
        .copied()
        .collect();
    for id in gone {
        if let Some(m) = members.remove(&id) {
            publish(
                hub,
                Topic::Mesh,
                "mesh.member",
                MemberData {
                    id,
                    name: &m.name,
                    region: &m.region,
                    liveness: None,
                    previous: Some(m.liveness),
                },
            );
        }
    }
}

/// Reads the mesh view every `every` ([`MESH_POLL`]) and publishes what changed since the last
/// read; the first read reports every peer, and isolation if this node is isolated.
pub async fn mesh_source(
    mesh: Arc<dyn MeshViewProvider>,
    every: Duration,
    hub: Arc<EventHub>,
    cancel: CancellationToken,
) {
    let mut tick = tokio::time::interval(every);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut members: BTreeMap<NodeId, Member> = BTreeMap::new();
    let mut isolated = false;
    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            _ = tick.tick() => {}
        }
        publish_mesh(&hub, &mut members, &mut isolated, &mesh.mesh_view());
    }
}
