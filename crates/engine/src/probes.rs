//! The real checker: one probe per check kind, sharing the guarded resolver.

use crate::scheduler::Checker;
use futures::future::BoxFuture;
use meshuptime_domain::monitor::{CheckSpec, MonitorSpec, ProbeFailure};
use meshuptime_probe::{
    DnsProbe, Failure, GuardedResolver, HickoryLookup, HttpProbe, ProbeReport, TargetPolicy,
    TcpProbe, TlsProbe,
};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

pub struct Probes {
    http: HttpProbe,
    tcp: TcpProbe,
    tls: TlsProbe,
    dns: DnsProbe,
}

impl Probes {
    /// Probes under `policy`, resolving with `nameservers` (empty: the system's resolvers).
    pub fn new(policy: TargetPolicy, nameservers: &[SocketAddr]) -> Result<Probes, Failure> {
        let (lookup, dns) = if nameservers.is_empty() {
            (HickoryLookup::system()?, DnsProbe::system()?)
        } else {
            (
                HickoryLookup::with_nameservers(nameservers)?,
                DnsProbe::with_nameservers(nameservers)?,
            )
        };
        let resolver = GuardedResolver::new(policy, Arc::new(lookup));
        Ok(Probes {
            http: HttpProbe::new(resolver.clone(), Vec::new())?,
            tcp: TcpProbe::new(resolver.clone()),
            tls: TlsProbe::platform(resolver, Vec::new())?,
            dns,
        })
    }
}

impl Checker for Probes {
    fn check<'a>(&'a self, spec: &'a MonitorSpec) -> BoxFuture<'a, ProbeReport> {
        let deadline = Duration::from_millis(u64::from(spec.timeout_ms));
        Box::pin(async move {
            match &spec.check {
                CheckSpec::Http(c) => self.http.check(c, deadline).await,
                CheckSpec::Tcp(c) => self.tcp.check(c, deadline).await,
                CheckSpec::Tls(c) => self.tls.check(c, deadline).await,
                CheckSpec::Dns(c) => self.dns.check(c, deadline).await,
                CheckSpec::Heartbeat(_) => ProbeReport::failed(
                    Failure::probe(
                        ProbeFailure::Internal,
                        "heartbeat monitors are pinged, not checked",
                    ),
                    None,
                    None,
                ),
            }
        })
    }
}
