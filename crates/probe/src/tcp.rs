//! TCP connectivity checks.

use crate::ProbeReport;
use crate::resolve::{Failure, GuardedResolver};
use meshuptime_domain::monitor::{TargetFailure, TcpCheck};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;

pub struct TcpProbe {
    resolver: GuardedResolver,
}

impl TcpProbe {
    pub fn new(resolver: GuardedResolver) -> TcpProbe {
        TcpProbe { resolver }
    }

    pub async fn check(&self, check: &TcpCheck, deadline: Duration) -> ProbeReport {
        let started = Instant::now();
        match tokio::time::timeout(
            deadline,
            connect(&self.resolver, &check.host, check.port, deadline / 2),
        )
        .await
        {
            Ok(Ok(_)) => ProbeReport::up(started.elapsed(), None),
            Ok(Err(failure)) => ProbeReport::failed(failure, None, None),
            Err(_) => ProbeReport::failed(
                Failure::target(
                    TargetFailure::Timeout,
                    format!("no connection within {} ms", deadline.as_millis()),
                ),
                None,
                None,
            ),
        }
    }
}

/// Connects to the first permitted address of `host` that accepts.
/// Names must resolve within `resolve_budget` (else a probe error: this node's resolver failed).
pub(crate) async fn connect(
    resolver: &GuardedResolver,
    host: &str,
    port: u16,
    resolve_budget: Duration,
) -> Result<TcpStream, Failure> {
    let mut last = None;
    for addr in resolver.resolve_socket(host, port, resolve_budget).await? {
        match TcpStream::connect(addr).await {
            Ok(stream) => return Ok(stream),
            Err(e) => last = Some(e),
        }
    }
    Err(match last {
        Some(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
            Failure::target(TargetFailure::ConnectionRefused, "connection refused")
        }
        Some(e) => Failure::target(TargetFailure::ConnectionFailed, e.to_string()),
        None => Failure::target(TargetFailure::ConnectionFailed, "no address to connect to"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::loopback_resolver;
    use meshuptime_domain::monitor::{ProbeFailure, ProbeOutcome, TargetFailure, TcpCheck};
    use std::time::Duration;

    #[tokio::test]
    async fn tcp_connects_or_reports_refused() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let probe = TcpProbe::new(loopback_resolver());
        let check = |host: &str, port| TcpCheck {
            host: host.into(),
            port,
        };
        let up = probe
            .check(&check("127.0.0.1", port), Duration::from_secs(2))
            .await;
        assert_eq!(up.outcome, ProbeOutcome::Up);
        assert!(up.latency_ms.is_some());
        let named = probe
            .check(&check("local.test", port), Duration::from_secs(2))
            .await;
        assert_eq!(named.outcome, ProbeOutcome::Up);
        drop(listener);
        let refused = probe
            .check(&check("127.0.0.1", port), Duration::from_secs(2))
            .await;
        assert_eq!(
            refused.outcome,
            ProbeOutcome::Down(TargetFailure::ConnectionRefused)
        );
        let blocked = probe
            .check(&check("internal.test", 80), Duration::from_secs(2))
            .await;
        assert_eq!(
            blocked.outcome,
            ProbeOutcome::ProbeError(ProbeFailure::TargetRefused)
        );
        // A resolver that never answers is this node's problem, not the target's.
        let hung = probe
            .check(&check("hang.test", 80), Duration::from_secs(1))
            .await;
        assert_eq!(
            hung.outcome,
            ProbeOutcome::ProbeError(ProbeFailure::ResolverUnavailable)
        );
    }
}
