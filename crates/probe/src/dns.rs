//! DNS record checks, and the hickory resolver behind the guarded resolver.
//!
//! A DNS check asks the configured resolvers (the system's, or `monitoring.nameservers`) for
//! one record type and compares the answers with the expected values. It connects to no
//! target, so the target policy does not apply to it.

use crate::ProbeReport;
use crate::resolve::{Failure, LookupError, NameLookup};
use futures::future::BoxFuture;
use hickory_resolver::config::LookupIpStrategy;
use hickory_resolver::config::{NameServerConfig, ResolverConfig};
use hickory_resolver::net::NetError;
use hickory_resolver::net::runtime::TokioRuntimeProvider;
use hickory_resolver::proto::rr::{RData, RecordType};
use hickory_resolver::{Resolver, TokioResolver};
use meshuptime_domain::monitor::{DnsCheck, DnsRecordType, ProbeFailure, TargetFailure};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

fn resolver(
    nameservers: Option<&[SocketAddr]>,
    for_checks: bool,
) -> Result<TokioResolver, Failure> {
    let unavailable = |e: &dyn std::fmt::Display| {
        Failure::probe(
            ProbeFailure::ResolverUnavailable,
            format!("DNS resolver: {e}"),
        )
    };
    let mut builder = match nameservers {
        Some(servers) => {
            let configs = servers
                .iter()
                .map(|s| {
                    let mut ns = NameServerConfig::udp_and_tcp(s.ip());
                    for connection in &mut ns.connections {
                        connection.port = s.port();
                    }
                    ns
                })
                .collect();
            Resolver::builder_with_config(
                ResolverConfig::from_name_servers(configs),
                TokioRuntimeProvider::default(),
            )
        }
        None => Resolver::builder_tokio().map_err(|e| unavailable(&e))?,
    };
    let opts = builder.options_mut();
    opts.timeout = Duration::from_secs(3);
    opts.attempts = 1;
    opts.ip_strategy = LookupIpStrategy::Ipv4AndIpv6;
    if for_checks {
        // Every DNS check asks again; a cached answer would hide a change.
        opts.cache_size = 0;
    }
    builder.build().map_err(|e| unavailable(&e))
}

/// The real name lookup for the guarded resolver.
pub struct HickoryLookup(TokioResolver);

impl HickoryLookup {
    pub fn system() -> Result<HickoryLookup, Failure> {
        Ok(HickoryLookup(resolver(None, false)?))
    }

    pub fn with_nameservers(servers: &[SocketAddr]) -> Result<HickoryLookup, Failure> {
        Ok(HickoryLookup(resolver(Some(servers), false)?))
    }
}

impl NameLookup for HickoryLookup {
    fn lookup_ip<'a>(&'a self, host: &'a str) -> BoxFuture<'a, Result<Vec<IpAddr>, LookupError>> {
        Box::pin(async move {
            match self.0.lookup_ip(fqdn(host)).await {
                Ok(lookup) => Ok(lookup.iter().collect()),
                Err(e) if e.is_nx_domain() => Err(LookupError::NoSuchName),
                Err(e) if e.is_no_records_found() => Err(LookupError::NoRecords),
                Err(e) => Err(LookupError::Unavailable(e.to_string())),
            }
        })
    }
}

/// Names are absolute: search domains never change what a check asks.
fn fqdn(name: &str) -> String {
    if name.ends_with('.') {
        name.to_string()
    } else {
        format!("{name}.")
    }
}

pub struct DnsProbe {
    resolver: TokioResolver,
}

impl DnsProbe {
    pub fn system() -> Result<DnsProbe, Failure> {
        Ok(DnsProbe {
            resolver: resolver(None, true)?,
        })
    }

    pub fn with_nameservers(servers: &[SocketAddr]) -> Result<DnsProbe, Failure> {
        Ok(DnsProbe {
            resolver: resolver(Some(servers), true)?,
        })
    }

    pub async fn check(&self, check: &DnsCheck, deadline: Duration) -> ProbeReport {
        let started = Instant::now();
        let record_type = match check.record_type {
            DnsRecordType::A => RecordType::A,
            DnsRecordType::Aaaa => RecordType::AAAA,
            DnsRecordType::Cname => RecordType::CNAME,
            DnsRecordType::Mx => RecordType::MX,
            DnsRecordType::Txt => RecordType::TXT,
            DnsRecordType::Ns => RecordType::NS,
        };
        let lookup = match tokio::time::timeout(
            deadline,
            self.resolver.lookup(fqdn(&check.name), record_type),
        )
        .await
        {
            // Our resolver did not answer: this node's problem (a recursive resolver answers
            // SERVFAIL when the domain's servers fail).
            Err(_) => {
                return ProbeReport::failed(
                    Failure::probe(
                        ProbeFailure::ResolverUnavailable,
                        format!(
                            "the resolver did not answer within {} ms",
                            deadline.as_millis()
                        ),
                    ),
                    None,
                    None,
                );
            }
            Ok(Err(e)) if e.is_nx_domain() => {
                return failed(
                    TargetFailure::DnsNoSuchName,
                    format!("{} does not exist", check.name),
                    started,
                );
            }
            Ok(Err(e)) if e.is_no_records_found() => {
                return failed(
                    TargetFailure::DnsNoRecords,
                    format!("no {record_type} records"),
                    started,
                );
            }
            // An answer with an error code (SERVFAIL, REFUSED…) is about the domain; failing to
            // talk to the resolver at all is about this node.
            Ok(Err(e @ NetError::Dns(_))) => {
                return failed(TargetFailure::DnsError, e.to_string(), started);
            }
            Ok(Err(e)) => {
                return ProbeReport::failed(
                    Failure::probe(
                        ProbeFailure::ResolverUnavailable,
                        format!("DNS resolver: {e}"),
                    ),
                    None,
                    None,
                );
            }
            Ok(Ok(lookup)) => lookup,
        };
        let latency = started.elapsed();
        let answers: Vec<String> = lookup
            .answers()
            .iter()
            .filter(|r| r.record_type() == record_type)
            .filter_map(|r| answer_text(&r.data))
            .collect();
        if answers.is_empty() {
            return failed(
                TargetFailure::DnsNoRecords,
                format!("no {record_type} records"),
                started,
            );
        }
        let missing: Vec<&String> = check
            .expected
            .iter()
            .filter(|want| !answers.iter().any(|got| same(got, want)))
            .collect();
        if !missing.is_empty() {
            let mut message = format!("expected {missing:?}; the answer was {answers:?}");
            crate::truncate_chars(&mut message, 256);
            return ProbeReport::failed(
                Failure::target(TargetFailure::DnsMismatch, message),
                Some(latency),
                None,
            );
        }
        ProbeReport::up(latency, None)
    }
}

fn failed(failure: TargetFailure, message: String, started: Instant) -> ProbeReport {
    ProbeReport::failed(
        Failure::target(failure, message),
        Some(started.elapsed()),
        None,
    )
}

fn answer_text(data: &RData) -> Option<String> {
    Some(match data {
        RData::A(a) => a.0.to_string(),
        RData::AAAA(a) => a.0.to_string(),
        RData::CNAME(name) => name.0.to_string(),
        RData::NS(name) => name.0.to_string(),
        RData::MX(mx) => mx.exchange.to_string(),
        RData::TXT(txt) => txt
            .txt_data
            .iter()
            .map(|part| String::from_utf8_lossy(part).into_owned())
            .collect::<String>(),
        _ => return None,
    })
}

/// Addresses compare as addresses; names case-insensitively, with or without the root dot.
fn same(got: &str, want: &str) -> bool {
    if let (Ok(a), Ok(b)) = (got.parse::<IpAddr>(), want.parse::<IpAddr>()) {
        return a == b;
    }
    got.trim_end_matches('.')
        .eq_ignore_ascii_case(want.trim_end_matches('.'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::dns_server;
    use hickory_resolver::proto::rr::rdata::{A, AAAA, CNAME, MX, NS, TXT};
    use hickory_resolver::proto::rr::{Name, RData};
    use meshuptime_domain::monitor::{DnsCheck, DnsRecordType, ProbeOutcome, TargetFailure};
    use std::str::FromStr;
    use std::time::Duration;

    async fn server() -> std::net::SocketAddr {
        let n = |s: &str| Name::from_str(s).unwrap();
        dns_server(vec![
            (
                "www.example.test.",
                RData::A(A("93.184.216.34".parse().unwrap())),
            ),
            (
                "www.example.test.",
                RData::AAAA(AAAA("2606:2800:220:1::1".parse().unwrap())),
            ),
            (
                "alias.example.test.",
                RData::CNAME(CNAME(n("www.example.test."))),
            ),
            (
                "example.test.",
                RData::MX(MX::new(10, n("mail.example.test."))),
            ),
            (
                "example.test.",
                RData::TXT(TXT::try_new(["v=spf1 -all".as_bytes().to_vec()].into_iter()).unwrap()),
            ),
            ("example.test.", RData::NS(NS(n("ns1.example.test.")))),
        ])
        .await
    }

    fn check(name: &str, record_type: DnsRecordType, expected: &[&str]) -> DnsCheck {
        DnsCheck {
            name: name.into(),
            record_type,
            expected: expected.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[tokio::test]
    async fn dns_matches_expected_records() {
        let addr = server().await;
        let probe = DnsProbe::with_nameservers(&[addr]).unwrap();
        let t = Duration::from_secs(3);
        let cases = [
            (
                check("www.example.test", DnsRecordType::A, &["93.184.216.34"]),
                ProbeOutcome::Up,
            ),
            (
                check("www.example.test", DnsRecordType::A, &[]),
                ProbeOutcome::Up,
            ),
            (
                check(
                    "www.example.test",
                    DnsRecordType::Aaaa,
                    &["2606:2800:220:1::1"],
                ),
                ProbeOutcome::Up,
            ),
            (
                check(
                    "alias.example.test",
                    DnsRecordType::Cname,
                    &["www.example.test"],
                ),
                ProbeOutcome::Up,
            ),
            (
                check("example.test", DnsRecordType::Mx, &["mail.example.test."]),
                ProbeOutcome::Up,
            ),
            (
                check("example.test", DnsRecordType::Txt, &["v=spf1 -all"]),
                ProbeOutcome::Up,
            ),
            (
                check("example.test", DnsRecordType::Ns, &["NS1.example.test"]),
                ProbeOutcome::Up,
            ),
            (
                check("www.example.test", DnsRecordType::A, &["1.2.3.4"]),
                ProbeOutcome::Down(TargetFailure::DnsMismatch),
            ),
            (
                check("www.example.test", DnsRecordType::Mx, &[]),
                ProbeOutcome::Down(TargetFailure::DnsNoRecords),
            ),
        ];
        for (c, expected) in cases {
            let report = probe.check(&c, t).await;
            assert_eq!(report.outcome, expected, "{c:?}: {}", report.message);
        }
    }

    #[tokio::test]
    async fn a_mismatch_message_is_cut_on_a_character_boundary() {
        let addr = server().await;
        let probe = DnsProbe::with_nameservers(&[addr]).unwrap();
        let long = "é".repeat(200);
        let report = probe
            .check(
                &check("www.example.test", DnsRecordType::A, &[&long]),
                Duration::from_secs(3),
            )
            .await;
        assert_eq!(
            report.outcome,
            ProbeOutcome::Down(TargetFailure::DnsMismatch)
        );
        assert!(report.message.chars().count() <= 256);
    }

    #[tokio::test]
    async fn a_resolver_that_does_not_answer_is_a_probe_error() {
        // A UDP socket that receives queries and never replies.
        let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = silent.local_addr().unwrap();
        let probe = DnsProbe::with_nameservers(&[addr]).unwrap();
        let report = probe
            .check(
                &check("www.example.test", DnsRecordType::A, &[]),
                Duration::from_secs(1),
            )
            .await;
        assert_eq!(
            report.outcome,
            meshuptime_domain::monitor::ProbeOutcome::ProbeError(
                meshuptime_domain::monitor::ProbeFailure::ResolverUnavailable
            ),
            "{}",
            report.message
        );
        drop(silent);
    }

    #[tokio::test]
    async fn nxdomain_is_a_target_failure() {
        let addr = server().await;
        let probe = DnsProbe::with_nameservers(&[addr]).unwrap();
        let report = probe
            .check(
                &check("missing.example.test", DnsRecordType::A, &[]),
                Duration::from_secs(3),
            )
            .await;
        assert_eq!(
            report.outcome,
            ProbeOutcome::Down(TargetFailure::DnsNoSuchName)
        );
    }

    #[tokio::test]
    async fn the_guarded_resolver_can_use_hickory() {
        let addr = server().await;
        let resolver = crate::GuardedResolver::new(
            crate::TargetPolicy::default_deny(),
            std::sync::Arc::new(HickoryLookup::with_nameservers(&[addr]).unwrap()),
        );
        let got: std::collections::BTreeSet<std::net::IpAddr> = resolver
            .resolve("www.example.test")
            .await
            .unwrap()
            .into_iter()
            .collect();
        let want: std::collections::BTreeSet<std::net::IpAddr> = [
            "93.184.216.34".parse().unwrap(),
            "2606:2800:220:1::1".parse().unwrap(),
        ]
        .into_iter()
        .collect();
        assert_eq!(got, want);
    }
}
