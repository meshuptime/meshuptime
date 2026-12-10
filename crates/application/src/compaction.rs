use crate::MonitorService;
use meshuptime_domain::monitor::CompactionPolicy;
use rand::RngExt;
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Revisions deleted per run at most.
pub const COMPACTION_BUDGET: usize = 1000;

/// Run `compact_once` every `every` (±10% jitter, so nodes do not compact in lockstep) until
/// `cancel` fires. Any node may compact: deletes are idempotent and ancestor-closed.
pub fn spawn_compaction(
    svc: Arc<MonitorService>,
    policy: CompactionPolicy,
    every: Duration,
    cancel: CancellationToken,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let wait = every.mul_f64(rand::rng().random_range(0.9..=1.1));
            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(wait) => {}
            }
            tokio::select! {
                () = cancel.cancelled() => break,
                result = svc.compact_once(&policy, COMPACTION_BUDGET) => match result {
                    Ok(0) => tracing::debug!("revision compaction: nothing to delete"),
                    Ok(n) => tracing::info!(deleted = n, "compacted monitor revisions"),
                    Err(e) => tracing::warn!(error = %e, "revision compaction failed; retrying next run"),
                },
            }
        }
    })
}
