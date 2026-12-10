//! Statistics and the written report. Only measured numbers are reported.

use serde::Serialize;
use std::fmt::Write as _;
use std::time::Duration;

/// Latency percentiles of a series, in milliseconds.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Latency {
    pub count: usize,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
}

/// Nearest-rank percentiles.
pub fn latency(samples: &[Duration]) -> Latency {
    if samples.is_empty() {
        return Latency::default();
    }
    let mut ms: Vec<f64> = samples.iter().map(|d| d.as_secs_f64() * 1000.0).collect();
    ms.sort_by(f64::total_cmp);
    let at = |p: f64| {
        let rank = ((p / 100.0) * ms.len() as f64).ceil() as usize;
        ms[rank.clamp(1, ms.len()) - 1]
    };
    Latency {
        count: ms.len(),
        p50_ms: round(at(50.0)),
        p95_ms: round(at(95.0)),
        p99_ms: round(at(99.0)),
        max_ms: round(ms[ms.len() - 1]),
    }
}

fn round(x: f64) -> f64 {
    (x * 10.0).round() / 10.0
}

#[derive(Clone, Debug, Serialize)]
pub struct Environment {
    pub host: String,
    pub cpus: String,
    pub memory_bytes: String,
    pub os: String,
    pub rustc: String,
    pub meshuptime_sha256: String,
    pub corrosion_sha256: String,
    pub notes: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReplicationRun {
    pub rate_per_s: u32,
    pub writes: usize,
    pub to_b: Latency,
    pub to_c: Latency,
    pub not_seen: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct WriteRun {
    pub concurrency: usize,
    pub seconds: f64,
    pub ok: usize,
    pub errors: usize,
    pub timeouts: usize,
    /// A subset of errors/timeouts: the request may have committed.
    pub ambiguous: usize,
    pub per_second: f64,
    pub latency: Latency,
}

#[derive(Clone, Debug, Serialize)]
pub struct ResourceSample {
    pub phase: String,
    pub node: String,
    pub app_rss_kib: u64,
    pub agent_rss_kib: u64,
    pub app_cpu_percent: f64,
    pub agent_cpu_percent: f64,
    pub db_bytes: u64,
    pub wal_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct SoakSample {
    pub elapsed_s: u64,
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub app_rss_kib: u64,
    pub agent_rss_kib: u64,
    pub bookkeeping: Bookkeeping,
}

#[derive(Clone, Debug, Serialize)]
pub struct Bookkeeping {
    pub heartbeat_rows: u64,
    pub latest_heartbeat_ms: u64,
    pub heartbeat_clock_rows: u64,
    pub sync_gap_rows: u64,
    pub crsql_change_rows: u64,
}

impl Bookkeeping {
    pub const QUERY: &str = "SELECT (SELECT count(*) FROM node_heartbeats),
        (SELECT max(sent_at_ms) FROM node_heartbeats),
        (SELECT count(*) FROM node_heartbeats__crsql_clock),
        (SELECT count(*) FROM __corro_bookkeeping_gaps),
        (SELECT count(*) FROM crsql_changes)";

    pub fn parse(response: &str) -> anyhow::Result<Self> {
        use anyhow::Context as _;
        let events = response
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<Result<Vec<_>, _>>()?;
        anyhow::ensure!(
            events.len() == 3
                && events[0].get("columns").is_some()
                && events[2].get("eoq").is_some(),
            "incomplete bookkeeping query: {response}"
        );
        let [
            heartbeat_rows,
            latest_heartbeat_ms,
            heartbeat_clock_rows,
            sync_gap_rows,
            crsql_change_rows,
        ] = serde_json::from_value::<[u64; 5]>(events[1]["row"][1].clone())
            .context("invalid bookkeeping counts")?;
        Ok(Self {
            heartbeat_rows,
            latest_heartbeat_ms,
            heartbeat_clock_rows,
            sync_gap_rows,
            crsql_change_rows,
        })
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Results {
    pub label: String,
    pub environment: Environment,
    pub replication: Vec<ReplicationRun>,
    pub writes: Vec<WriteRun>,
    pub resources: Vec<ResourceSample>,
    pub soak: Vec<SoakSample>,
    pub soak_heartbeat_ms: u64,
}

fn mib(kib: u64) -> String {
    format!("{:.1}", kib as f64 / 1024.0)
}

/// The human summary written next to `results.json`.
pub fn summary(r: &Results) -> String {
    let mut s = String::new();
    let e = &r.environment;
    let _ = writeln!(s, "# Benchmark results: {}\n", r.label);
    let _ = writeln!(s, "## Environment\n");
    let _ = writeln!(
        s,
        "- Host: {} ({} CPUs, {} bytes of memory), {}",
        e.host, e.cpus, e.memory_bytes, e.os
    );
    let _ = writeln!(s, "- Toolchain: {}", e.rustc);
    let _ = writeln!(s, "- meshuptime sha256: `{}`", e.meshuptime_sha256);
    let _ = writeln!(
        s,
        "- corrosion (post-quantum build) sha256: `{}`",
        e.corrosion_sha256
    );
    let _ = writeln!(s, "- {}\n", e.notes);
    let _ = writeln!(
        s,
        "## B1: replication latency (a write acknowledged on A, until B and C serve it)\n"
    );
    let _ = writeln!(
        s,
        "| Rate | Writes | → B p50 / p95 / p99 / max (ms) | → C p50 / p95 / p99 / max (ms) | Not seen |"
    );
    let _ = writeln!(s, "|---|---|---|---|---|");
    for run in &r.replication {
        let f = |l: &Latency| format!("{} / {} / {} / {}", l.p50_ms, l.p95_ms, l.p99_ms, l.max_ms);
        let _ = writeln!(
            s,
            "| {}/s | {} | {} | {} | {} |",
            run.rate_per_s,
            run.writes,
            f(&run.to_b),
            f(&run.to_c),
            run.not_seen
        );
    }
    let _ = writeln!(
        s,
        "\n## B2: writes through the API (monitor creation on A)\n"
    );
    let _ = writeln!(
        s,
        "| Concurrency | Seconds | OK | Errors | Timeouts | Ambiguous | Writes/s | p50 / p95 / p99 / max (ms) |"
    );
    let _ = writeln!(s, "|---|---|---|---|---|---|---|---|");
    for w in &r.writes {
        let l = &w.latency;
        let _ = writeln!(
            s,
            "| {} | {:.1} | {} | {} | {} | {} | {:.1} | {} / {} / {} / {} |",
            w.concurrency,
            w.seconds,
            w.ok,
            w.errors,
            w.timeouts,
            w.ambiguous,
            w.per_second,
            l.p50_ms,
            l.p95_ms,
            l.p99_ms,
            l.max_ms
        );
    }
    let _ = writeln!(s, "\n## B3: resources per node\n");
    let _ = writeln!(
        s,
        "| Phase | Node | App RSS (MiB) | Agent RSS (MiB) | App CPU % | Agent CPU % | DB (KiB) | WAL (KiB) |"
    );
    let _ = writeln!(s, "|---|---|---|---|---|---|---|---|");
    for x in &r.resources {
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} | {:.1} | {:.1} | {} | {} |",
            x.phase,
            x.node,
            mib(x.app_rss_kib),
            mib(x.agent_rss_kib),
            x.app_cpu_percent,
            x.agent_cpu_percent,
            x.db_bytes / 1024,
            x.wal_bytes / 1024
        );
    }
    let _ = writeln!(
        s,
        "\n## B4: heartbeat soak (every {} ms, node A)\n",
        r.soak_heartbeat_ms
    );
    if r.soak.is_empty() {
        let _ = writeln!(s, "Skipped (`--soak-seconds 0`).");
        return s;
    }
    let _ = writeln!(
        s,
        "| Elapsed (s) | DB (KiB) | WAL (KiB) | App RSS (MiB) | Agent RSS (MiB) |"
    );
    let _ = writeln!(s, "|---|---|---|---|---|");
    for x in &r.soak {
        let _ = writeln!(
            s,
            "| {} | {} | {} | {} | {} |",
            x.elapsed_s,
            x.db_bytes / 1024,
            x.wal_bytes / 1024,
            mib(x.app_rss_kib),
            mib(x.agent_rss_kib)
        );
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_of_known_series() {
        let samples: Vec<Duration> = (1..=100).map(Duration::from_millis).collect();
        let l = latency(&samples);
        assert_eq!(l.count, 100);
        assert_eq!(l.p50_ms, 50.0);
        assert_eq!(l.p95_ms, 95.0);
        assert_eq!(l.p99_ms, 99.0);
        assert_eq!(l.max_ms, 100.0);
        assert_eq!(latency(&[]), Latency::default());
        let one = latency(&[Duration::from_millis(7)]);
        assert_eq!((one.p50_ms, one.p99_ms), (7.0, 7.0));
    }

    #[test]
    fn summary_contains_environment_block_and_every_section() {
        let r = Results {
            label: "test".into(),
            environment: Environment {
                host: "Mac".into(),
                cpus: "10".into(),
                memory_bytes: "17179869184".into(),
                os: "macOS".into(),
                rustc: "rustc 1.98.1".into(),
                meshuptime_sha256: "aa".into(),
                corrosion_sha256: "bb".into(),
                notes: "native".into(),
            },
            replication: vec![],
            writes: vec![],
            resources: vec![],
            soak: vec![],
            soak_heartbeat_ms: 100,
        };
        let text = summary(&r);
        for needle in [
            "## Environment",
            "rustc 1.98.1",
            "`aa`",
            "## B1",
            "## B2",
            "## B3",
            "## B4",
            "every 100 ms",
        ] {
            assert!(text.contains(needle), "{needle}");
        }
    }
}
