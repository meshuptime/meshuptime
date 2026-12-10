//! Name resolution that only ever yields addresses the target policy permits.
//!
//! Every probe dials what this resolver returns, and HTTP uses it as reqwest's resolver,
//! so the policy holds for every connection, including each redirect hop. A name that
//! resolves to both permitted and refused addresses is dialed only at the permitted ones
//! (no DNS rebinding into private space).

use crate::policy::TargetPolicy;
use futures::future::BoxFuture;
use meshuptime_domain::monitor::{ProbeFailure, ProbeOutcome, TargetFailure};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

/// Why a check did not find the target up: the outcome and a short message.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct Failure {
    pub outcome: ProbeOutcome,
    pub message: String,
}

impl Failure {
    pub fn target(failure: TargetFailure, message: impl Into<String>) -> Failure {
        Failure {
            outcome: ProbeOutcome::Down(failure),
            message: message.into(),
        }
    }

    pub fn probe(failure: ProbeFailure, message: impl Into<String>) -> Failure {
        Failure {
            outcome: ProbeOutcome::ProbeError(failure),
            message: message.into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LookupError {
    /// The name does not exist (NXDOMAIN): the target's problem.
    NoSuchName,
    /// The name exists but has no address records.
    NoRecords,
    /// The resolver did not answer: this node's problem.
    Unavailable(String),
}

/// Looks up addresses for a name; the real one is hickory, tests use fixed answers.
pub trait NameLookup: Send + Sync {
    fn lookup_ip<'a>(&'a self, host: &'a str) -> BoxFuture<'a, Result<Vec<IpAddr>, LookupError>>;
}

#[derive(Clone)]
pub struct GuardedResolver {
    policy: Arc<TargetPolicy>,
    lookup: Arc<dyn NameLookup>,
}

impl GuardedResolver {
    pub fn new(policy: TargetPolicy, lookup: Arc<dyn NameLookup>) -> GuardedResolver {
        GuardedResolver {
            policy: Arc::new(policy),
            lookup,
        }
    }

    pub fn policy(&self) -> &TargetPolicy {
        &self.policy
    }

    /// The permitted addresses of `host` (a name, or an IP literal, bracketed or not).
    pub async fn resolve(&self, host: &str) -> Result<Vec<IpAddr>, Failure> {
        let literal = host.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = literal.parse::<IpAddr>() {
            return if self.policy.permits(ip) {
                Ok(vec![ip])
            } else {
                Err(refused(host))
            };
        }
        let answer = self.lookup.lookup_ip(host).await.map_err(|e| match e {
            LookupError::NoSuchName => Failure::target(
                TargetFailure::DnsNoSuchName,
                format!("{host} does not exist"),
            ),
            LookupError::NoRecords => Failure::target(
                TargetFailure::DnsNoRecords,
                format!("{host} has no address records"),
            ),
            LookupError::Unavailable(why) => Failure::probe(
                ProbeFailure::ResolverUnavailable,
                format!("resolving {host}: {why}"),
            ),
        })?;
        let permitted: Vec<IpAddr> = answer
            .into_iter()
            .filter(|ip| self.policy.permits(*ip))
            .collect();
        if permitted.is_empty() {
            return Err(refused(host));
        }
        Ok(permitted)
    }

    /// [`GuardedResolver::resolve`], but a resolver that does not answer within `budget` is a
    /// probe error (this node's resolver failed), never a target timeout.
    pub async fn resolve_within(
        &self,
        host: &str,
        budget: Duration,
    ) -> Result<Vec<IpAddr>, Failure> {
        match tokio::time::timeout(budget, self.resolve(host)).await {
            Ok(result) => result,
            Err(_) => Err(Failure::probe(
                ProbeFailure::ResolverUnavailable,
                format!(
                    "the resolver did not answer for {host} within {} ms",
                    budget.as_millis()
                ),
            )),
        }
    }

    /// The permitted socket addresses for `host:port`, resolved within `budget`.
    pub async fn resolve_socket(
        &self,
        host: &str,
        port: u16,
        budget: Duration,
    ) -> Result<Vec<SocketAddr>, Failure> {
        Ok(self
            .resolve_within(host, budget)
            .await?
            .into_iter()
            .map(|ip| SocketAddr::new(ip, port))
            .collect())
    }
}

fn refused(host: &str) -> Failure {
    Failure::probe(
        ProbeFailure::TargetRefused,
        format!(
            "{host} is not an address the target policy permits (see monitoring.allow_targets)"
        ),
    )
}

impl reqwest::dns::Resolve for GuardedResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let this = self.clone();
        Box::pin(async move {
            let ips = GuardedResolver::resolve(&this, name.as_str())
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;
            let addrs: reqwest::dns::Addrs =
                Box::new(ips.into_iter().map(|ip| SocketAddr::new(ip, 0)));
            Ok(addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use meshuptime_domain::monitor::{ProbeFailure, ProbeOutcome, TargetFailure};
    use std::collections::BTreeMap;
    use std::net::IpAddr;
    use std::sync::Arc;

    struct Fixed(BTreeMap<&'static str, Result<Vec<IpAddr>, LookupError>>);

    impl NameLookup for Fixed {
        fn lookup_ip<'a>(
            &'a self,
            host: &'a str,
        ) -> futures::future::BoxFuture<'a, Result<Vec<IpAddr>, LookupError>> {
            let answer = self
                .0
                .get(host)
                .cloned()
                .unwrap_or(Err(LookupError::NoSuchName));
            Box::pin(async move { answer })
        }
    }

    fn resolver(policy: TargetPolicy) -> GuardedResolver {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        GuardedResolver::new(
            policy,
            Arc::new(Fixed(
                [
                    ("public.test", Ok(vec![ip("93.184.216.34")])),
                    ("private.test", Ok(vec![ip("10.0.0.5")])),
                    ("mixed.test", Ok(vec![ip("10.0.0.5"), ip("93.184.216.34")])),
                    ("empty.test", Err(LookupError::NoRecords)),
                    (
                        "down.test",
                        Err(LookupError::Unavailable("timed out".into())),
                    ),
                ]
                .into_iter()
                .collect(),
            )),
        )
    }

    fn outcome(r: Result<Vec<IpAddr>, Failure>) -> ProbeOutcome {
        r.unwrap_err().outcome
    }

    #[tokio::test]
    async fn resolution_filters_to_permitted_addresses() {
        let r = resolver(TargetPolicy::default_deny());
        assert_eq!(
            r.resolve("public.test").await.unwrap(),
            vec!["93.184.216.34".parse::<IpAddr>().unwrap()]
        );
        // Only the permitted address of a mixed answer is used (no rebinding to private).
        assert_eq!(
            r.resolve("mixed.test").await.unwrap(),
            vec!["93.184.216.34".parse::<IpAddr>().unwrap()]
        );
        assert_eq!(
            outcome(r.resolve("private.test").await),
            ProbeOutcome::ProbeError(ProbeFailure::TargetRefused)
        );
        assert_eq!(
            outcome(r.resolve("nx.test").await),
            ProbeOutcome::Down(TargetFailure::DnsNoSuchName)
        );
        assert_eq!(
            outcome(r.resolve("empty.test").await),
            ProbeOutcome::Down(TargetFailure::DnsNoRecords)
        );
        assert_eq!(
            outcome(r.resolve("down.test").await),
            ProbeOutcome::ProbeError(ProbeFailure::ResolverUnavailable)
        );
    }

    #[tokio::test]
    async fn ip_literals_are_checked_without_a_lookup() {
        let r = resolver(TargetPolicy::default_deny());
        assert_eq!(
            outcome(r.resolve("127.0.0.1").await),
            ProbeOutcome::ProbeError(ProbeFailure::TargetRefused)
        );
        assert_eq!(
            outcome(r.resolve("[::1]").await),
            ProbeOutcome::ProbeError(ProbeFailure::TargetRefused)
        );
        assert!(r.resolve("1.1.1.1").await.is_ok());
        let open = resolver(TargetPolicy::allowing(vec!["127.0.0.0/8".parse().unwrap()]));
        assert!(open.resolve("127.0.0.1").await.is_ok());
    }
}
