//! The health watcher: every tick it computes every monitor's health once (the same
//! assessment the API serves) and publishes it, with since when each monitor has been
//! operational or down. Incident logic and live streams read the published snapshot.

use crate::errors::AppError;
use crate::monitoring::MonitoringService;
use meshuptime_domain::ids::{MonitorId, RevisionId};
use meshuptime_domain::monitor::{HealthState, MonitorHealth, MonitorType};
use meshuptime_observability::names::ALERTING_ERRORS_TOTAL;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchedHealth {
    pub name: String,
    pub monitor_type: MonitorType,
    pub revision_id: RevisionId,
    pub health: MonitorHealth,
    /// When this watcher first saw the monitor operational in its current run of
    /// `operational` ticks; `None` in any other state.
    pub operational_since_ms: Option<i64>,
    /// When this watcher first saw the monitor down in its current run of `down` ticks; `None`
    /// in any other state (a tick of missing data ends the run).
    pub down_since_ms: Option<i64>,
}

/// Every live monitor's health at one tick. `at_ms` is 0 before the first tick.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HealthSnapshot {
    pub at_ms: i64,
    pub monitors: BTreeMap<MonitorId, WatchedHealth>,
}

/// Since when each monitor has been in its state, as of the last good tick.
#[derive(Default)]
struct Runs {
    operational: BTreeMap<MonitorId, i64>,
    down: BTreeMap<MonitorId, i64>,
}

/// When `id` is in the state now (`in_state`), its run continues from `kept`, or starts at
/// `at_ms`; the start is recorded in `next` and returned.
fn continue_run(
    kept: &BTreeMap<MonitorId, i64>,
    next: &mut BTreeMap<MonitorId, i64>,
    id: MonitorId,
    in_state: bool,
    at_ms: i64,
) -> Option<i64> {
    if !in_state {
        return None;
    }
    let since = kept.get(&id).copied().unwrap_or(at_ms);
    next.insert(id, since);
    Some(since)
}

pub struct HealthWatcher {
    monitoring: Arc<MonitoringService>,
    every: Duration,
    snapshot: watch::Sender<Arc<HealthSnapshot>>,
    runs: Mutex<Runs>,
}

impl HealthWatcher {
    pub fn new(monitoring: Arc<MonitoringService>, every: Duration) -> HealthWatcher {
        HealthWatcher {
            monitoring,
            every,
            snapshot: watch::channel(Arc::new(HealthSnapshot::default())).0,
            runs: Mutex::new(Runs::default()),
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<Arc<HealthSnapshot>> {
        self.snapshot.subscribe()
    }

    /// One evaluation. When it fails nothing is published and nothing is forgotten: the
    /// previous snapshot stays and the operational and down runs carry on from it.
    pub async fn tick(&self) -> Result<(), AppError> {
        let views = self.monitoring.all_health().await?;
        let at_ms = self.monitoring.now_ms();
        let mut runs = self
            .runs
            .lock()
            .map_err(|_| AppError::Internal("watcher lock poisoned".into()))?;
        let mut next = Runs::default();
        let mut monitors = BTreeMap::new();
        for view in views {
            let (id, state) = (view.monitor_id, view.health.state);
            let operational_since_ms = continue_run(
                &runs.operational,
                &mut next.operational,
                id,
                state == HealthState::Operational,
                at_ms,
            );
            let down_since_ms = continue_run(
                &runs.down,
                &mut next.down,
                id,
                state == HealthState::Down,
                at_ms,
            );
            monitors.insert(
                id,
                WatchedHealth {
                    name: view.name,
                    monitor_type: view.monitor_type,
                    revision_id: view.revision_id,
                    health: view.health,
                    operational_since_ms,
                    down_since_ms,
                },
            );
        }
        *runs = next;
        self.snapshot
            .send_replace(Arc::new(HealthSnapshot { at_ms, monitors }));
        Ok(())
    }

    /// Ticks every `every` until `cancel` fires; a failed tick is logged and the next one tried.
    pub async fn run(self: Arc<Self>, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(self.every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = tick.tick() => {}
            }
            if let Err(e) = self.tick().await {
                metrics::counter!(ALERTING_ERRORS_TOTAL, "task" => "watcher").increment(1);
                tracing::warn!(error = %e, "health watcher tick failed; keeping the last snapshot");
            }
        }
    }
}
