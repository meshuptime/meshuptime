//! The `CorrosionManager`: application-owned operations on the local Corrosion agent, built only
//! on what Corrosion v1.0.0 supports. Configuration is a file Corrosion reads at startup (no
//! reload of addresses, bootstrap or TLS), so changes are applied atomically, verified, and
//! made effective by a controlled restart. Health comes from the HTTP API, membership from the
//! admin socket. Nothing here touches the database files, and nothing here deletes data.

use crate::admin::{self, AdminError, Member};
use crate::state::write_atomic;
use corrosion_client::{ClientConfig, CorrosionClient, HealthReport};
use meshuptime_pqtls::gate::{Endpoint, Gate, GateReport};
use meshuptime_pqtls::policy::TransportPolicy;
use secrecy::SecretString;
use sha2::{Digest as _, Sha256};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// macOS limits Unix socket paths to 104 bytes; stay under it with room to spare.
const MAX_SOCKET_PATH: usize = 100;

#[derive(Debug, thiserror::Error)]
pub enum ManagerError {
    #[error("the Corrosion configuration fails the transport policy:\n{0}")]
    Policy(GateReport),
    #[error("{0}")]
    Io(String),
    #[error("corrosion API: {0}")]
    Api(String),
    #[error(transparent)]
    Admin(#[from] AdminError),
    #[error("gate: {0}")]
    Gate(String),
}

/// Where a managed agent's files live, under `data_dir/corrosion/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorrosionFiles {
    dir: PathBuf,
    admin_socket: PathBuf,
}

impl CorrosionFiles {
    pub fn new(data_dir: &Path) -> CorrosionFiles {
        let dir = data_dir.join("corrosion");
        let mut admin_socket = dir.join("admin.sock");
        if admin_socket.as_os_str().len() > MAX_SOCKET_PATH {
            // A short private directory named after this data directory.
            let tag = hex::encode(&Sha256::digest(dir.to_string_lossy().as_bytes())[..6]);
            admin_socket = std::env::temp_dir()
                .join(format!("mu-{tag}"))
                .join("admin.sock");
            if admin_socket.as_os_str().len() > MAX_SOCKET_PATH {
                admin_socket = PathBuf::from(format!("/tmp/mu-{tag}/admin.sock"));
            }
        }
        CorrosionFiles { dir, admin_socket }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn config(&self) -> PathBuf {
        self.dir.join("config.toml")
    }

    /// The last configuration that was verified healthy.
    pub fn last_good(&self) -> PathBuf {
        self.dir.join("config.last-good.toml")
    }

    pub fn pidfile(&self) -> PathBuf {
        self.dir.join("corrosion.pid")
    }

    pub fn log(&self) -> PathBuf {
        self.dir.join("corrosion.log")
    }

    pub fn db(&self) -> PathBuf {
        self.dir.join("db").join("state.db")
    }

    pub fn api_token(&self) -> PathBuf {
        self.dir.join("api.token")
    }

    pub fn admin_socket(&self) -> &Path {
        &self.admin_socket
    }
}

/// Gossip TLS for the managed agent, under the transport policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CorrosionTls {
    pub cert: PathBuf,
    pub key: PathBuf,
    pub ca: PathBuf,
    pub crl: Option<PathBuf>,
    pub kx_groups: Vec<String>,
    pub signature_schemes: Vec<String>,
}

impl CorrosionTls {
    pub fn for_policy(
        policy: &TransportPolicy,
        cert: PathBuf,
        key: PathBuf,
        ca: PathBuf,
        crl: Option<PathBuf>,
    ) -> CorrosionTls {
        CorrosionTls {
            cert,
            key,
            ca,
            crl,
            kx_groups: policy.corrosion_kx_groups(),
            signature_schemes: policy.corrosion_signature_schemes(),
        }
    }
}

/// Everything the managed agent's configuration says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Desired {
    pub schema_dir: PathBuf,
    pub gossip_bind: SocketAddr,
    pub gossip_advertise: SocketAddr,
    /// `ip:port` or `host:port` entries; Corrosion re-resolves them on every announce.
    pub bootstrap: Vec<String>,
    pub tls: CorrosionTls,
    /// Loopback only: the API is for this node's application.
    pub api_addr: SocketAddr,
    pub api_token: String,
    /// A fingerprint of the credential files (CA, certificate, key, revocation list), written
    /// into the file as a comment so its hash changes whenever they do: an agent is only ever
    /// adopted if it started with exactly the credentials in place now.
    pub credentials: String,
}

/// The credentials fingerprint a rendered configuration records (see [`Desired::credentials`]).
pub fn recorded_credentials(config: &str) -> Option<String> {
    config
        .lines()
        .find_map(|l| l.strip_prefix("# credentials "))
        .map(str::to_string)
}

/// The agent's configuration file for `desired`.
pub fn render(files: &CorrosionFiles, desired: &Desired) -> String {
    use toml::{Table, Value};
    let path = |p: &Path| Value::String(p.to_string_lossy().into_owned());
    let strings =
        |items: &[String]| Value::Array(items.iter().cloned().map(Value::String).collect());
    let mut db = Table::new();
    db.insert("path".into(), path(&files.db()));
    db.insert(
        "schema_paths".into(),
        Value::Array(vec![path(&desired.schema_dir)]),
    );

    let mut tls = Table::new();
    tls.insert("cert_file".into(), path(&desired.tls.cert));
    tls.insert("key_file".into(), path(&desired.tls.key));
    tls.insert("ca_file".into(), path(&desired.tls.ca));
    tls.insert("kx_groups".into(), strings(&desired.tls.kx_groups));
    tls.insert(
        "signature_schemes".into(),
        strings(&desired.tls.signature_schemes),
    );
    tls.insert("session_resumption".into(), Value::Boolean(false));
    if let Some(crl) = &desired.tls.crl {
        tls.insert("crl_file".into(), path(crl));
    }
    let mut client = Table::new();
    client.insert("cert_file".into(), path(&desired.tls.cert));
    client.insert("key_file".into(), path(&desired.tls.key));
    tls.insert("client".into(), Value::Table(client));

    let mut gossip = Table::new();
    gossip.insert(
        "addr".into(),
        Value::String(desired.gossip_bind.to_string()),
    );
    gossip.insert(
        "external_addr".into(),
        Value::String(desired.gossip_advertise.to_string()),
    );
    gossip.insert("bootstrap".into(), strings(&desired.bootstrap));
    gossip.insert("plaintext".into(), Value::Boolean(false));
    gossip.insert("tls".into(), Value::Table(tls));

    let mut authz = Table::new();
    authz.insert(
        "bearer-token".into(),
        Value::String(desired.api_token.clone()),
    );
    let mut api = Table::new();
    api.insert("addr".into(), Value::String(desired.api_addr.to_string()));
    api.insert("authz".into(), Value::Table(authz));

    let mut admin = Table::new();
    admin.insert("path".into(), path(files.admin_socket()));
    let mut log = Table::new();
    log.insert("colors".into(), Value::Boolean(false));

    let mut root = Table::new();
    root.insert("db".into(), Value::Table(db));
    root.insert("gossip".into(), Value::Table(gossip));
    root.insert("api".into(), Value::Table(api));
    root.insert("admin".into(), Value::Table(admin));
    root.insert("log".into(), Value::Table(log));
    format!(
        "# Generated by meshuptime: edit the meshuptime configuration instead.\n# credentials {}\n{}",
        desired.credentials,
        toml::to_string(&root).unwrap_or_default()
    )
}

pub fn config_sha256(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// The result of applying a configuration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Applied {
    /// The file on disk changed (so the agent needs a restart to use it).
    pub changed: bool,
}

pub struct CorrosionManager {
    files: CorrosionFiles,
    gate: Gate,
    client: CorrosionClient,
    admin_timeout: Duration,
}

fn io(path: &Path, e: impl std::fmt::Display) -> ManagerError {
    ManagerError::Io(format!("{}: {e}", path.display()))
}

impl CorrosionManager {
    pub fn new(
        files: CorrosionFiles,
        policy: TransportPolicy,
        api_addr: SocketAddr,
        api_token: &str,
    ) -> Result<CorrosionManager, ManagerError> {
        let url = url::Url::parse(&format!("http://{api_addr}"))
            .map_err(|e| ManagerError::Api(e.to_string()))?;
        let mut config = ClientConfig::new(url);
        config.bearer_token = Some(SecretString::from(api_token.to_string()));
        config.connect_timeout = Duration::from_secs(2);
        config.query_timeout = Duration::from_secs(5);
        let client = CorrosionClient::new(config).map_err(|e| ManagerError::Api(e.to_string()))?;
        Ok(CorrosionManager {
            files,
            gate: Gate::new(policy).with_probe_timeout(Duration::from_secs(5)),
            client,
            admin_timeout: Duration::from_secs(5),
        })
    }

    pub fn files(&self) -> &CorrosionFiles {
        &self.files
    }

    /// Refuses a configuration that cannot satisfy the transport policy.
    pub fn validate(&self, text: &str) -> Result<GateReport, ManagerError> {
        let report = self
            .gate
            .check_config(text, &self.files.dir)
            .map_err(|e| ManagerError::Gate(e.to_string()))?;
        if report.passed() {
            Ok(report)
        } else {
            Err(ManagerError::Policy(report))
        }
    }

    /// The configuration on disk.
    pub fn current(&self) -> Option<String> {
        std::fs::read_to_string(self.files.config()).ok()
    }

    /// Validates `text` and writes it atomically when it differs from the file on disk.
    pub fn apply(&self, text: &str) -> Result<Applied, ManagerError> {
        self.validate(text)?;
        if self.current().as_deref() == Some(text) {
            return Ok(Applied { changed: false });
        }
        let path = self.files.config();
        write_atomic(&path, text.as_bytes(), 0o600).map_err(|e| io(&path, e))?;
        Ok(Applied { changed: true })
    }

    /// Records the configuration on disk as the last one verified healthy.
    pub fn promote(&self) -> Result<(), ManagerError> {
        let text = self
            .current()
            .ok_or_else(|| ManagerError::Io("no configuration to promote".into()))?;
        let path = self.files.last_good();
        write_atomic(&path, text.as_bytes(), 0o600).map_err(|e| io(&path, e))
    }

    pub fn last_good(&self) -> Option<String> {
        std::fs::read_to_string(self.files.last_good()).ok()
    }

    /// Puts the last verified configuration back. `false` when there is none, or it is
    /// already in place.
    pub fn restore_last_good(&self) -> Result<bool, ManagerError> {
        match self.last_good() {
            Some(text) if self.current().as_deref() != Some(text.as_str()) => {
                let path = self.files.config();
                write_atomic(&path, text.as_bytes(), 0o600).map_err(|e| io(&path, e))?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Corrosion's health signal (`/v1/health`, never failing on idleness).
    pub async fn health(&self) -> Result<HealthReport, ManagerError> {
        self.client
            .health()
            .await
            .map_err(|e| ManagerError::Api(e.to_string()))
    }

    /// The SWIM members the agent knows (admin socket).
    pub async fn members(&self) -> Result<Vec<Member>, ManagerError> {
        Ok(admin::members(self.files.admin_socket(), self.admin_timeout).await?)
    }

    /// Asks the agent to rejoin the cluster with a renewed SWIM identity.
    pub async fn rejoin(&self) -> Result<(), ManagerError> {
        Ok(admin::rejoin(self.files.admin_socket(), self.admin_timeout).await?)
    }

    /// Probes the running gossip endpoint: an authorized peer must negotiate the policy and
    /// everything weaker must be refused. Only this is evidence; the file is not.
    pub async fn verify_endpoint(&self, endpoint: &Endpoint) -> Result<GateReport, ManagerError> {
        let report = self
            .gate
            .verify_endpoint(endpoint)
            .await
            .map_err(|e| ManagerError::Gate(e.to_string()))?;
        if report.passed() {
            Ok(report)
        } else {
            Err(ManagerError::Policy(report))
        }
    }
}

/// Whether two configurations differ only in their bootstrap lists (and comments).
pub fn only_bootstrap_differs(a: &str, b: &str) -> bool {
    let strip = |text: &str| -> Option<toml::Table> {
        let mut table: toml::Table = text.parse().ok()?;
        if let Some(toml::Value::Table(gossip)) = table.get_mut("gossip") {
            gossip.remove("bootstrap");
        }
        Some(table)
    };
    match (strip(a), strip(b)) {
        (Some(x), Some(y)) => x == y,
        _ => false,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use meshuptime_pqtls::pki::{CertificateAuthority, KeyKind, Validity};

    /// CA, node certificate and key written under `dir`, for 127.0.0.1.
    pub(crate) fn tls_files(dir: &Path, ca: &CertificateAuthority) -> CorrosionTls {
        let policy = TransportPolicy::approved();
        let tls = dir.join("tls");
        std::fs::create_dir_all(&tls).unwrap();
        ca.write_certificate(&tls.join("ca.pem")).unwrap();
        // One certificate with both usages, as orchestration issues.
        let key = meshuptime_pqtls::pki::NodeKey::generate().unwrap();
        let issued = ca
            .issue_node(
                key.spki_der(),
                &meshuptime_pqtls::pki::EndEntitySpec {
                    common_name: "node".into(),
                    ips: vec!["127.0.0.1".parse().unwrap()],
                    dns_names: vec![],
                    uris: vec![],
                    server_auth: true,
                    client_auth: true,
                },
                Validity::days(1),
            )
            .unwrap();
        std::fs::write(tls.join("node.pem"), &issued.pem).unwrap();
        std::fs::write(tls.join("node.key"), key.key_pem()).unwrap();
        CorrosionTls::for_policy(
            &policy,
            tls.join("node.pem"),
            tls.join("node.key"),
            tls.join("ca.pem"),
            None,
        )
    }

    fn desired(tls: CorrosionTls) -> Desired {
        Desired {
            schema_dir: PathBuf::from("/schemas"),
            gossip_bind: "127.0.0.1:8787".parse().unwrap(),
            gossip_advertise: "127.0.0.1:8787".parse().unwrap(),
            bootstrap: vec!["127.0.0.1:8788".into()],
            tls,
            api_addr: "127.0.0.1:8080".parse().unwrap(),
            api_token: "token-with-\"quotes\"".into(),
            credentials: "fp1".into(),
        }
    }

    #[test]
    fn render_then_validate_accepts_only_the_policy() {
        let dir = tempfile::tempdir().unwrap();
        let ca =
            CertificateAuthority::generate("mesh", KeyKind::MlDsa65, Validity::days(1)).unwrap();
        let files = CorrosionFiles::new(dir.path());
        let manager = CorrosionManager::new(
            files.clone(),
            TransportPolicy::approved(),
            "127.0.0.1:8080".parse().unwrap(),
            "t",
        )
        .unwrap();
        let text = render(&files, &desired(tls_files(dir.path(), &ca)));
        // Values are quoted properly, whatever they contain.
        let parsed: toml::Table = text.parse().unwrap();
        assert_eq!(
            parsed["api"]["authz"]["bearer-token"].as_str(),
            Some("token-with-\"quotes\"")
        );
        manager.validate(&text).unwrap();
        assert_eq!(recorded_credentials(&text).as_deref(), Some("fp1"));
        // A classical node certificate is refused before anything starts.
        let classical = ca
            .issue_server(
                "node",
                &["127.0.0.1".parse().unwrap()],
                KeyKind::EcdsaP256,
                Validity::days(1),
            )
            .unwrap();
        classical
            .write_files(
                &dir.path().join("tls/node.pem"),
                &dir.path().join("tls/node.key"),
            )
            .unwrap();
        assert!(matches!(
            manager.validate(&text),
            Err(ManagerError::Policy(_))
        ));
    }

    #[test]
    fn apply_is_atomic_idempotent_and_keeps_last_good() {
        let dir = tempfile::tempdir().unwrap();
        let ca =
            CertificateAuthority::generate("mesh", KeyKind::MlDsa65, Validity::days(1)).unwrap();
        let files = CorrosionFiles::new(dir.path());
        let manager = CorrosionManager::new(
            files.clone(),
            TransportPolicy::approved(),
            "127.0.0.1:8080".parse().unwrap(),
            "t",
        )
        .unwrap();
        let mut want = desired(tls_files(dir.path(), &ca));
        let first = render(&files, &want);
        assert_eq!(manager.apply(&first).unwrap(), Applied { changed: true });
        assert_eq!(manager.apply(&first).unwrap(), Applied { changed: false });
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(files.config())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        manager.promote().unwrap();
        want.bootstrap = vec!["127.0.0.1:9999".into()];
        let second = render(&files, &want);
        assert!(manager.apply(&second).unwrap().changed);
        assert_eq!(manager.current().as_deref(), Some(second.as_str()));
        // Back to the verified one.
        assert!(manager.restore_last_good().unwrap());
        assert_eq!(manager.current().as_deref(), Some(first.as_str()));
        assert!(!manager.restore_last_good().unwrap());
        // An invalid configuration is never written.
        let mut broken = want.clone();
        broken.tls.kx_groups = vec!["x25519".into()];
        assert!(manager.apply(&render(&files, &broken)).is_err());
        assert_eq!(manager.current().as_deref(), Some(first.as_str()));
    }

    #[test]
    fn long_data_directories_get_a_short_admin_socket() {
        let long = PathBuf::from("/").join("x".repeat(120));
        let files = CorrosionFiles::new(&long);
        assert!(files.admin_socket().as_os_str().len() <= MAX_SOCKET_PATH);
        assert_eq!(files, CorrosionFiles::new(&long), "stable across restarts");
        let short = CorrosionFiles::new(Path::new("/var/lib/m"));
        assert_eq!(
            short.admin_socket(),
            Path::new("/var/lib/m/corrosion/admin.sock")
        );
    }
}
