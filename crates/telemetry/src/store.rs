//! The SQLite store: `data_dir/telemetry/observations.db`, WAL, used from blocking tasks.

use meshuptime_domain::ids::{MonitorId, RevisionId};
use meshuptime_domain::monitor::{Observation, ObservationId, ProbeOutcome};
use rusqlite::{Connection, params};
use std::path::Path;
use std::sync::{Arc, Mutex};

const HOUR_MS: i64 = 3_600_000;
const DAY_MS: i64 = 24 * HOUR_MS;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS observations (
    id TEXT PRIMARY KEY,
    monitor_id TEXT NOT NULL,
    revision_id TEXT NOT NULL,
    window_start_ms INTEGER NOT NULL,
    started_at_ms INTEGER NOT NULL,
    outcome TEXT NOT NULL,
    failure TEXT,
    latency_ms INTEGER,
    status INTEGER,
    message TEXT NOT NULL DEFAULT ''
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS observations_by_monitor
    ON observations (monitor_id, window_start_ms DESC);
CREATE INDEX IF NOT EXISTS observations_by_window ON observations (window_start_ms);
CREATE TABLE IF NOT EXISTS hourly (
    monitor_id TEXT NOT NULL,
    hour_ms INTEGER NOT NULL,
    up INTEGER NOT NULL DEFAULT 0,
    down INTEGER NOT NULL DEFAULT 0,
    probe_errors INTEGER NOT NULL DEFAULT 0,
    latency_sum_ms INTEGER NOT NULL DEFAULT 0,
    latency_count INTEGER NOT NULL DEFAULT 0,
    latency_max_ms INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (monitor_id, hour_ms)
) WITHOUT ROWID;
";

#[derive(Debug, thiserror::Error)]
pub enum TelemetryError {
    #[error("telemetry database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("telemetry database: {0}")]
    Io(String),
    #[error("telemetry task: {0}")]
    Task(String),
    #[error("unreadable telemetry row: {0}")]
    Corrupt(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inserted {
    New,
    /// The logical observation was already recorded; the new one was ignored.
    Duplicate,
}

/// How long history is kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Retention {
    pub raw_ms: i64,
    pub rollups_ms: i64,
}

impl Default for Retention {
    fn default() -> Self {
        Retention {
            raw_ms: 7 * DAY_MS,
            rollups_ms: 400 * DAY_MS,
        }
    }
}

/// Counts over logical observations; probe errors are kept apart and never count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Uptime {
    pub up: u64,
    pub down: u64,
    pub probe_errors: u64,
    pub latency_sum_ms: u64,
    pub latency_count: u64,
    pub latency_max_ms: Option<u32>,
}

impl Uptime {
    /// up / (up + down); `None` when nothing was observed.
    pub fn ratio(&self) -> Option<f64> {
        let total = self.up + self.down;
        (total > 0).then(|| self.up as f64 / total as f64)
    }

    pub fn latency_avg_ms(&self) -> Option<u32> {
        (self.latency_count > 0)
            .then(|| u32::try_from(self.latency_sum_ms / self.latency_count).unwrap_or(u32::MAX))
    }
}

#[derive(Clone)]
pub struct TelemetryStore {
    conn: Arc<Mutex<Connection>>,
}

impl TelemetryStore {
    pub async fn open(path: &Path) -> Result<TelemetryStore, TelemetryError> {
        let path = path.to_path_buf();
        let conn = tokio::task::spawn_blocking(move || -> Result<Connection, TelemetryError> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)
                    .map_err(|e| TelemetryError::Io(format!("{}: {e}", dir.display())))?;
            }
            let conn = Connection::open(&path)?;
            let _mode: String = conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
            conn.execute_batch("PRAGMA synchronous=NORMAL; PRAGMA busy_timeout=5000;")?;
            conn.execute_batch(SCHEMA)?;
            Ok(conn)
        })
        .await
        .map_err(|e| TelemetryError::Task(e.to_string()))??;
        Ok(TelemetryStore {
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    async fn with<T, F>(&self, f: F) -> Result<T, TelemetryError>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T, TelemetryError> + Send + 'static,
    {
        let conn = self.conn.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = conn
                .lock()
                .map_err(|_| TelemetryError::Task("the connection lock is poisoned".into()))?;
            f(&mut conn)
        })
        .await
        .map_err(|e| TelemetryError::Task(e.to_string()))?
    }

    /// Records an observation; a second one with the same logical id is ignored (first write
    /// wins), so retries and restarts never count twice.
    pub async fn record(&self, obs: Observation) -> Result<Inserted, TelemetryError> {
        self.with(move |conn| {
            let tx = conn.transaction()?;
            let inserted = tx.execute(
                "INSERT INTO observations (id, monitor_id, revision_id, window_start_ms, \
                 started_at_ms, outcome, failure, latency_ms, status, message) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10) ON CONFLICT(id) DO NOTHING",
                params![
                    obs.id.to_string(),
                    obs.monitor_id.to_string(),
                    obs.revision_id.to_string(),
                    obs.window_start_ms,
                    obs.started_at_ms,
                    obs.outcome.kind(),
                    obs.outcome.failure(),
                    obs.latency_ms,
                    obs.status,
                    obs.message,
                ],
            )?;
            if inserted == 1 {
                let (up, down, errors) = match obs.outcome {
                    ProbeOutcome::Up => (1, 0, 0),
                    ProbeOutcome::Down(_) => (0, 1, 0),
                    ProbeOutcome::ProbeError(_) => (0, 0, 1),
                };
                let latency = obs.latency_ms.filter(|_| obs.outcome.counts_for_uptime());
                tx.execute(
                    "INSERT INTO hourly (monitor_id, hour_ms, up, down, probe_errors, \
                     latency_sum_ms, latency_count, latency_max_ms) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8) \
                     ON CONFLICT(monitor_id, hour_ms) DO UPDATE SET \
                     up = up + excluded.up, down = down + excluded.down, \
                     probe_errors = probe_errors + excluded.probe_errors, \
                     latency_sum_ms = latency_sum_ms + excluded.latency_sum_ms, \
                     latency_count = latency_count + excluded.latency_count, \
                     latency_max_ms = max(latency_max_ms, excluded.latency_max_ms)",
                    params![
                        obs.monitor_id.to_string(),
                        obs.window_start_ms.div_euclid(HOUR_MS) * HOUR_MS,
                        up,
                        down,
                        errors,
                        latency.unwrap_or(0),
                        u32::from(latency.is_some()),
                        latency.unwrap_or(0),
                    ],
                )?;
            }
            tx.commit()?;
            Ok(if inserted == 1 {
                Inserted::New
            } else {
                Inserted::Duplicate
            })
        })
        .await
    }

    pub async fn contains(&self, id: ObservationId) -> Result<bool, TelemetryError> {
        self.with(move |conn| {
            Ok(conn
                .prepare_cached("SELECT 1 FROM observations WHERE id = ?1")?
                .exists(params![id.to_string()])?)
        })
        .await
    }

    /// This node's observations of `monitor`, newest first, strictly before `before` (a window
    /// start) when given.
    pub async fn observations(
        &self,
        monitor: MonitorId,
        before: Option<i64>,
        limit: usize,
    ) -> Result<Vec<Observation>, TelemetryError> {
        self.with(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, monitor_id, revision_id, window_start_ms, started_at_ms, outcome, \
                 failure, latency_ms, status, message FROM observations \
                 WHERE monitor_id = ?1 AND window_start_ms < ?2 \
                 ORDER BY window_start_ms DESC LIMIT ?3",
            )?;
            let rows = stmt.query_map(
                params![
                    monitor.to_string(),
                    before.unwrap_or(i64::MAX),
                    i64::try_from(limit).unwrap_or(i64::MAX)
                ],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, Option<String>>(6)?,
                        r.get::<_, Option<u32>>(7)?,
                        r.get::<_, Option<u16>>(8)?,
                        r.get::<_, String>(9)?,
                    ))
                },
            )?;
            let mut out = Vec::new();
            for row in rows {
                let (
                    id,
                    monitor_id,
                    revision_id,
                    window,
                    started,
                    kind,
                    failure,
                    latency,
                    status,
                    message,
                ) = row?;
                let corrupt = |what: &str| TelemetryError::Corrupt(format!("{what} in {id}"));
                out.push(Observation {
                    id: id.parse().map_err(|_| corrupt("id"))?,
                    monitor_id: monitor_id
                        .parse::<MonitorId>()
                        .map_err(|_| corrupt("monitor id"))?,
                    revision_id: revision_id
                        .parse::<RevisionId>()
                        .map_err(|_| corrupt("revision id"))?,
                    window_start_ms: window,
                    started_at_ms: started,
                    outcome: decode_outcome(&kind, failure.as_deref())
                        .ok_or_else(|| corrupt("outcome"))?,
                    latency_ms: latency,
                    status,
                    message,
                });
            }
            Ok(out)
        })
        .await
    }

    /// Uptime of `monitor` over hours starting at or after `since_ms` (rounded down to the hour).
    pub async fn uptime(
        &self,
        monitor: MonitorId,
        since_ms: i64,
    ) -> Result<Uptime, TelemetryError> {
        self.with(move |conn| {
            let (up, down, errors, sum, count, max): (i64, i64, i64, i64, i64, i64) = conn
                .prepare_cached(
                    "SELECT coalesce(sum(up), 0), coalesce(sum(down), 0), \
                     coalesce(sum(probe_errors), 0), coalesce(sum(latency_sum_ms), 0), \
                     coalesce(sum(latency_count), 0), coalesce(max(latency_max_ms), 0) \
                     FROM hourly WHERE monitor_id = ?1 AND hour_ms >= ?2",
                )?
                .query_row(
                    params![monitor.to_string(), since_ms.div_euclid(HOUR_MS) * HOUR_MS],
                    |r| {
                        Ok((
                            r.get(0)?,
                            r.get(1)?,
                            r.get(2)?,
                            r.get(3)?,
                            r.get(4)?,
                            r.get(5)?,
                        ))
                    },
                )?;
            let n = |v: i64| u64::try_from(v).unwrap_or(0);
            Ok(Uptime {
                up: n(up),
                down: n(down),
                probe_errors: n(errors),
                latency_sum_ms: n(sum),
                latency_count: n(count),
                latency_max_ms: (count > 0).then(|| u32::try_from(max).unwrap_or(u32::MAX)),
            })
        })
        .await
    }

    /// Removes raw observations older than `raw_ms` and rollups older than `rollups_ms`.
    /// Returns (observations removed, rollup hours removed).
    pub async fn prune(
        &self,
        now_ms: i64,
        retention: Retention,
    ) -> Result<(usize, usize), TelemetryError> {
        self.with(move |conn| {
            let raw = conn.execute(
                "DELETE FROM observations WHERE window_start_ms < ?1",
                params![now_ms - retention.raw_ms],
            )?;
            let rollups = conn.execute(
                "DELETE FROM hourly WHERE hour_ms < ?1",
                params![now_ms - retention.rollups_ms],
            )?;
            Ok((raw, rollups))
        })
        .await
    }
}

fn decode_outcome(kind: &str, failure: Option<&str>) -> Option<ProbeOutcome> {
    Some(match kind {
        "up" => ProbeOutcome::Up,
        "down" => ProbeOutcome::Down(failure?.parse().ok()?),
        "probe_error" => ProbeOutcome::ProbeError(failure?.parse().ok()?),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshuptime_domain::ids::{MonitorId, NodeId, RevisionId};
    use meshuptime_domain::monitor::{
        Observation, ProbeFailure, ProbeOutcome, TargetFailure, logical_id,
    };
    use uuid::Uuid;

    const HOUR: i64 = 3_600_000;
    const DAY: i64 = 24 * HOUR;
    const NOW: i64 = 1_800_000_000_000;

    fn monitor(n: u128) -> MonitorId {
        MonitorId::from_uuid(Uuid::from_u128(n))
    }

    fn obs(m: u128, window: i64, outcome: ProbeOutcome, latency: Option<u32>) -> Observation {
        let monitor = monitor(m);
        let revision = RevisionId::from_uuid(Uuid::from_u128(500));
        let node = NodeId::from_uuid(Uuid::from_u128(900));
        Observation {
            id: logical_id(monitor, revision, node, window),
            monitor_id: monitor,
            revision_id: revision,
            window_start_ms: window,
            started_at_ms: window + 5,
            outcome,
            latency_ms: latency,
            status: Some(200),
            message: String::new(),
        }
    }

    async fn store() -> (tempfile::TempDir, TelemetryStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = TelemetryStore::open(&dir.path().join("telemetry/observations.db"))
            .await
            .unwrap();
        (dir, store)
    }

    #[tokio::test]
    async fn first_write_wins_and_duplicates_do_not_count() {
        let (_dir, s) = store().await;
        let first = obs(1, NOW, ProbeOutcome::Up, Some(10));
        assert_eq!(s.record(first.clone()).await.unwrap(), Inserted::New);
        assert!(s.contains(first.id).await.unwrap());
        // The same logical observation again, with different data: ignored, never merged.
        let mut again = first.clone();
        again.outcome = ProbeOutcome::Down(TargetFailure::Timeout);
        assert_eq!(s.record(again).await.unwrap(), Inserted::Duplicate);
        let up = s.uptime(monitor(1), NOW - DAY).await.unwrap();
        assert_eq!((up.up, up.down), (1, 0));
        assert_eq!(
            s.observations(monitor(1), None, 10).await.unwrap(),
            vec![first]
        );
    }

    #[tokio::test]
    async fn rollups_and_uptime_ignore_probe_errors() {
        let (_dir, s) = store().await;
        let outcomes = [
            (0, ProbeOutcome::Up, Some(10)),
            (1, ProbeOutcome::Up, Some(30)),
            (2, ProbeOutcome::Down(TargetFailure::HttpStatus), Some(50)),
            (3, ProbeOutcome::ProbeError(ProbeFailure::Capacity), None),
            (4, ProbeOutcome::Up, Some(20)),
        ];
        for (i, outcome, latency) in outcomes {
            // Spread over two hours.
            s.record(obs(1, NOW - 2 * HOUR + i * 30 * 60_000, outcome, latency))
                .await
                .unwrap();
        }
        s.record(obs(
            2,
            NOW,
            ProbeOutcome::Down(TargetFailure::Timeout),
            None,
        ))
        .await
        .unwrap();
        let up = s.uptime(monitor(1), NOW - DAY).await.unwrap();
        assert_eq!((up.up, up.down, up.probe_errors), (3, 1, 1));
        assert_eq!(up.ratio(), Some(0.75));
        assert_eq!(up.latency_max_ms, Some(50));
        assert_eq!(up.latency_avg_ms(), Some(27));
        // Nothing observed: no ratio, not 0 % or 100 %.
        assert_eq!(s.uptime(monitor(3), NOW - DAY).await.unwrap().ratio(), None);
    }

    #[tokio::test]
    async fn prune_removes_raw_before_rollups() {
        let (_dir, s) = store().await;
        s.record(obs(1, NOW - 2 * DAY, ProbeOutcome::Up, None))
            .await
            .unwrap();
        s.record(obs(
            1,
            NOW - 40 * DAY,
            ProbeOutcome::Down(TargetFailure::Timeout),
            None,
        ))
        .await
        .unwrap();
        s.record(obs(1, NOW - HOUR, ProbeOutcome::Up, None))
            .await
            .unwrap();
        let retention = Retention {
            raw_ms: DAY,
            rollups_ms: 30 * DAY,
        };
        let pruned = s.prune(NOW, retention).await.unwrap();
        assert_eq!(pruned, (2, 1));
        assert_eq!(s.observations(monitor(1), None, 10).await.unwrap().len(), 1);
        // The 2-day-old rollup survives the raw row; the 40-day-old one is gone.
        let up = s.uptime(monitor(1), NOW - 60 * DAY).await.unwrap();
        assert_eq!((up.up, up.down), (2, 0));
    }

    #[tokio::test]
    async fn history_pages_newest_first_and_survives_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("observations.db");
        let s = TelemetryStore::open(&path).await.unwrap();
        for i in 0..5 {
            s.record(obs(1, NOW + i * 60_000, ProbeOutcome::Up, Some(1)))
                .await
                .unwrap();
        }
        let page = s.observations(monitor(1), None, 2).await.unwrap();
        assert_eq!(
            page.iter().map(|o| o.window_start_ms).collect::<Vec<_>>(),
            vec![NOW + 4 * 60_000, NOW + 3 * 60_000]
        );
        let next = s
            .observations(monitor(1), Some(page[1].window_start_ms), 2)
            .await
            .unwrap();
        assert_eq!(
            next.iter().map(|o| o.window_start_ms).collect::<Vec<_>>(),
            vec![NOW + 2 * 60_000, NOW + 60_000]
        );
        drop(s);
        let reopened = TelemetryStore::open(&path).await.unwrap();
        assert_eq!(
            reopened
                .observations(monitor(1), None, 10)
                .await
                .unwrap()
                .len(),
            5
        );
    }
}
