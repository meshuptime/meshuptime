//! Refuses a Corrosion instance that cannot satisfy the transport policy.
//!
//! Both layers must pass before a controller activates an instance:
//! 1. [`Gate::check_config`]: the Corrosion configuration and its certificate and key files.
//! 2. [`Gate::verify_endpoint`]: probes against the running gossip endpoint. Stock Corrosion
//!    ignores configuration keys it does not know, so a configuration that looks right is not
//!    evidence; only what the endpoint negotiates is.

use std::fmt;
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rustls::NamedGroup;
use rustls::client::WebPkiServerVerifier;
use rustls::client::danger::ServerCertVerifier as _;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{
    CertificateDer, CertificateRevocationListDer, PrivateKeyDer, ServerName, UnixTime,
};
use rustls::server::WebPkiClientVerifier;
use rustls::sign::CertifiedKey;
use serde::Deserialize;

use crate::certinfo::{CertificateInfo, inspect};
use crate::pki::{CertificateAuthority, Identity, KeyKind, Validity};
use crate::policy::{TransportPolicy, group_name, root_store, scheme_name};
use crate::probe::{CLASSICAL_KX_GROUPS, CLASSICAL_SIGNATURE_SCHEMES, Offer, ProbeReport, probe};

#[derive(Debug, thiserror::Error)]
pub enum GateError {
    #[error("reading {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("parsing the Corrosion configuration: {0}")]
    Parse(#[from] toml::de::Error),
    #[error("the configuration has no usable gossip TLS client identity: {0}")]
    Identity(String),
    #[error("probe: {0}")]
    Probe(#[from] crate::probe::ProbeError),
    #[error("generating probe certificates: {0}")]
    Pki(#[from] crate::pki::PkiError),
}

/// One requirement and whether it held.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    pub name: &'static str,
    pub passed: bool,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateReport {
    pub policy_version: u32,
    pub checks: Vec<Check>,
}

impl GateReport {
    pub fn passed(&self) -> bool {
        !self.checks.is_empty() && self.checks.iter().all(|c| c.passed)
    }

    pub fn failures(&self) -> impl Iterator<Item = &Check> {
        self.checks.iter().filter(|c| !c.passed)
    }

    pub fn check(&self, name: &str) -> Option<&Check> {
        self.checks.iter().find(|c| c.name == name)
    }

    fn push(&mut self, name: &'static str, passed: bool, detail: impl Into<String>) {
        self.checks.push(Check {
            name,
            passed,
            detail: detail.into(),
        });
    }
}

impl fmt::Display for GateReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for c in &self.checks {
            let mark = if c.passed { "pass" } else { "FAIL" };
            writeln!(f, "[{mark}] {}: {}", c.name, c.detail)?;
        }
        Ok(())
    }
}

#[derive(Debug, Default, Deserialize)]
struct CorrosionConfig {
    gossip: Option<GossipSection>,
}

#[derive(Debug, Default, Deserialize)]
struct GossipSection {
    #[serde(alias = "addr")]
    bind_addr: Option<String>,
    external_addr: Option<String>,
    #[serde(default)]
    plaintext: bool,
    tls: Option<TlsSection>,
}

#[derive(Debug, Deserialize)]
struct TlsSection {
    cert_file: PathBuf,
    key_file: PathBuf,
    ca_file: Option<PathBuf>,
    #[serde(default)]
    insecure: bool,
    client: Option<ClientSection>,
    kx_groups: Option<Vec<String>>,
    signature_schemes: Option<Vec<String>>,
    session_resumption: Option<bool>,
    crl_file: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct ClientSection {
    cert_file: PathBuf,
    key_file: PathBuf,
}

/// Names compare the way the patched Corrosion compares them.
fn normalize(name: &str) -> String {
    name.trim()
        .chars()
        .filter(|c| !matches!(c, '-' | '_'))
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn same_names(configured: &[String], wanted: &[String]) -> bool {
    let mut a: Vec<String> = configured.iter().map(|n| normalize(n)).collect();
    let mut b: Vec<String> = wanted.iter().map(|n| normalize(n)).collect();
    a.sort();
    b.sort();
    a == b
}

/// A running gossip endpoint and how to reach it as an authorized peer.
#[derive(Clone, Debug)]
pub struct Endpoint {
    pub addr: SocketAddr,
    /// The name the server certificate must carry: Corrosion peers dial by IP address.
    pub server_name: String,
    /// Presented by the probe that must be accepted.
    pub client_identity: Identity,
    pub trust_roots: Vec<CertificateDer<'static>>,
}

pub struct Gate {
    policy: TransportPolicy,
    probe_timeout: Duration,
}

impl Gate {
    pub fn new(policy: TransportPolicy) -> Gate {
        Gate {
            policy,
            probe_timeout: Duration::from_secs(5),
        }
    }

    pub fn with_probe_timeout(mut self, timeout: Duration) -> Gate {
        self.probe_timeout = timeout;
        self
    }

    fn report(&self) -> GateReport {
        GateReport {
            policy_version: self.policy.version,
            checks: Vec::new(),
        }
    }

    /// Checks a Corrosion configuration; relative paths resolve against `base_dir`.
    pub fn check_config(
        &self,
        config_toml: &str,
        base_dir: &Path,
    ) -> Result<GateReport, GateError> {
        let config: CorrosionConfig = toml::from_str(config_toml)?;
        let mut report = self.report();
        let gossip = config.gossip.unwrap_or_default();
        report.push(
            "plaintext gossip is off",
            !gossip.plaintext,
            format!("gossip.plaintext = {}", gossip.plaintext),
        );
        let Some(tls) = gossip.tls else {
            report.push("gossip TLS is configured", false, "no [gossip.tls] section");
            return Ok(report);
        };
        report.push("gossip TLS is configured", true, "[gossip.tls] present");
        report.push(
            "server verification is on",
            !tls.insecure && tls.ca_file.is_some(),
            format!(
                "insecure = {}, ca_file {}",
                tls.insecure,
                if tls.ca_file.is_some() {
                    "set"
                } else {
                    "missing"
                }
            ),
        );
        report.push(
            "mutual authentication is required",
            tls.client.is_some(),
            if tls.client.is_some() {
                "[gossip.tls.client] present"
            } else {
                "no [gossip.tls.client]: peers need no client certificate"
            },
        );
        let wanted_groups = self.policy.corrosion_kx_groups();
        report.push(
            "key exchange is the policy's",
            tls.kx_groups
                .as_deref()
                .is_some_and(|g| same_names(g, &wanted_groups)),
            format!("kx_groups = {:?}, policy {wanted_groups:?}", tls.kx_groups),
        );
        let wanted_schemes = self.policy.corrosion_signature_schemes();
        report.push(
            "signature schemes are the policy's",
            tls.signature_schemes
                .as_deref()
                .is_some_and(|s| same_names(s, &wanted_schemes)),
            format!(
                "signature_schemes = {:?}, policy {wanted_schemes:?}",
                tls.signature_schemes
            ),
        );
        report.push(
            "session resumption is off",
            tls.session_resumption == Some(false),
            format!("session_resumption = {:?}", tls.session_resumption),
        );

        let resolve = |p: &Path| -> PathBuf {
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                base_dir.join(p)
            }
        };
        let Some(ca_file) = tls.ca_file.as_deref().map(resolve) else {
            return Ok(report);
        };
        let roots = match read_certs(&ca_file) {
            Ok(roots) if !roots.is_empty() => roots,
            Ok(_) => {
                report.push(
                    "CA certificate is the policy's",
                    false,
                    "ca_file has no certificates",
                );
                return Ok(report);
            }
            Err(e) => {
                report.push("CA certificate is the policy's", false, e.to_string());
                return Ok(report);
            }
        };
        for root in &roots {
            let (ok, detail) = self.algorithms_ok(root, true);
            report.push("CA certificate is the policy's", ok, detail);
        }

        let advertised = gossip
            .external_addr
            .or(gossip.bind_addr)
            .and_then(|a| a.parse::<SocketAddr>().ok())
            .map(|a| a.ip());
        self.check_leaf(
            &mut report,
            Leaf::Server(advertised),
            &resolve(&tls.cert_file),
            &resolve(&tls.key_file),
            &roots,
        );
        if let Some(client) = &tls.client {
            self.check_leaf(
                &mut report,
                Leaf::Client,
                &resolve(&client.cert_file),
                &resolve(&client.key_file),
                &roots,
            );
        }
        if let Some(crl_file) = tls.crl_file.as_deref().map(resolve) {
            let mut leaves = vec![(Leaf::Server(advertised), resolve(&tls.cert_file))];
            if let Some(client) = &tls.client {
                leaves.push((Leaf::Client, resolve(&client.cert_file)));
            }
            self.check_crls(&mut report, &crl_file, &roots, &leaves);
        }
        Ok(report)
    }

    /// The revocation lists parse, are current, are issued by the CA (so every peer's status is
    /// known) and do not revoke this node's own certificates.
    fn check_crls(
        &self,
        report: &mut GateReport,
        crl_file: &Path,
        roots: &[CertificateDer<'static>],
        leaves: &[(Leaf, PathBuf)],
    ) {
        const CURRENT: &str = "revocation list is current";
        const AUTHORITATIVE: &str = "revocation list is the CA's and spares this node";
        let crls = match read_crls(crl_file) {
            Ok(crls) if !crls.is_empty() => crls,
            Ok(_) => {
                report.push(CURRENT, false, "crl_file holds no revocation list");
                return;
            }
            Err(e) => {
                report.push(CURRENT, false, e);
                return;
            }
        };
        let now = x509_parser::time::ASN1Time::now();
        let mut stale = Vec::new();
        for crl in &crls {
            use x509_parser::prelude::FromDer as _;
            match x509_parser::revocation_list::CertificateRevocationList::from_der(crl) {
                Ok((_, parsed)) => match parsed.next_update() {
                    Some(next) if next <= now => stale.push(format!("expired at {next}")),
                    Some(_) => {}
                    None => stale.push("no nextUpdate".to_string()),
                },
                Err(e) => stale.push(e.to_string()),
            }
        }
        report.push(
            CURRENT,
            stale.is_empty(),
            if stale.is_empty() {
                format!("{} list(s), none expired", crls.len())
            } else {
                stale.join("; ")
            },
        );
        let mut problems = Vec::new();
        for (leaf, cert_path) in leaves {
            match read_certs(cert_path) {
                Ok(chain) if !chain.is_empty() => {
                    if let Err(e) = self.verify_chain(*leaf, &chain, roots, &crls) {
                        problems.push(e);
                    }
                }
                Ok(_) => problems.push(format!("{}: no certificates", cert_path.display())),
                Err(e) => problems.push(e),
            }
        }
        report.push(
            AUTHORITATIVE,
            problems.is_empty(),
            if problems.is_empty() {
                "this node's certificates verify against the lists".to_string()
            } else {
                problems.join("; ")
            },
        );
    }

    /// The certificate's key and signature algorithms belong to the policy.
    fn algorithms_ok(&self, der: &CertificateDer<'_>, want_ca: bool) -> (bool, String) {
        match inspect(der) {
            Ok(info) => {
                let ok = self.policy_algorithms(&info) && info.is_ca == want_ca;
                (ok, describe(&info))
            }
            Err(e) => (false, e.to_string()),
        }
    }

    fn policy_algorithms(&self, info: &CertificateInfo) -> bool {
        use crate::certinfo::{KeyAlgorithm as K, SignatureAlgorithm as S};
        self.policy.signature_schemes.iter().any(|scheme| {
            matches!(
                (*scheme, &info.key, &info.signature),
                (rustls::SignatureScheme::ML_DSA_44, K::MlDsa44, S::MlDsa44)
                    | (rustls::SignatureScheme::ML_DSA_65, K::MlDsa65, S::MlDsa65)
                    | (rustls::SignatureScheme::ML_DSA_87, K::MlDsa87, S::MlDsa87)
            )
        })
    }

    fn check_leaf(
        &self,
        report: &mut GateReport,
        leaf: Leaf,
        cert_file: &Path,
        key_file: &Path,
        roots: &[CertificateDer<'static>],
    ) {
        let (alg_check, chain_check, key_check) = match leaf {
            Leaf::Server(_) => (
                "server certificate is the policy's",
                "server certificate verifies for the advertised address",
                "server key matches its certificate",
            ),
            Leaf::Client => (
                "client certificate is the policy's",
                "client certificate verifies against the CA",
                "client key matches its certificate",
            ),
        };
        let chain = match read_certs(cert_file) {
            Ok(chain) if !chain.is_empty() => chain,
            Ok(_) => {
                report.push(alg_check, false, "no certificates in the file");
                return;
            }
            Err(e) => {
                report.push(alg_check, false, e.to_string());
                return;
            }
        };
        let (ok, detail) = self.algorithms_ok(&chain[0], false);
        report.push(alg_check, ok, detail);

        let chained = self.verify_chain(leaf, &chain, roots, &[]);
        report.push(
            chain_check,
            chained.is_ok(),
            chained
                .err()
                .unwrap_or_else(|| "verified with the policy's algorithms".into()),
        );

        let matched = PrivateKeyDer::from_pem_file(key_file)
            .map_err(|e| format!("{}: {e}", key_file.display()))
            .and_then(|key| match self.policy.provider() {
                Ok(provider) => {
                    CertifiedKey::from_der(chain.clone(), key, &provider).map_err(|e| e.to_string())
                }
                Err(e) => Err(e.to_string()),
            });
        report.push(
            key_check,
            matched.is_ok(),
            matched
                .err()
                .unwrap_or_else(|| "the key loads with the policy's provider and matches".into()),
        );
    }

    fn verify_chain(
        &self,
        leaf: Leaf,
        chain: &[CertificateDer<'static>],
        roots: &[CertificateDer<'static>],
        crls: &[CertificateRevocationListDer<'static>],
    ) -> Result<(), String> {
        let provider = self.policy.provider().map_err(|e| e.to_string())?;
        let store = Arc::new(root_store(roots).map_err(|e| e.to_string())?);
        let now = UnixTime::now();
        match leaf {
            Leaf::Server(ip) => {
                let ip = ip.ok_or("the configuration advertises no gossip address")?;
                let verifier = WebPkiServerVerifier::builder_with_provider(store, provider)
                    .with_crls(crls.to_vec())
                    .build()
                    .map_err(|e| e.to_string())?;
                verifier
                    .verify_server_cert(
                        &chain[0],
                        &chain[1..],
                        &ServerName::IpAddress(ip.into()),
                        &[],
                        now,
                    )
                    .map(|_| ())
                    .map_err(|e| format!("for {ip}: {e}"))
            }
            Leaf::Client => {
                let verifier = WebPkiClientVerifier::builder_with_provider(store, provider)
                    .with_crls(crls.to_vec())
                    .build()
                    .map_err(|e| e.to_string())?;
                verifier
                    .verify_client_cert(&chain[0], &chain[1..], now)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }
        }
    }

    /// Probes a running endpoint. Every check must pass; a probe that neither connects nor
    /// is refused in time fails its check.
    pub async fn verify_endpoint(&self, endpoint: &Endpoint) -> Result<GateReport, GateError> {
        let mut report = self.report();
        let approved = Offer::policy(
            &self.policy,
            Some(endpoint.client_identity.clone()),
            endpoint.trust_roots.clone(),
        );

        let accepted = self.run(endpoint, &approved).await?;
        let violations = self.policy.check(&accepted.negotiated);
        let n = &accepted.negotiated;
        report.push(
            "an authorized peer negotiates the policy",
            accepted.accepted() && violations.is_empty(),
            format!(
                "verdict {:?}; group {}; server signature {}; server certificate {}; tickets {}; violations {violations:?}",
                accepted.verdict,
                n.kx_group.map_or("none".into(), group_name),
                n.server_signature.map_or("none".into(), scheme_name),
                n.server_certificate.as_ref().map_or("none".into(), describe),
                n.tickets_issued,
            ),
        );

        let classical_kx = self
            .run(
                endpoint,
                &approved.clone().with_kx_groups(&CLASSICAL_KX_GROUPS),
            )
            .await?;
        report.push(
            "classical key exchange is refused",
            classical_kx.refused(),
            outcome(&classical_kx),
        );

        let classical_sig = self
            .run(
                endpoint,
                &approved
                    .clone()
                    .with_signature_schemes(&CLASSICAL_SIGNATURE_SCHEMES),
            )
            .await?;
        report.push(
            "classical authentication is refused",
            classical_sig.refused(),
            outcome(&classical_sig),
        );

        let anonymous = self
            .run(endpoint, &approved.clone().with_client_identity(None))
            .await?;
        report.push(
            "a peer without a client certificate is refused",
            anonymous.refused(),
            outcome(&anonymous),
        );

        let stranger_ca = CertificateAuthority::generate(
            "untrusted probe CA",
            KeyKind::MlDsa65,
            Validity::days(1),
        )?;
        let stranger =
            stranger_ca.issue_client("untrusted probe", KeyKind::MlDsa65, Validity::days(1))?;
        let untrusted = self
            .run(
                endpoint,
                &approved.clone().with_client_identity(Some(stranger)),
            )
            .await?;
        report.push(
            "a peer from an untrusted CA is refused",
            untrusted.refused(),
            outcome(&untrusted),
        );

        let classical_ca = CertificateAuthority::generate(
            "classical probe CA",
            KeyKind::EcdsaP256,
            Validity::days(1),
        )?;
        let classical_peer =
            classical_ca.issue_client("classical probe", KeyKind::EcdsaP256, Validity::days(1))?;
        let classical_cert = self
            .run(
                endpoint,
                &approved
                    .clone()
                    .with_client_identity(Some(classical_peer))
                    .insisting_on_client_certificate(),
            )
            .await?;
        report.push(
            "a peer with a classical certificate is refused",
            classical_cert.refused(),
            outcome(&classical_cert),
        );

        let mut classical_first: Vec<NamedGroup> = CLASSICAL_KX_GROUPS.to_vec();
        classical_first.extend(self.policy.kx_groups.iter().copied());
        let downgrade = self
            .run(endpoint, &approved.clone().with_kx_groups(&classical_first))
            .await?;
        let resisted = downgrade.refused()
            || (downgrade.accepted()
                && downgrade
                    .negotiated
                    .kx_group
                    .is_some_and(|g| self.policy.kx_groups.contains(&g)));
        report.push(
            "a classical-first offer cannot downgrade the key exchange",
            resisted,
            format!(
                "{}; group {}",
                outcome(&downgrade),
                downgrade
                    .negotiated
                    .kx_group
                    .map_or("none".into(), group_name)
            ),
        );
        Ok(report)
    }

    /// Both layers for the Corrosion instance configured by `config_path`, whose gossip
    /// endpoint must be running.
    pub async fn verify(&self, config_path: &Path) -> Result<GateReport, GateError> {
        let text = std::fs::read_to_string(config_path).map_err(|source| GateError::Read {
            path: config_path.display().to_string(),
            source,
        })?;
        let base = config_path.parent().unwrap_or(Path::new("."));
        let mut report = self.check_config(&text, base)?;
        if !report.passed() {
            return Ok(report);
        }
        let config: CorrosionConfig = toml::from_str(&text)?;
        let gossip = config.gossip.unwrap_or_default();
        let addr = gossip
            .external_addr
            .or(gossip.bind_addr)
            .and_then(|a| a.parse::<SocketAddr>().ok())
            .ok_or_else(|| GateError::Identity("no gossip address".into()))?;
        let tls = gossip
            .tls
            .ok_or_else(|| GateError::Identity("no [gossip.tls]".into()))?;
        let client = tls
            .client
            .ok_or_else(|| GateError::Identity("no [gossip.tls.client]".into()))?;
        let resolve = |p: &Path| {
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                base.join(p)
            }
        };
        let identity =
            Identity::from_files(&resolve(&client.cert_file), &resolve(&client.key_file))
                .map_err(|e| GateError::Identity(e.to_string()))?;
        let ca_file = tls
            .ca_file
            .ok_or_else(|| GateError::Identity("no ca_file".into()))?;
        let trust_roots =
            read_certs(&resolve(&ca_file)).map_err(|e| GateError::Identity(e.to_string()))?;
        let live = self
            .verify_endpoint(&Endpoint {
                addr,
                server_name: addr.ip().to_string(),
                client_identity: identity,
                trust_roots,
            })
            .await?;
        report.checks.extend(live.checks);
        Ok(report)
    }

    async fn run(&self, endpoint: &Endpoint, offer: &Offer) -> Result<ProbeReport, GateError> {
        Ok(probe(
            endpoint.addr,
            &endpoint.server_name,
            offer,
            self.probe_timeout,
        )
        .await?)
    }
}

#[derive(Clone, Copy)]
enum Leaf {
    /// With the address peers dial.
    Server(Option<IpAddr>),
    Client,
}

/// What a revocation list says, read only after its signature was verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrlContents {
    /// The signed `cRLNumber`: the only number to order lists by (a number claimed beside a
    /// list, in a database row or a peer's answer, is never trusted).
    pub number: u64,
    /// Revoked serials, lowercase hex without leading zero bytes.
    pub serials: std::collections::BTreeSet<String>,
    /// `nextUpdate`, Unix seconds.
    pub next_update: Option<i64>,
}

/// A PEM revocation list, verified: issued and signed by one of `roots` with the policy's
/// algorithms, carrying a CRL number.
pub fn verify_crl(
    policy: &TransportPolicy,
    roots: &[CertificateDer<'static>],
    crl_pem: &str,
) -> Result<CrlContents, String> {
    let der = CertificateRevocationListDer::from_pem_slice(crl_pem.as_bytes())
        .map_err(|e| format!("not a PEM revocation list: {e}"))?;
    verify_crl_der(policy, roots, der.as_ref())
}

/// [`verify_crl`] for DER.
pub fn verify_crl_der(
    policy: &TransportPolicy,
    roots: &[CertificateDer<'static>],
    der: &[u8],
) -> Result<CrlContents, String> {
    use x509_parser::prelude::FromDer as _;
    let (rest, crl) = x509_parser::revocation_list::CertificateRevocationList::from_der(der)
        .map_err(|e| format!("not a revocation list: {e}"))?;
    if !rest.is_empty() {
        return Err("trailing bytes after the revocation list".into());
    }
    let provider = policy.provider().map_err(|e| e.to_string())?;
    let tbs = crl.tbs_cert_list.as_ref();
    let signature = crl.signature_value.data.as_ref();
    let mut issued_by_a_root = false;
    let mut verified = false;
    for root in roots {
        let Ok((_, ca)) = x509_parser::certificate::X509Certificate::from_der(root) else {
            continue;
        };
        if ca.subject().as_raw() != crl.issuer().as_raw() {
            continue;
        }
        issued_by_a_root = true;
        let key = ca.public_key().subject_public_key.data.as_ref();
        if provider
            .signature_verification_algorithms
            .all
            .iter()
            .any(|alg| alg.verify_signature(key, tbs, signature).is_ok())
        {
            verified = true;
            break;
        }
    }
    if !issued_by_a_root {
        return Err("the revocation list is not issued by a trusted CA".into());
    }
    if !verified {
        return Err("the revocation list's signature does not verify".into());
    }
    let number = crl
        .crl_number()
        .ok_or("the revocation list carries no CRL number")?
        .to_u64_digits();
    let number = match number.as_slice() {
        [] => 0,
        [n] => *n,
        _ => return Err("the CRL number is too large".into()),
    };
    Ok(CrlContents {
        number,
        serials: crl
            .iter_revoked_certificates()
            .map(|r| hex::encode(r.user_certificate.to_bytes_be()))
            .collect(),
        next_update: crl.next_update().map(|t| t.timestamp()),
    })
}

/// Verifies a node certificate the way peers will: it chains to one of `roots` with the
/// policy's algorithms and is a client certificate; with a revocation list, the list must
/// parse, not have expired, be issued by the CA (so the status is known) and not revoke it.
pub fn verify_node_certificate(
    policy: &TransportPolicy,
    roots: &[CertificateDer<'static>],
    leaf: &CertificateDer<'static>,
    crl_pem: Option<&str>,
) -> Result<(), String> {
    use x509_parser::prelude::FromDer as _;
    let crls = match crl_pem {
        None => Vec::new(),
        Some(pem) => {
            let crls = CertificateRevocationListDer::pem_slice_iter(pem.as_bytes())
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| e.to_string())?;
            if crls.is_empty() {
                return Err("no revocation list".into());
            }
            let now = x509_parser::time::ASN1Time::now();
            for crl in &crls {
                let (_, parsed) =
                    x509_parser::revocation_list::CertificateRevocationList::from_der(crl)
                        .map_err(|e| e.to_string())?;
                if parsed.next_update().is_none_or(|next| next <= now) {
                    return Err("the revocation list has expired".into());
                }
            }
            crls
        }
    };
    let provider = policy.provider().map_err(|e| e.to_string())?;
    let store = Arc::new(root_store(roots).map_err(|e| e.to_string())?);
    WebPkiClientVerifier::builder_with_provider(store, provider)
        .with_crls(crls)
        .build()
        .map_err(|e| e.to_string())?
        .verify_client_cert(leaf, &[], UnixTime::now())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn read_crls(path: &Path) -> Result<Vec<CertificateRevocationListDer<'static>>, String> {
    CertificateRevocationListDer::pem_file_iter(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn read_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>, String> {
    CertificateDer::pem_file_iter(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|e| format!("{}: {e}", path.display()))
}

fn describe(info: &CertificateInfo) -> String {
    format!(
        "{} key {:?} signed {:?}{}",
        info.subject,
        info.key,
        info.signature,
        if info.ip_addresses.is_empty() {
            String::new()
        } else {
            format!(" for {:?}", info.ip_addresses)
        }
    )
}

fn outcome(report: &ProbeReport) -> String {
    format!("{:?}", report.verdict)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::tests::{mesh, serve};

    struct Files {
        dir: tempfile::TempDir,
    }

    impl Files {
        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }
    }

    /// A node's files: CA, server and client identities, all ML-DSA-65 unless overridden.
    fn files(server_kind: KeyKind, server_ip: &str) -> (Files, CertificateAuthority) {
        let files = Files {
            dir: tempfile::tempdir().unwrap(),
        };
        let ca =
            CertificateAuthority::generate("mesh", KeyKind::MlDsa65, Validity::days(1)).unwrap();
        ca.write_certificate(&files.path("ca.pem")).unwrap();
        ca.issue_server(
            "node-a",
            &[server_ip.parse().unwrap()],
            server_kind,
            Validity::days(1),
        )
        .unwrap()
        .write_files(&files.path("server.pem"), &files.path("server.key"))
        .unwrap();
        ca.issue_client("node-a", KeyKind::MlDsa65, Validity::days(1))
            .unwrap()
            .write_files(&files.path("client.pem"), &files.path("client.key"))
            .unwrap();
        (files, ca)
    }

    const APPROVED: &str = r#"
[db]
path = "/var/lib/corrosion/state.db"

[gossip]
addr = "127.0.0.1:8787"
external_addr = "127.0.0.1:8787"
plaintext = false

[gossip.tls]
cert_file = "server.pem"
key_file = "server.key"
ca_file = "ca.pem"
kx_groups = ["X25519MLKEM768"]
signature_schemes = ["ML-DSA-65"]
session_resumption = false

[gossip.tls.client]
cert_file = "client.pem"
key_file = "client.key"
"#;

    fn gate() -> Gate {
        Gate::new(TransportPolicy::approved())
    }

    fn failed(report: &GateReport) -> Vec<&'static str> {
        report.failures().map(|c| c.name).collect()
    }

    #[test]
    fn approved_configuration_passes() {
        let (files, _) = files(KeyKind::MlDsa65, "127.0.0.1");
        let report = gate().check_config(APPROVED, files.dir.path()).unwrap();
        assert!(report.passed(), "{report}");
    }

    #[test]
    fn weakened_configurations_fail_the_right_check() {
        let (files, _) = files(KeyKind::MlDsa65, "127.0.0.1");
        let cases: [(&str, &str, &str); 8] = [
            (
                "plaintext = false",
                "plaintext = true",
                "plaintext gossip is off",
            ),
            (
                "ca_file = \"ca.pem\"\n",
                "ca_file = \"ca.pem\"\ninsecure = true\n",
                "server verification is on",
            ),
            (
                "[gossip.tls.client]\ncert_file = \"client.pem\"\nkey_file = \"client.key\"\n",
                "",
                "mutual authentication is required",
            ),
            (
                "kx_groups = [\"X25519MLKEM768\"]\n",
                "",
                "key exchange is the policy's",
            ),
            (
                "kx_groups = [\"X25519MLKEM768\"]",
                "kx_groups = [\"X25519MLKEM768\", \"x25519\"]",
                "key exchange is the policy's",
            ),
            (
                "signature_schemes = [\"ML-DSA-65\"]",
                "signature_schemes = [\"ML-DSA-65\", \"ecdsa_secp384r1_sha384\"]",
                "signature schemes are the policy's",
            ),
            (
                "session_resumption = false\n",
                "",
                "session resumption is off",
            ),
            (
                "external_addr = \"127.0.0.1:8787\"",
                "external_addr = \"10.0.0.9:8787\"",
                "server certificate verifies for the advertised address",
            ),
        ];
        for (from, to, check) in cases {
            assert!(APPROVED.contains(from), "{from}");
            let config = APPROVED.replacen(from, to, 1);
            let report = gate().check_config(&config, files.dir.path()).unwrap();
            assert!(failed(&report).contains(&check), "{check}: {report}");
        }
    }

    #[test]
    fn revocation_lists_must_be_the_cas_current_and_spare_this_node() {
        use crate::certinfo::inspect;
        let (files, ca) = files(KeyKind::MlDsa65, "127.0.0.1");
        let with_crl = APPROVED.replacen(
            "session_resumption = false\n",
            "session_resumption = false\ncrl_file = \"crl.pem\"\n",
            1,
        );
        let check = |crl: &str| {
            std::fs::write(files.path("crl.pem"), crl).unwrap();
            gate().check_config(&with_crl, files.dir.path()).unwrap()
        };
        // Another node's revocation leaves this node's configuration valid.
        let other = ca
            .issue_client("node-z", KeyKind::MlDsa65, Validity::days(1))
            .unwrap();
        let other_serial = inspect(&other.chain()[0]).unwrap().serial;
        let report = check(&ca.crl(2, &[other_serial], Validity::days(1)).unwrap());
        assert!(report.passed(), "{report}");

        // A list revoking this node's own client certificate refuses activation.
        let own =
            Identity::from_files(&files.path("client.pem"), &files.path("client.key")).unwrap();
        let own_serial = inspect(&own.chain()[0]).unwrap().serial;
        let report = check(&ca.crl(3, &[own_serial], Validity::days(1)).unwrap());
        assert!(
            failed(&report).contains(&"revocation list is the CA's and spares this node"),
            "{report}"
        );

        // A list from another CA, an expired list and an unreadable file fail.
        let stranger =
            CertificateAuthority::generate("other", KeyKind::MlDsa65, Validity::days(1)).unwrap();
        let report = check(&stranger.crl(1, &[], Validity::days(1)).unwrap());
        assert!(
            failed(&report).contains(&"revocation list is the CA's and spares this node"),
            "{report}"
        );
        let past = Validity {
            not_before: time::OffsetDateTime::now_utc() - time::Duration::days(3),
            not_after: time::OffsetDateTime::now_utc() - time::Duration::days(1),
        };
        let report = check(&ca.crl(4, &[], past).unwrap());
        assert!(
            failed(&report).contains(&"revocation list is current"),
            "{report}"
        );
        let report = check("not a crl");
        assert!(
            failed(&report).contains(&"revocation list is current"),
            "{report}"
        );
    }

    #[test]
    fn verify_crl_checks_issuer_and_signature_and_reads_the_signed_number() {
        let policy = TransportPolicy::approved();
        let ca =
            CertificateAuthority::generate("mesh", KeyKind::MlDsa65, Validity::days(1)).unwrap();
        let other =
            CertificateAuthority::generate("other", KeyKind::MlDsa65, Validity::days(1)).unwrap();
        let pem = ca
            .crl(7, &[vec![0x4f, 0x01], vec![0x50, 0x02]], Validity::days(1))
            .unwrap();
        let contents = verify_crl(&policy, &[ca.certificate()], &pem).unwrap();
        assert_eq!(contents.number, 7);
        assert_eq!(
            contents.serials,
            ["4f01".to_string(), "5002".to_string()]
                .into_iter()
                .collect()
        );
        assert!(contents.next_update.is_some());
        // Another CA's list, a tampered list, and garbage are refused.
        let foreign = other.crl(9, &[], Validity::days(1)).unwrap();
        assert!(verify_crl(&policy, &[ca.certificate()], &foreign).is_err());
        let mut der = CertificateRevocationListDer::from_pem_slice(pem.as_bytes())
            .unwrap()
            .as_ref()
            .to_vec();
        // Flip a bit inside the signed revoked-certificates list.
        let at = der.windows(2).position(|w| w == [0x4f, 0x01]).unwrap();
        der[at + 1] ^= 0x01;
        assert!(verify_crl_der(&policy, &[ca.certificate()], &der).is_err());
        assert!(verify_crl(&policy, &[ca.certificate()], "nope").is_err());
        // With several trusted CAs, the issuing one is found.
        verify_crl(&policy, &[other.certificate(), ca.certificate()], &pem).unwrap();
    }

    #[test]
    fn classical_or_mismatched_material_fails() {
        let (files, ca) = files(KeyKind::EcdsaP256, "127.0.0.1");
        let report = gate().check_config(APPROVED, files.dir.path()).unwrap();
        assert!(
            failed(&report).contains(&"server certificate is the policy's"),
            "{report}"
        );

        // A client key that belongs to another certificate.
        ca.issue_client("other", KeyKind::MlDsa65, Validity::days(1))
            .unwrap()
            .write_files(&files.path("other.pem"), &files.path("client.key"))
            .unwrap();
        let report = gate().check_config(APPROVED, files.dir.path()).unwrap();
        assert!(
            failed(&report).contains(&"client key matches its certificate"),
            "{report}"
        );
    }

    #[test]
    fn missing_tls_fails() {
        let report = gate()
            .check_config(
                "[gossip]\naddr = \"127.0.0.1:8787\"\nplaintext = true\n",
                Path::new("."),
            )
            .unwrap();
        assert!(!report.passed());
        assert_eq!(
            failed(&report),
            ["plaintext gossip is off", "gossip TLS is configured"]
        );
    }

    #[tokio::test]
    async fn live_policy_endpoint_passes_and_an_unrestricted_one_fails() {
        let mesh = mesh();
        let policy = TransportPolicy::approved();
        let server = serve(
            policy
                .server_config(&mesh.server, &[mesh.ca.certificate()])
                .unwrap(),
        );
        let endpoint = Endpoint {
            addr: server.addr,
            server_name: "127.0.0.1".into(),
            client_identity: mesh.client.clone(),
            trust_roots: vec![mesh.ca.certificate()],
        };
        let report = gate().verify_endpoint(&endpoint).await.unwrap();
        assert!(report.passed(), "{report}");

        // rustls defaults: classical groups accepted, tickets issued.
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let verifier = WebPkiClientVerifier::builder_with_provider(
            Arc::new(root_store(&[mesh.ca.certificate()]).unwrap()),
            provider.clone(),
        )
        .build()
        .unwrap();
        let tls = rustls::ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(mesh.server.chain().to_vec(), mesh.server.key())
            .unwrap();
        let weak = serve(quinn::ServerConfig::with_crypto(Arc::new(
            quinn::crypto::rustls::QuicServerConfig::try_from(tls).unwrap(),
        )));
        let report = gate()
            .verify_endpoint(&Endpoint {
                addr: weak.addr,
                ..endpoint
            })
            .await
            .unwrap();
        assert_eq!(
            failed(&report),
            [
                "an authorized peer negotiates the policy",
                "classical key exchange is refused",
                "a classical-first offer cannot downgrade the key exchange",
            ],
            "{report}"
        );
    }
}
