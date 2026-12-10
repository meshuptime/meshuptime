//! Writing incidents: manual incidents, maintenance windows and the users' actions on any
//! incident (design Part A §A1, §A6).
//!
//! Every write is rows in the replicated incident tables: an identity row for a create plus
//! append-only events. State is read back through the projection, which a write updates at
//! once (read your own writes). A keyed create derives its incident id and its first event's
//! id from the key, and a keyed action its event id, so a replay finds what it wrote. A retry
//! that lands on another node before the first rows replicate writes the same ids (with
//! different clocks); the rows merge column by column into valid values and the fold settles
//! the rest, as for monitors.

use super::projection::{
    IncidentDetail, IncidentFilter, IncidentListItem, IncidentPosition, IncidentProjection,
    IncidentSummary,
};
use crate::errors::{read_error, write_error};
use crate::locks::KeyedLocks;
use crate::monitors::MonitorService;
use crate::ports::{Clock, IdGenerator};
use crate::{AppError, RequestContext, keyed_incident_event_id, keyed_incident_id, op_id};
use meshuptime_domain::ids::{IncidentEventId, IncidentId, MonitorId};
use meshuptime_domain::incident::{
    Impact, IncidentChange, IncidentEvent, IncidentIdentity, IncidentKind, IncidentState,
    Lifecycle, MaintenancePhase, Opened, Progress, Resolution, ResolvedBy, Scheduled, Update, fold,
    maintenance_phase, next_incident_clock,
};
use meshuptime_domain::monitor::Author;
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::{AlertingState, AlertingWrite, StorageError, pack_alerting};
use std::sync::Arc;

/// Maintenance may start at most this far ahead.
const MAX_LEAD_MS: i64 = 365 * 24 * 60 * 60 * 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewIncident {
    pub title: String,
    pub impact: Impact,
    pub monitors: Vec<MonitorId>,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewUpdate {
    pub status: Progress,
    pub message: String,
    pub impact: Option<Impact>,
    pub monitors: Option<Vec<MonitorId>>,
}

/// A maintenance window; also the replacement of one (`reschedule` replaces every field).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewMaintenance {
    pub title: String,
    pub monitors: Vec<MonitorId>,
    pub starts_at_ms: i64,
    pub ends_at_ms: i64,
    pub message: Option<String>,
}

#[derive(Clone, Debug)]
pub struct IncidentCreated {
    pub detail: IncidentDetail,
    /// False for a keyed replay.
    pub created: bool,
}

pub struct IncidentService {
    store: Arc<dyn AlertingState>,
    projection: Arc<IncidentProjection>,
    monitors: Arc<MonitorService>,
    clock: Arc<dyn Clock>,
    ids: Arc<dyn IdGenerator>,
    locks: KeyedLocks,
}

fn invalid(message: String) -> AppError {
    let field = ["title", "message", "monitors", "window"]
        .into_iter()
        .find(|f| message.contains(f))
        .unwrap_or("incident");
    AppError::InvalidInput { field, message }
}

fn clock_error(e: impl std::fmt::Display) -> AppError {
    AppError::Internal(format!("incident clock: {e}"))
}

/// The change as storage will read it back: anything `parse` rejects (an oversized value
/// included) is the caller's mistake, never a storage failure.
fn check(change: &IncidentChange) -> Result<(), AppError> {
    IncidentChange::parse(change.kind(), &change.value())
        .map(|_| ())
        .map_err(|e| invalid(e.to_string()))
}

fn valid<T>(rows: Vec<Result<T, meshuptime_storage::InvalidRow>>) -> Vec<T> {
    rows.into_iter().filter_map(Result::ok).collect()
}

impl IncidentService {
    pub fn new(
        store: Arc<dyn AlertingState>,
        projection: Arc<IncidentProjection>,
        monitors: Arc<MonitorService>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> IncidentService {
        IncidentService {
            store,
            projection,
            monitors,
            clock,
            ids,
            locks: KeyedLocks::new(),
        }
    }

    pub fn get(&self, id: IncidentId) -> Result<IncidentDetail, AppError> {
        self.projection.get(id).ok_or(AppError::NotFound)
    }

    pub fn list(
        &self,
        filter: IncidentFilter,
        after: Option<IncidentPosition>,
        limit: usize,
    ) -> Option<(Vec<IncidentListItem>, Option<IncidentPosition>)> {
        self.projection.list(filter, after, limit)
    }

    pub fn summary(&self, monitor: Option<MonitorId>) -> IncidentSummary {
        self.projection.summary(monitor)
    }

    /// Opens a manual incident (`Idempotency-Key` makes the id deterministic).
    pub async fn open_manual(
        &self,
        ctx: &RequestContext,
        req: NewIncident,
    ) -> Result<IncidentCreated, AppError> {
        let change = IncidentChange::Opened(Opened {
            title: req.title,
            impact: req.impact,
            monitors: req.monitors,
            message: req.message,
        });
        check(&change)?;
        let IncidentChange::Opened(opened) = &change else {
            return Err(AppError::Internal("unreachable".into()));
        };
        self.require_live(&opened.monitors).await?;
        self.create(ctx, IncidentKind::Manual, change).await
    }

    /// Schedules a maintenance window.
    pub async fn schedule_maintenance(
        &self,
        ctx: &RequestContext,
        req: NewMaintenance,
    ) -> Result<IncidentCreated, AppError> {
        let change = self.window_change(req).await?;
        self.create(ctx, IncidentKind::Maintenance, change).await
    }

    pub async fn post_update(
        &self,
        ctx: &RequestContext,
        id: IncidentId,
        req: NewUpdate,
    ) -> Result<IncidentDetail, AppError> {
        if let Some(monitors) = &req.monitors {
            self.require_live(monitors).await?;
        }
        let change = IncidentChange::Update(Update {
            status: req.status,
            message: req.message,
            impact: req.impact,
            monitors: req.monitors,
        });
        check(&change)?;
        self.act(ctx, id, change, |_, state| merged(state)).await
    }

    pub async fn acknowledge(
        &self,
        ctx: &RequestContext,
        id: IncidentId,
    ) -> Result<IncidentDetail, AppError> {
        self.act(ctx, id, IncidentChange::Acknowledged, |identity, state| {
            live_only(identity, state)
        })
        .await
    }

    pub async fn resolve(
        &self,
        ctx: &RequestContext,
        id: IncidentId,
        message: Option<String>,
    ) -> Result<IncidentDetail, AppError> {
        let change = IncidentChange::Resolved(Resolution {
            by: ResolvedBy::User,
            message,
        });
        check(&change)?;
        self.act(ctx, id, change, |identity, state| {
            live_only(identity, state)
        })
        .await
    }

    pub async fn reopen(
        &self,
        ctx: &RequestContext,
        id: IncidentId,
        message: Option<String>,
    ) -> Result<IncidentDetail, AppError> {
        let change = IncidentChange::Reopened(Resolution {
            by: ResolvedBy::User,
            message,
        });
        check(&change)?;
        self.act(ctx, id, change, |identity, state| {
            merged(state)?;
            if identity.kind == IncidentKind::Maintenance {
                return Err(AppError::Conflict {
                    code: "not-applicable-to-maintenance",
                });
            }
            if state.lifecycle != Lifecycle::Resolved {
                return Err(AppError::Conflict {
                    code: "incident-not-resolved",
                });
            }
            Ok(())
        })
        .await
    }

    /// Replaces a maintenance window's title, monitors, times and message.
    pub async fn reschedule(
        &self,
        ctx: &RequestContext,
        id: IncidentId,
        req: NewMaintenance,
    ) -> Result<IncidentDetail, AppError> {
        let change = self.window_change(req).await?;
        let now = self.clock.now();
        self.act(ctx, id, change, move |identity, state| {
            open_maintenance(identity, state, now)
        })
        .await
    }

    pub async fn cancel(
        &self,
        ctx: &RequestContext,
        id: IncidentId,
    ) -> Result<IncidentDetail, AppError> {
        let now = self.clock.now();
        self.act(
            ctx,
            id,
            IncidentChange::Cancelled,
            move |identity, state| open_maintenance(identity, state, now),
        )
        .await
    }

    async fn window_change(&self, req: NewMaintenance) -> Result<IncidentChange, AppError> {
        let now = self.clock.now().0;
        if req.ends_at_ms <= now {
            return Err(AppError::InvalidInput {
                field: "window",
                message: "the window must end in the future".into(),
            });
        }
        if req.starts_at_ms > now.saturating_add(MAX_LEAD_MS) {
            return Err(AppError::InvalidInput {
                field: "window",
                message: "the window must start within a year".into(),
            });
        }
        let change = IncidentChange::Scheduled(Scheduled {
            title: req.title,
            monitors: req.monitors.clone(),
            starts_at_ms: req.starts_at_ms,
            ends_at_ms: req.ends_at_ms,
            message: req.message,
        });
        check(&change)?;
        self.require_live(&req.monitors).await?;
        Ok(change)
    }

    /// Every named monitor must exist and not be deleted.
    async fn require_live(&self, monitors: &[MonitorId]) -> Result<(), AppError> {
        for id in monitors {
            match self.monitors.get(*id).await {
                Ok(_) => {}
                Err(AppError::NotFound | AppError::Deleted { .. }) => {
                    return Err(AppError::InvalidInput {
                        field: "monitors",
                        message: format!("monitor {id} does not exist"),
                    });
                }
                Err(other) => return Err(other),
            }
        }
        Ok(())
    }

    fn author(&self, ctx: &RequestContext) -> Author {
        Author {
            node_id: ctx.node_id,
            principal: ctx.principal.clone(),
        }
    }

    /// The identity and events as stored (not the projection, which may lag a replica).
    async fn load(
        &self,
        id: IncidentId,
    ) -> Result<Option<(IncidentIdentity, Vec<IncidentEvent>)>, AppError> {
        let Some(Ok(identity)) = self.store.incident(id).await.map_err(read_error)? else {
            return Ok(None);
        };
        let events = valid(
            self.store
                .incident_events(&[id])
                .await
                .map_err(read_error)?,
        );
        Ok(Some((identity, events)))
    }

    async fn apply(
        &self,
        id: IncidentId,
        identity: IncidentIdentity,
        known: Vec<IncidentEvent>,
        new: IncidentEvent,
        write_identity: bool,
    ) -> Result<(), AppError> {
        let mut writes: Vec<AlertingWrite> = Vec::new();
        if write_identity {
            writes.push(AlertingWrite::InsertIncident(identity.clone()));
        }
        writes.push(AlertingWrite::InsertIncidentEvent(new.clone()));
        // Packing's rejections are storage-crate validation messages and safe to show; the
        // store's own errors may carry SQL and go through `write_error`.
        let batches = pack_alerting(writes).map_err(|e| match e {
            StorageError::Rejected(m) => invalid(m),
            other => write_error(other, id),
        })?;
        for batch in batches {
            self.store
                .apply_alerting(&batch)
                .await
                .map_err(|e| write_error(e, id))?;
        }
        // What the rule was checked against, plus the new event: the projection may not have
        // seen the incident at all.
        let mut events = known;
        events.push(new);
        self.projection.observe(Some(identity), events);
        Ok(())
    }

    async fn create(
        &self,
        ctx: &RequestContext,
        kind: IncidentKind,
        change: IncidentChange,
    ) -> Result<IncidentCreated, AppError> {
        let id = keyed_incident_id(ctx).unwrap_or_else(|| self.ids.incident_id());
        // A keyed create's first event has a keyed id too: a retry on another node before the
        // first write replicated writes the same row, never a second opening.
        let event_id = keyed_incident_event_id(ctx, id);
        let _guard = match keyed_incident_id(ctx) {
            Some(keyed) => Some(self.locks.lock(&format!("incident-key:{keyed}")).await),
            None => None,
        };
        let existing = self.load(id).await?;
        if let Some((identity, events)) = &existing {
            // The same key, a different request.
            if identity.kind != kind || identity.created_op != op_id(ctx) {
                return Err(AppError::IdempotencyKeyReused);
            }
            let first = event_id.and_then(|k| events.iter().find(|e| e.event_id == k));
            if let Some(first) = first {
                if first.change != change {
                    return Err(AppError::IdempotencyKeyReused);
                }
                self.projection
                    .observe(Some(identity.clone()), events.clone());
                return Ok(IncidentCreated {
                    detail: self.get(id)?,
                    created: false,
                });
            }
        }
        // New, or an identity whose first event has not arrived: write what is missing.
        let now = self.clock.now();
        let write_identity = existing.is_none();
        let (existing, existing_events) = match existing {
            Some((i, e)) => (Some(i), e),
            None => (None, Vec::new()),
        };
        let identity = existing.unwrap_or_else(|| IncidentIdentity {
            incident_id: id,
            kind,
            monitor_id: None,
            opened_at: now,
            created_by_node: ctx.node_id,
            created_by: ctx.principal.clone(),
            created_op: op_id(ctx),
        });
        // After every event already stored, like any other writer's.
        let clock = next_incident_clock(&identity, &existing_events, now).map_err(clock_error)?;
        let event = IncidentEvent {
            event_id: event_id.unwrap_or_else(|| self.ids.incident_event_id()),
            incident_id: id,
            clock,
            change,
            author: self.author(ctx),
            created_at: now,
        };
        self.apply(id, identity, existing_events, event, write_identity)
            .await?;
        Ok(IncidentCreated {
            detail: self.get(id)?,
            created: true,
        })
    }

    /// Appends one event to an existing incident when `allowed` accepts its current state.
    async fn act(
        &self,
        ctx: &RequestContext,
        id: IncidentId,
        change: IncidentChange,
        allowed: impl FnOnce(&IncidentIdentity, &IncidentState) -> Result<(), AppError>,
    ) -> Result<IncidentDetail, AppError> {
        let _guard = self.locks.lock(&format!("incident:{id}")).await;
        let (identity, events) = self.load(id).await?.ok_or(AppError::NotFound)?;
        let keyed: Option<IncidentEventId> = keyed_incident_event_id(ctx, id);
        if let Some(replayed) = keyed.and_then(|k| events.iter().find(|e| e.event_id == k)) {
            if replayed.change != change {
                return Err(AppError::IdempotencyKeyReused);
            }
            self.projection.observe(Some(identity), events);
            return self.get(id);
        }
        let state = fold(&identity, &events);
        allowed(&identity, &state)?;
        let now = self.clock.now();
        let event = IncidentEvent {
            event_id: keyed.unwrap_or_else(|| self.ids.incident_event_id()),
            incident_id: id,
            clock: next_incident_clock(&identity, &events, now).map_err(clock_error)?,
            change,
            author: self.author(ctx),
            created_at: now,
        };
        self.apply(id, identity, events, event, false).await?;
        self.get(id)
    }
}

fn merged(state: &IncidentState) -> Result<(), AppError> {
    if matches!(state.lifecycle, Lifecycle::Merged { .. }) {
        return Err(AppError::Conflict {
            code: "incident-merged",
        });
    }
    Ok(())
}

/// Acknowledge and resolve: an automatic or manual incident that is provisional or open.
fn live_only(identity: &IncidentIdentity, state: &IncidentState) -> Result<(), AppError> {
    merged(state)?;
    if identity.kind == IncidentKind::Maintenance {
        return Err(AppError::Conflict {
            code: "not-applicable-to-maintenance",
        });
    }
    if !matches!(state.lifecycle, Lifecycle::Provisional | Lifecycle::Open) {
        return Err(AppError::Conflict {
            code: "incident-not-open",
        });
    }
    Ok(())
}

/// Reschedule and cancel: a maintenance window that is neither cancelled nor over.
fn open_maintenance(
    identity: &IncidentIdentity,
    state: &IncidentState,
    now: TimestampMs,
) -> Result<(), AppError> {
    if identity.kind != IncidentKind::Maintenance {
        return Err(AppError::Conflict {
            code: "not-maintenance",
        });
    }
    if matches!(
        maintenance_phase(state, now),
        Some(MaintenancePhase::Completed | MaintenancePhase::Cancelled)
    ) {
        return Err(AppError::Conflict {
            code: "maintenance-ended",
        });
    }
    Ok(())
}
