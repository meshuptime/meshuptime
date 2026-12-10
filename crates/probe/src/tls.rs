//! TLS certificate checks: the chain must verify, and the leaf must not expire within
//! `min_days_remaining`.

use crate::resolve::{Failure, GuardedResolver};
use crate::{ProbeReport, millis, tcp};
use meshuptime_domain::monitor::{ProbeFailure, ProbeOutcome, TargetFailure, TlsCheck};
use rustls::client::danger::ServerCertVerifier;
use rustls::pki_types::{CertificateDer, ServerName};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub struct TlsProbe {
    resolver: GuardedResolver,
    config: Arc<rustls::ClientConfig>,
}

fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

impl TlsProbe {
    /// Verifies with the operating system's trust store (as HTTPS checks do), plus `extra_roots`.
    pub fn platform(
        resolver: GuardedResolver,
        extra_roots: Vec<CertificateDer<'static>>,
    ) -> Result<TlsProbe, Failure> {
        let verifier =
            rustls_platform_verifier::Verifier::new_with_extra_roots(extra_roots, provider())
                .map_err(|e| {
                    Failure::probe(ProbeFailure::Internal, format!("TLS trust store: {e}"))
                })?;
        TlsProbe::with_verifier(resolver, Arc::new(verifier))
    }

    pub fn with_verifier(
        resolver: GuardedResolver,
        verifier: Arc<dyn ServerCertVerifier>,
    ) -> Result<TlsProbe, Failure> {
        let config = rustls::ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| Failure::probe(ProbeFailure::Internal, format!("TLS configuration: {e}")))?
            .dangerous()
            .with_custom_certificate_verifier(verifier)
            .with_no_client_auth();
        Ok(TlsProbe {
            resolver,
            config: Arc::new(config),
        })
    }

    pub async fn check(&self, check: &TlsCheck, deadline: Duration) -> ProbeReport {
        let started = Instant::now();
        match tokio::time::timeout(deadline, self.run(check, started, deadline)).await {
            Ok(Ok(report)) => report,
            Ok(Err(failure)) => ProbeReport::failed(failure, None, None),
            Err(_) => ProbeReport::failed(
                Failure::target(
                    TargetFailure::Timeout,
                    format!("no TLS handshake within {} ms", deadline.as_millis()),
                ),
                None,
                None,
            ),
        }
    }

    async fn run(
        &self,
        check: &TlsCheck,
        started: Instant,
        deadline: Duration,
    ) -> Result<ProbeReport, Failure> {
        let tcp = tcp::connect(&self.resolver, &check.host, check.port, deadline / 2).await?;
        let host = check
            .host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_string();
        let server_name = ServerName::try_from(host)
            .map_err(|e| Failure::probe(ProbeFailure::Internal, format!("server name: {e}")))?;
        let tls = tokio_rustls::TlsConnector::from(self.config.clone())
            .connect(server_name, tcp)
            .await
            .map_err(handshake_failure)?;
        let latency = started.elapsed();
        let leaf = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|chain| chain.first())
            .ok_or_else(|| Failure::target(TargetFailure::CertificateInvalid, "no certificate"))?;
        let (_, cert) = x509_parser::parse_x509_certificate(leaf.as_ref()).map_err(|e| {
            Failure::target(
                TargetFailure::CertificateInvalid,
                format!("unreadable certificate: {e}"),
            )
        })?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
            .unwrap_or_default();
        let days = (cert.validity().not_after.timestamp() - now).div_euclid(86_400);
        let message = format!("the certificate expires in {days} days");
        if days < i64::from(check.min_days_remaining) {
            return Ok(ProbeReport {
                outcome: ProbeOutcome::Down(TargetFailure::CertificateExpiring),
                latency_ms: Some(millis(latency)),
                status: None,
                message: format!("{message} (minimum {})", check.min_days_remaining),
            });
        }
        Ok(ProbeReport {
            outcome: ProbeOutcome::Up,
            latency_ms: Some(millis(latency)),
            status: None,
            message,
        })
    }
}

fn handshake_failure(e: std::io::Error) -> Failure {
    match e
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<rustls::Error>())
    {
        Some(rustls::Error::InvalidCertificate(why)) => Failure::target(
            TargetFailure::CertificateInvalid,
            format!("invalid certificate: {why:?}"),
        ),
        Some(other) => Failure::target(TargetFailure::Tls, format!("TLS: {other}")),
        None => Failure::target(TargetFailure::ConnectionFailed, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{loopback_resolver, test_pki, tls_server};
    use meshuptime_domain::monitor::{ProbeOutcome, TargetFailure, TlsCheck};
    use std::sync::Arc;
    use std::time::Duration;

    fn verifier(
        root: rustls::pki_types::CertificateDer<'static>,
    ) -> Arc<dyn rustls::client::danger::ServerCertVerifier> {
        let mut roots = rustls::RootCertStore::empty();
        roots.add(root).unwrap();
        rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::new(rustls::crypto::aws_lc_rs::default_provider()),
        )
        .build()
        .unwrap()
    }

    #[tokio::test]
    async fn tls_reports_days_remaining_and_fails_when_expiring() {
        let (ca, chain, key) = test_pki(40);
        let addr = tls_server(chain, key).await;
        let probe = TlsProbe::with_verifier(loopback_resolver(), verifier(ca)).unwrap();
        let check = |min| TlsCheck {
            host: "localhost".into(),
            port: addr.port(),
            min_days_remaining: min,
        };
        // localhost is not in the loopback resolver's table; the IP works.
        let ip_check = |min| TlsCheck {
            host: "127.0.0.1".into(),
            ..check(min)
        };
        let fine = probe.check(&ip_check(14), Duration::from_secs(5)).await;
        assert_eq!(fine.outcome, ProbeOutcome::Up, "{}", fine.message);
        assert!(fine.message.contains("40 days"), "{}", fine.message);
        let soon = probe.check(&ip_check(60), Duration::from_secs(5)).await;
        assert_eq!(
            soon.outcome,
            ProbeOutcome::Down(TargetFailure::CertificateExpiring)
        );
    }

    #[tokio::test]
    async fn tls_untrusted_or_expired_chain_is_a_target_failure() {
        let (_, chain, key) = test_pki(40);
        let addr = tls_server(chain, key).await;
        let (other_ca, _, _) = test_pki(40);
        let probe = TlsProbe::with_verifier(loopback_resolver(), verifier(other_ca)).unwrap();
        let check = TlsCheck {
            host: "127.0.0.1".into(),
            port: addr.port(),
            min_days_remaining: 1,
        };
        let untrusted = probe.check(&check, Duration::from_secs(5)).await;
        assert_eq!(
            untrusted.outcome,
            ProbeOutcome::Down(TargetFailure::CertificateInvalid)
        );

        let (ca, chain, key) = test_pki(-3);
        let addr = tls_server(chain, key).await;
        let probe = TlsProbe::with_verifier(loopback_resolver(), verifier(ca)).unwrap();
        let check = TlsCheck {
            host: "127.0.0.1".into(),
            port: addr.port(),
            min_days_remaining: 1,
        };
        let expired = probe.check(&check, Duration::from_secs(5)).await;
        assert_eq!(
            expired.outcome,
            ProbeOutcome::Down(TargetFailure::CertificateInvalid)
        );
        assert!(
            expired.message.to_lowercase().contains("expired"),
            "{}",
            expired.message
        );
    }
}
