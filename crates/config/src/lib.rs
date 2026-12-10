//! Typed configuration: defaults, then an optional TOML file, then `MESHUPTIME__*`
//! environment variables (`MESHUPTIME__HTTP__LISTEN` → `http.listen`). Unknown keys are
//! errors so typos never silently fall back to defaults.

mod secret;

pub use secret::read_secret_file;

use meshuptime_domain::ids::NodeId;
use meshuptime_domain::node::{GeoPoint, NodeRegistration, NodeRole, validate_registration};
use meshuptime_domain::time::TimestampMs;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("loading configuration: {0}")]
    Load(String),
    #[error("invalid configuration: {0}")]
    Invalid(String),
    #[error("secret file {path}: {reason}")]
    Secret { path: String, reason: String },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    pub node: NodeConfig,
    pub http: HttpConfig,
    pub metrics: MetricsConfig,
    pub corrosion: CorrosionConfig,
    pub auth: AuthConfig,
    pub mesh: MeshConfig,
    pub log: LogConfig,
    pub api: ApiConfig,
    /// Unified mesh orchestration: when present (and this node has initialized or joined a
    /// mesh), the server runs and manages its own Corrosion agent.
    pub orchestration: Option<OrchestrationConfig>,
    /// The monitoring engine (runs on nodes with the `worker` role).
    pub monitoring: MonitoringConfig,
    /// Automatic incidents (ADR-0019): every node evaluates health, whatever its roles.
    pub incidents: IncidentsConfig,
    /// Notification delivery from this node (ADR-0019).
    pub notifications: NotificationsConfig,
    /// Live event streams (`GET /api/v1/events`, ADR-0020) served by this node.
    pub streams: StreamsConfig,
    /// Public status pages (design D24): this node's public listener, its theme and limits.
    pub status_pages: StatusPagesConfig,
}

/// Default hosts a node may list (`status_pages.hosts`).
pub const MAX_STATUS_HOSTS: usize = 20;

/// Public status pages served by this node (design D24). Every node keeps the status catalog
/// and board, and builds the theme (validated at startup even when `enabled` is off, because
/// the admin API's HTML preview uses it); only a node with `enabled` opens the public listener.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StatusPagesConfig {
    /// This node serves the public listener (off by default: an upgrade opens no new port).
    pub enabled: bool,
    /// The public listener; must differ from `http.listen` and `metrics.listen`.
    pub listen: SocketAddr,
    /// Default hosts, where pages are served at `/{slug}` (at most 20). Empty: any host that
    /// is not a page's domain. Normalized at load like a `Host` header: lowercase, without a
    /// port or a trailing dot. `localhost` and single labels are allowed.
    pub hosts: Vec<String>,
    /// The slug served at `/` on default hosts; empty: `/` is a 404.
    pub default_page: String,
    /// The origin of default-host links (`https://status.example.com`): the admin API's
    /// `urls.default`, and the absolute links of feeds served on a default host; empty:
    /// unknown (feeds then link to the request's own scheme and host).
    pub public_url: String,
    /// Proxies (CIDRs) whose `X-Forwarded-For` is honoured on the public listener (separate
    /// from `http.trusted_proxies`). Empty: the socket peer is the client.
    pub trusted_proxies: Vec<ipnet::IpNet>,
    /// A theme override directory (`templates/`, `assets/`), validated at startup; unset or
    /// empty: the embedded theme only.
    pub theme_dir: Option<PathBuf>,
    /// Requests in flight at once (1 – 10000); one more is shed with 503 `overloaded`.
    pub max_concurrency: u32,
    /// A request taking longer is answered 503 `timeout` (1000 – 60000 ms).
    pub request_timeout_ms: u64,
    /// `max-age` of pages, `summary.json` and incident pages (10 – 300 s).
    pub max_age_secs: u32,
    /// `max-age` of the RSS and Atom feeds (10 – 3600 s).
    pub feed_max_age_secs: u32,
    /// `stale-while-revalidate` (0 – 3600 s).
    pub stale_while_revalidate_secs: u32,
    /// `stale-if-error` (0 – 86400 s).
    pub stale_if_error_secs: u32,
    /// Per client address (an IPv4 address or an IPv6 /64): pages, `summary.json`, feeds,
    /// incident pages and assets.
    pub rate_limit: RateLimitConfig,
    /// Per client address, separately: the domain check
    /// (`GET /api/v1/public/domains/check`, asked by a proxy before it gets a certificate).
    pub domain_check: DomainCheckConfig,
    pub live: PublicLiveConfig,
}

impl Default for StatusPagesConfig {
    fn default() -> Self {
        StatusPagesConfig {
            enabled: false,
            listen: SocketAddr::from(([0, 0, 0, 0], 8081)),
            hosts: Vec::new(),
            default_page: String::new(),
            public_url: String::new(),
            trusted_proxies: Vec::new(),
            theme_dir: None,
            max_concurrency: 256,
            request_timeout_ms: 10_000,
            max_age_secs: 30,
            feed_max_age_secs: 60,
            stale_while_revalidate_secs: 60,
            stale_if_error_secs: 600,
            rate_limit: RateLimitConfig::default(),
            domain_check: DomainCheckConfig::default(),
            live: PublicLiveConfig::default(),
        }
    }
}

/// The domain check's token bucket per client address: a table of its own, so a field left
/// out keeps this table's default rather than the pages' limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct DomainCheckConfig {
    /// Requests a minute, refilled continuously (1 – 100000).
    pub per_minute: u32,
    /// Requests at once from a full bucket (1 – 10000).
    pub burst: u32,
}

/// Status-page EventSource limits. These streams don't consume admin stream slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct PublicLiveConfig {
    pub enabled: bool,
    pub max_streams: u32,
    pub per_address: u32,
    pub lifetime_secs: u32,
    pub keepalive_secs: u32,
}

impl Default for PublicLiveConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            max_streams: 2000,
            per_address: 20,
            lifetime_secs: 1800,
            keepalive_secs: 25,
        }
    }
}

impl Default for DomainCheckConfig {
    fn default() -> Self {
        DomainCheckConfig {
            per_minute: 120,
            burst: 60,
        }
    }
}

/// A token bucket. The listener decides whether the key is an address or an authenticated principal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct RateLimitConfig {
    /// Requests a minute, refilled continuously (1 – 100000).
    pub per_minute: u32,
    /// Requests at once from a full bucket (1 – 10000).
    pub burst: u32,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        RateLimitConfig {
            per_minute: 600,
            burst: 200,
        }
    }
}

impl RateLimitConfig {
    fn validate(&self, key: &str) -> Result<(), String> {
        if !(1..=100_000).contains(&self.per_minute) {
            return Err(format!("{key}.per_minute must be 1-100000"));
        }
        if !(1..=10_000).contains(&self.burst) {
            return Err(format!("{key}.burst must be 1-10000"));
        }
        Ok(())
    }
}

/// A configured host after normalization: ASCII letters, digits and hyphens in dot-separated
/// labels of 1-63 characters, at most 253 in all (single labels such as `localhost`, and IPv4
/// addresses, are names here).
fn host_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= meshuptime_domain::status::MAX_HOSTNAME_LEN
        && name.split('.').all(|label| {
            let b = label.as_bytes();
            (1..=63).contains(&b.len())
                && b[0] != b'-'
                && b[b.len() - 1] != b'-'
                && b.iter()
                    .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        })
}

/// Two listeners clash when they would bind the same port on the same address (an unspecified
/// address covers every one); ephemeral ports (0) never clash.
fn listeners_clash(a: SocketAddr, b: SocketAddr) -> bool {
    a.port() != 0
        && a.port() == b.port()
        && (a.ip() == b.ip() || a.ip().is_unspecified() || b.ip().is_unspecified())
}

impl StatusPagesConfig {
    /// The slug served at `/` on default hosts.
    pub fn default_page(&self) -> Option<&str> {
        (!self.default_page.is_empty()).then_some(self.default_page.as_str())
    }

    /// `public_url` as an origin without a trailing slash (`https://status.example.com`).
    pub fn public_origin(&self) -> Option<String> {
        if self.public_url.is_empty() {
            return None;
        }
        url::Url::parse(&self.public_url)
            .ok()
            .map(|u| u.origin().ascii_serialization())
    }

    /// The theme override directory, when one is set.
    pub fn theme_dir(&self) -> Option<&Path> {
        self.theme_dir
            .as_deref()
            .filter(|p| !p.as_os_str().is_empty())
    }

    /// Normalizes `hosts` as `Host` headers are normalized ([`normalize_host`]).
    ///
    /// [`normalize_host`]: meshuptime_domain::status::normalize_host
    fn normalize(&mut self) {
        for host in &mut self.hosts {
            *host = meshuptime_domain::status::normalize_host(host);
        }
    }

    fn validate(&self, http: &HttpConfig, metrics: &MetricsConfig) -> Result<(), String> {
        if self.enabled {
            let clash = listeners_clash(self.listen, http.listen)
                || metrics
                    .listen
                    .is_some_and(|m| listeners_clash(self.listen, m));
            if clash {
                return Err(format!(
                    "status_pages.listen ({}) must differ from http.listen and metrics.listen",
                    self.listen
                ));
            }
        }
        if self.hosts.len() > MAX_STATUS_HOSTS {
            return Err(format!(
                "status_pages.hosts may list at most {MAX_STATUS_HOSTS} hosts"
            ));
        }
        for (i, host) in self.hosts.iter().enumerate() {
            if !host_name_ok(host) {
                return Err(format!(
                    "status_pages.hosts: {host:?} is not a host name (letters, digits and hyphens in dot-separated labels)"
                ));
            }
            if self.hosts[..i].contains(host) {
                return Err(format!("status_pages.hosts lists {host:?} twice"));
            }
        }
        if let Some(slug) = self.default_page() {
            meshuptime_domain::status::Slug::parse(slug)
                .map_err(|e| format!("status_pages.default_page: {e}"))?;
        }
        if !self.public_url.is_empty() {
            let ok = url::Url::parse(&self.public_url)
                .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && bare_origin(&u));
            if !ok {
                return Err(format!(
                    "status_pages.public_url: {} must be an http(s) origin without a path, like https://status.example.com",
                    self.public_url
                ));
            }
        }
        if !(1..=10_000).contains(&self.max_concurrency) {
            return Err("status_pages.max_concurrency must be 1-10000".into());
        }
        if !(1_000..=60_000).contains(&self.request_timeout_ms) {
            return Err("status_pages.request_timeout_ms must be 1000-60000".into());
        }
        if !(10..=300).contains(&self.max_age_secs) {
            return Err("status_pages.max_age_secs must be 10-300".into());
        }
        if !(10..=3_600).contains(&self.feed_max_age_secs) {
            return Err("status_pages.feed_max_age_secs must be 10-3600".into());
        }
        if self.stale_while_revalidate_secs > 3_600 {
            return Err("status_pages.stale_while_revalidate_secs must be 0-3600".into());
        }
        if self.stale_if_error_secs > 86_400 {
            return Err("status_pages.stale_if_error_secs must be 0-86400".into());
        }
        self.rate_limit.validate("status_pages.rate_limit")?;
        if !(1..=100_000).contains(&self.live.max_streams) {
            return Err("status_pages.live.max_streams must be 1-100000".into());
        }
        if !(1..=self.live.max_streams).contains(&self.live.per_address) {
            return Err("status_pages.live.per_address must be 1-max_streams".into());
        }
        if !(60..=86_400).contains(&self.live.lifetime_secs) {
            return Err("status_pages.live.lifetime_secs must be 60-86400".into());
        }
        if !(1..=60).contains(&self.live.keepalive_secs) {
            return Err("status_pages.live.keepalive_secs must be 1-60".into());
        }
        RateLimitConfig {
            per_minute: self.domain_check.per_minute,
            burst: self.domain_check.burst,
        }
        .validate("status_pages.domain_check")
    }
}

/// Live event streams served by this node (ADR-0020). Every limit is per node.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct StreamsConfig {
    /// Streams this node serves at once; one more is refused with 429 (1 – 100000).
    pub max_streams: u32,
    /// Streams one principal (a user, all its sessions and tokens together, or the bootstrap
    /// token) holds at once on this node; one more is refused with 429 (1 – `max_streams`).
    /// Unset: 100, or `max_streams` when that is lower (read it with
    /// [`per_principal()`](Self::per_principal)).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub per_principal: Option<u32>,
    /// A stream ends after this long and the client reconnects (60 s – 1 day).
    pub lifetime_secs: u32,
    /// A comment this often keeps a quiet stream open (1 – 30 s: clients count a stream silent
    /// for 60 s as lost).
    pub keepalive_secs: u32,
    /// How often a stream checks its credential again; a revoked one ends it (5 – 600 s).
    pub recheck_secs: u32,
}

impl Default for StreamsConfig {
    fn default() -> Self {
        StreamsConfig {
            max_streams: 1000,
            per_principal: None,
            lifetime_secs: 3600,
            keepalive_secs: 15,
            recheck_secs: 60,
        }
    }
}

/// Streams one principal may hold when `per_principal` is unset (or `max_streams`, if lower).
pub const DEFAULT_PER_PRINCIPAL: u32 = 100;

impl StreamsConfig {
    /// The per-principal limit: as set, or [`DEFAULT_PER_PRINCIPAL`] capped at `max_streams`.
    pub fn per_principal(&self) -> u32 {
        self.per_principal
            .unwrap_or(DEFAULT_PER_PRINCIPAL.min(self.max_streams))
    }

    fn validate(&self) -> Result<(), String> {
        if !(1..=100_000).contains(&self.max_streams) {
            return Err("streams.max_streams must be 1-100000".into());
        }
        if !(1..=self.max_streams).contains(&self.per_principal()) {
            return Err("streams.per_principal must be between 1 and streams.max_streams".into());
        }
        if !(60..=86_400).contains(&self.lifetime_secs) {
            return Err("streams.lifetime_secs must be 60-86400".into());
        }
        if !(1..=30).contains(&self.keepalive_secs) {
            return Err("streams.keepalive_secs must be 1-30".into());
        }
        if !(5..=600).contains(&self.recheck_secs) {
            return Err("streams.recheck_secs must be 5-600".into());
        }
        Ok(())
    }
}

/// When health turns into automatic incidents (ADR-0019).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct IncidentsConfig {
    /// How often this node computes every monitor's health (100 ms – 60 s).
    pub evaluate_ms: u64,
    /// A detected outage still down this long is confirmed, and notified (1 s – 1 h).
    pub confirm_secs: u32,
    /// Operational this long resolves the incident (1 s – 1 h).
    pub resolve_secs: u32,
    /// An outage within this long of an automatic resolve reopens that incident (1 s – 1 day).
    pub reopen_secs: u32,
}

impl Default for IncidentsConfig {
    fn default() -> Self {
        IncidentsConfig {
            evaluate_ms: 2_000,
            confirm_secs: 60,
            resolve_secs: 120,
            reopen_secs: 600,
        }
    }
}

impl IncidentsConfig {
    fn validate(&self) -> Result<(), String> {
        if !(100..=60_000).contains(&self.evaluate_ms) {
            return Err("incidents.evaluate_ms must be 100-60000".into());
        }
        if !(1..=3_600).contains(&self.confirm_secs) {
            return Err("incidents.confirm_secs must be 1-3600".into());
        }
        if !(1..=3_600).contains(&self.resolve_secs) {
            return Err("incidents.resolve_secs must be 1-3600".into());
        }
        if !(1..=86_400).contains(&self.reopen_secs) {
            return Err("incidents.reopen_secs must be 1-86400".into());
        }
        Ok(())
    }
}

/// Notification delivery from this node (ADR-0019). Channels are replicated; the secrets they
/// name (`url_ref`, `secret_ref`) and the SMTP settings are this node's own.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NotificationsConfig {
    /// Deliver notifications from this node. When off, the node delivers nothing and does not
    /// advertise itself as able to.
    pub enabled: bool,
    /// An `opened` notification this soon after the previous one for the same monitor and
    /// channel is suppressed (0 – 1 day; 0 turns the cooldown off).
    pub cooldown_secs: u32,
    /// Secret refs this node holds: ref name → file (a Slack or Discord webhook URL, or a
    /// webhook signing key). Names match `^[a-z0-9][a-z0-9_-]{0,63}$`; at most 64.
    pub secrets: BTreeMap<String, PathBuf>,
    /// The SMTP server for email channels; absent: this node does not send email.
    pub smtp: Option<SmtpConfig>,
}

impl Default for NotificationsConfig {
    fn default() -> Self {
        NotificationsConfig {
            enabled: true,
            cooldown_secs: 300,
            secrets: BTreeMap::new(),
            smtp: None,
        }
    }
}

/// How the SMTP connection is protected. There is no plaintext option.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SmtpSecurity {
    /// Connect in the clear and require STARTTLS (usually port 587).
    #[default]
    StartTls,
    /// TLS from the first byte (usually port 465).
    Tls,
}

fn default_smtp_port() -> u16 {
    587
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SmtpConfig {
    pub host: String,
    #[serde(default = "default_smtp_port")]
    pub port: u16,
    #[serde(default)]
    pub security: SmtpSecurity,
    /// Set together with `password_file`, or neither (no authentication).
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub password_file: Option<PathBuf>,
    /// The sender: `alerts@example.com` or `Name <alerts@example.com>`.
    pub from: String,
}

impl NotificationsConfig {
    fn validate(&self) -> Result<(), String> {
        if self.cooldown_secs > 86_400 {
            return Err("notifications.cooldown_secs must be 0-86400".into());
        }
        // The node publishes these names in its replicated `node_notifiers` row: apply the
        // rules that row is written with, so a bad name stops startup instead of the write.
        use meshuptime_domain::notify::{MAX_NODE_REFS, NodeNotifiers};
        let advertised = |refs: Vec<String>| NodeNotifiers {
            node_id: NodeId::from_uuid(uuid::Uuid::nil()),
            refs,
            email: self.smtp.is_some(),
            updated_at: TimestampMs(0),
        };
        if self.secrets.len() > MAX_NODE_REFS {
            return Err(format!(
                "notifications.secrets holds at most {MAX_NODE_REFS} refs"
            ));
        }
        for (name, path) in &self.secrets {
            if advertised(vec![name.clone()]).validate().is_err() {
                return Err(format!(
                    "notifications.secrets: {name:?} is not a ref name (^[a-z0-9][a-z0-9_-]{{0,63}}$)"
                ));
            }
            if path.as_os_str().is_empty() {
                return Err(format!(
                    "notifications.secrets.{name}: the file path is empty"
                ));
            }
        }
        advertised(self.secrets.keys().cloned().collect())
            .validate()
            .map_err(|e| format!("notifications.secrets: {e}"))?;
        if let Some(smtp) = &self.smtp {
            smtp.validate()?;
        }
        Ok(())
    }
}

impl SmtpConfig {
    fn validate(&self) -> Result<(), String> {
        let host_ok = !self.host.is_empty()
            && self.host.len() <= 253
            && !self
                .host
                .chars()
                .any(|c| c.is_whitespace() || c.is_control());
        if !host_ok {
            return Err("notifications.smtp.host must be a host name or address".into());
        }
        if self.port == 0 {
            return Err("notifications.smtp.port must be 1-65535".into());
        }
        if !self.from.contains('@') || self.from.chars().any(char::is_control) {
            return Err(
                "notifications.smtp.from must be an address such as alerts@example.com".into(),
            );
        }
        match (&self.username, &self.password_file) {
            (Some(user), Some(_)) if user.is_empty() => {
                Err("notifications.smtp.username must not be empty".into())
            }
            (Some(_), Some(_)) | (None, None) => Ok(()),
            _ => Err(
                "notifications.smtp.username and password_file are set together, or neither".into(),
            ),
        }
    }
}

/// The monitoring engine (ADR-0018).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MonitoringConfig {
    /// Run checks on this node (it also needs the `worker` role in `node.roles`).
    pub enabled: bool,
    /// Checks running at once on this node (1–10000).
    pub max_concurrent_checks: usize,
    /// Checks running at once against one host (1–100).
    pub per_target_concurrency: usize,
    /// Address ranges probes may reach besides globally routable ones, for monitoring internal
    /// services (e.g. `["10.0.0.0/8"]`). Empty by default: no loopback, private, link-local or
    /// metadata addresses.
    pub allow_targets: Vec<ipnet::IpNet>,
    /// DNS resolvers for checks and target names (`ip:port`); empty means the system's.
    pub nameservers: Vec<SocketAddr>,
    /// Days this node keeps each raw observation (1–365).
    pub retention_days: u32,
    /// Days this node keeps hourly uptime rollups (at least `retention_days`, at most 3650).
    pub rollup_retention_days: u32,
    /// How often the node recomputes which monitors it runs (1 s – 10 min).
    pub assignment_interval_ms: u64,
}

impl Default for MonitoringConfig {
    fn default() -> Self {
        MonitoringConfig {
            enabled: true,
            max_concurrent_checks: 64,
            per_target_concurrency: 2,
            allow_targets: Vec::new(),
            nameservers: Vec::new(),
            retention_days: 7,
            rollup_retention_days: 400,
            assignment_interval_ms: 10_000,
        }
    }
}

impl MonitoringConfig {
    fn validate(&self) -> Result<(), String> {
        if !(1..=10_000).contains(&self.max_concurrent_checks) {
            return Err("monitoring.max_concurrent_checks must be 1-10000".into());
        }
        if !(1..=100).contains(&self.per_target_concurrency) {
            return Err("monitoring.per_target_concurrency must be 1-100".into());
        }
        if !(1..=365).contains(&self.retention_days) {
            return Err("monitoring.retention_days must be 1-365".into());
        }
        if self.rollup_retention_days < self.retention_days || self.rollup_retention_days > 3650 {
            return Err(
                "monitoring.rollup_retention_days must be at least retention_days and at most 3650"
                    .into(),
            );
        }
        if !(1_000..=600_000).contains(&self.assignment_interval_ms) {
            return Err("monitoring.assignment_interval_ms must be 1000-600000".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NodeConfig {
    /// Fixed node identity; when unset, one is generated on first boot and persisted.
    pub id: Option<NodeId>,
    pub name: String,
    pub region: String,
    pub deployment_id: String,
    pub data_dir: PathBuf,
    pub roles: Vec<NodeRole>,
    pub capacity: u32,
    pub labels: BTreeMap<String, String>,
    pub geo: Option<GeoPoint>,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            id: None,
            name: "node".to_string(),
            region: "default".to_string(),
            deployment_id: String::new(),
            data_dir: PathBuf::from("/var/lib/meshuptime"),
            roles: vec![NodeRole::Api, NodeRole::Worker],
            capacity: 100,
            labels: BTreeMap::new(),
            geo: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct HttpConfig {
    pub listen: SocketAddr,
    pub body_limit_bytes: usize,
    pub monitor_body_limit_bytes: usize,
    pub request_timeout_ms: u64,
    pub max_concurrency: usize,
    pub shutdown_grace_ms: u64,
    /// Proxies (CIDRs) whose `X-Forwarded-For` is honoured when deriving the client address
    /// (used for per-IP sign-in rate limits). Empty: the socket peer is the client.
    pub trusted_proxies: Vec<ipnet::IpNet>,
    /// Optional shared request budget per authenticated principal on this node. Sign-in and
    /// public routes keep their own limits. An omitted table preserves existing workloads.
    pub principal_rate_limit: Option<RateLimitConfig>,
    pub cors: CorsConfig,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            listen: SocketAddr::from(([0, 0, 0, 0], 8080)),
            body_limit_bytes: 65_536,
            monitor_body_limit_bytes: 16_384,
            request_timeout_ms: 15_000,
            max_concurrency: 512,
            shutdown_grace_ms: 20_000,
            trusted_proxies: Vec::new(),
            principal_rate_limit: None,
            cors: CorsConfig::default(),
        }
    }
}

/// Credentialed CORS for exactly these origins (a same-site frontend on another origin, such
/// as a dev server). Empty: no CORS headers, same-origin only.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CorsConfig {
    pub allowed_origins: Vec<url::Url>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MetricsConfig {
    /// Separate listener for `/metrics`; `None` disables it.
    pub listen: Option<SocketAddr>,
}

impl Default for MetricsConfig {
    fn default() -> Self {
        Self {
            listen: Some(SocketAddr::from(([0, 0, 0, 0], 9464))),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct CorrosionConfig {
    pub api_url: url::Url,
    pub bearer_token_file: Option<PathBuf>,
    pub endpoint_name: Option<String>,
    pub connect_timeout_ms: u64,
    pub query_timeout_ms: u64,
    pub write_timeout_ms: u64,
    pub max_attempts: u32,
}

impl Default for CorrosionConfig {
    fn default() -> Self {
        Self {
            api_url: default_corrosion_url(),
            bearer_token_file: None,
            endpoint_name: None,
            connect_timeout_ms: 2_000,
            query_timeout_ms: 5_000,
            write_timeout_ms: 10_000,
            max_attempts: 4,
        }
    }
}

fn default_corrosion_url() -> url::Url {
    // A constant literal that always parses (covered by `defaults_are_secure_and_complete`);
    // `Url` has no const constructor.
    url::Url::parse("http://127.0.0.1:8080").unwrap_or_else(|e| panic!("static default URL: {e}"))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AuthConfig {
    /// File holding a user-defined bootstrap admin token (>= 32 bytes, not starting with a
    /// token prefix such as `mub_`). Optional: for first setup; without it, the node that
    /// founded the mesh generates one. Stored as a revocable credential: removing the file
    /// does not revoke it, `DELETE /api/v1/tokens/{id}` does.
    pub bootstrap_token_file: Option<PathBuf>,
    /// Lifetime of enrollment tokens (1-168 hours).
    pub enrollment_ttl_hours: u32,
    /// How long audit events are kept (1-3650 days).
    pub audit_retention_days: u32,
    pub session: SessionConfig,
    /// WebAuthn relying party; absent: passkey sign-in is disabled on this node.
    pub passkeys: Option<PasskeysConfig>,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            bootstrap_token_file: None,
            enrollment_ttl_hours: 24,
            audit_retention_days: 90,
            session: SessionConfig::default(),
            passkeys: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct SessionConfig {
    /// Absolute session lifetime (1-720 hours).
    pub ttl_hours: u32,
    /// `Secure` + `__Host-` cookie. Disable only for plain-HTTP development.
    pub cookie_secure: bool,
    /// Sensitive actions need a session at most this old (1-1440 minutes).
    pub recent_auth_minutes: u32,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            ttl_hours: 168,
            cookie_secure: true,
            recent_auth_minutes: 15,
        }
    }
}

fn default_rp_name() -> String {
    "meshuptime".to_string()
}

/// The WebAuthn relying party. Every node of a mesh must use the same `rp_id`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasskeysConfig {
    /// The domain passkeys are bound to (e.g. `monitor.example.com`, or `localhost`).
    pub rp_id: String,
    #[serde(default = "default_rp_name")]
    pub rp_name: String,
    /// Origins of the frontend (where `navigator.credentials` runs): `https://…`, or
    /// `http://localhost[:port]` for development. Each must be `rp_id` or a subdomain of it.
    pub origins: Vec<url::Url>,
    #[serde(default)]
    pub allow_subdomains: bool,
}

/// An origin URL: scheme and authority only.
fn bare_origin(u: &url::Url) -> bool {
    matches!(u.path(), "" | "/")
        && u.query().is_none()
        && u.fragment().is_none()
        && u.username().is_empty()
        && u.password().is_none()
}

fn validate_passkeys(p: &PasskeysConfig) -> Result<(), String> {
    let rp = &p.rp_id;
    let host_ok = !rp.is_empty()
        && rp.len() <= 253
        && !rp.starts_with('.')
        && !rp.ends_with('.')
        && rp
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.' || b == b'-');
    if !host_ok {
        return Err(
            "auth.passkeys.rp_id must be a lowercase domain name such as monitor.example.com"
                .into(),
        );
    }
    if p.rp_name.trim().is_empty() || p.rp_name.chars().count() > 64 {
        return Err("auth.passkeys.rp_name must be 1-64 characters".into());
    }
    if p.origins.is_empty() {
        return Err("auth.passkeys.origins needs at least one origin".into());
    }
    for o in &p.origins {
        let host = o.host_str().unwrap_or_default();
        match o.scheme() {
            "https" => {}
            "http" if host == "localhost" => {}
            _ => {
                return Err(format!(
                    "auth.passkeys.origins: {o} must use https (plain http only for localhost)"
                ));
            }
        }
        if !bare_origin(o) {
            return Err(format!(
                "auth.passkeys.origins: {o} must be an origin (no path, query or credentials)"
            ));
        }
        if host != rp && !host.ends_with(&format!(".{rp}")) {
            return Err(format!(
                "auth.passkeys.origins: {o} is not {rp} or a subdomain of it"
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MeshMode {
    /// Single node, no peers expected.
    #[default]
    Standalone,
    /// Peers expected: a fresh local database waits for the initial sync (ADR-0014).
    Mesh,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct MeshConfig {
    pub mode: MeshMode,
    pub heartbeat_interval_ms: u64,
    pub suspect_after: u32,
    pub down_after: u32,
    pub registration_refresh_every: u32,
    pub warmup_timeout_ms: u64,
    /// Require observed initial replication before serving. By default a managed
    /// full member admitted by a sponsor requires it; a founder can start alone.
    pub require_verified_warmup: Option<bool>,
}

impl Default for MeshConfig {
    fn default() -> Self {
        Self {
            mode: MeshMode::Standalone,
            heartbeat_interval_ms: 5_000,
            suspect_after: 3,
            down_after: 6,
            registration_refresh_every: 12,
            warmup_timeout_ms: 120_000,
            require_verified_warmup: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    #[default]
    Json,
    Pretty,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LogConfig {
    pub format: LogFormat,
    /// `tracing_subscriber::EnvFilter` directives.
    pub filter: String,
}

impl Default for LogConfig {
    fn default() -> Self {
        Self {
            format: LogFormat::Json,
            filter: "info".to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ApiConfig {
    pub docs_enabled: bool,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self { docs_enabled: true }
    }
}

/// Unified mesh orchestration (ADR-0017): this node runs and manages its own Corrosion agent,
/// enrolls with a package, and reconciles its credentials and peers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct OrchestrationConfig {
    /// The post-quantum Corrosion build this node runs.
    pub corrosion_bin: PathBuf,
    /// The Corrosion schema files.
    pub schema_dir: PathBuf,
    /// The peer protocol listener (mutual TLS).
    pub peer_listen: SocketAddr,
    /// The enrollment listener (server TLS only); unset disables it on this node.
    pub enroll_listen: Option<SocketAddr>,
    /// Corrosion's gossip socket.
    pub gossip_listen: SocketAddr,
    /// Corrosion's API: loopback only, for this node's application.
    pub corrosion_api: SocketAddr,
    /// The host peers use to reach this node: an IP address or a DNS name.
    pub advertise_host: String,
    /// The gossip address peers dial (Corrosion dials by IP). Defaults to `advertise_host`
    /// with `gossip_listen`'s port when the host is an IP address.
    pub gossip_advertise: Option<SocketAddr>,
    /// A DNS name (or IP literal) resolved once at startup into `gossip_advertise`, with
    /// `gossip_listen`'s port. Mutually exclusive with `gossip_advertise`.
    pub gossip_advertise_host: Option<String>,
    /// An authority bundle (`meshuptime authority create`) this node initializes from and, at
    /// `serve`, imports so it holds the certificate authority. Absent: `init` mints a new CA.
    pub authority_bundle_file: Option<PathBuf>,
    /// A file holding the join token (at least 32 characters): whoever presents it on the
    /// enrollment listener gets a package for a full member. Absent: that endpoint is off.
    pub join_token_file: Option<PathBuf>,
    /// `serve` joins, or founds, the mesh on its own (Kubernetes: every pod runs the same
    /// command). Absent: `serve` starts as whatever this node already is.
    pub auto_join: Option<AutoJoinConfig>,
    /// Advertised ports, when they differ from the listening ones (port mapping).
    pub peer_advertise_port: Option<u16>,
    pub enroll_advertise_port: Option<u16>,
    /// A failure domain inside `node.region`, for spreading bootstrap peers.
    pub zone: Option<String>,
    pub interval_ms: u64,
    pub isolation_after_ms: u64,
    pub restart_interval_ms: u64,
    pub cert_validity_ms: u64,
    /// Renew the node certificate once this share (percent) of its lifetime has passed.
    pub renew_at_percent: u8,
    /// Probe the gossip endpoint after every agent start (the policy's negotiated algorithms).
    pub verify_endpoint: bool,
}

impl Default for OrchestrationConfig {
    fn default() -> Self {
        Self {
            corrosion_bin: PathBuf::from("/usr/local/bin/corrosion"),
            schema_dir: PathBuf::from("/usr/share/meshuptime/schema"),
            peer_listen: SocketAddr::from(([0, 0, 0, 0], 8790)),
            enroll_listen: Some(SocketAddr::from(([0, 0, 0, 0], 8791))),
            gossip_listen: SocketAddr::from(([0, 0, 0, 0], 8787)),
            corrosion_api: SocketAddr::from(([127, 0, 0, 1], 8788)),
            advertise_host: String::new(),
            gossip_advertise: None,
            gossip_advertise_host: None,
            authority_bundle_file: None,
            join_token_file: None,
            auto_join: None,
            peer_advertise_port: None,
            enroll_advertise_port: None,
            zone: None,
            interval_ms: 15_000,
            isolation_after_ms: 60_000,
            restart_interval_ms: 120_000,
            cert_validity_ms: 30 * 24 * 3600 * 1000,
            renew_at_percent: 66,
            verify_endpoint: true,
        }
    }
}

/// How `serve` makes a node that is not yet a member into one. In order: a member continues;
/// else `package_file` is joined with (a spent package falls back to the sponsors, if any);
/// else each sponsor is asked, in rounds until the deadline, for a package with the join
/// token; and with `may_init`, a round that no sponsor answered at all founds the mesh from
/// `authority_bundle_file`, unless a sponsor answered in an earlier round.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AutoJoinConfig {
    /// Members' enrollment listeners (`host:port`); the host is verified as the TLS name.
    pub sponsors: Vec<String>,
    /// Found the mesh from the authority bundle when no sponsor answers. One node only.
    pub may_init: bool,
    /// An enrollment package to join with; it takes precedence over sponsors and `may_init`.
    /// If it is spent (expired, or already used), the sponsors are asked instead, and this
    /// node never founds a mesh.
    pub package_file: Option<PathBuf>,
    /// Give up (and exit) when no sponsor has admitted this node by then. It bounds the join
    /// with `package_file` too.
    pub deadline_ms: u64,
    /// The pause between rounds.
    pub retry_ms: u64,
}

impl Default for AutoJoinConfig {
    fn default() -> Self {
        Self {
            sponsors: Vec::new(),
            may_init: false,
            package_file: None,
            deadline_ms: 900_000,
            retry_ms: 2_000,
        }
    }
}

impl AutoJoinConfig {
    fn validate(&self, o: &OrchestrationConfig) -> Result<(), String> {
        if self.may_init && o.authority_bundle_file.is_none() {
            return Err("orchestration.auto_join.may_init needs orchestration.authority_bundle_file (the mesh it founds)".into());
        }
        if !self.sponsors.is_empty() {
            if o.join_token_file.is_none() {
                return Err("orchestration.auto_join.sponsors needs orchestration.join_token_file (the token sponsors check)".into());
            }
            if o.authority_bundle_file.is_none() {
                return Err("orchestration.auto_join.sponsors needs orchestration.authority_bundle_file (its CA verifies the sponsors)".into());
            }
        }
        if self.sponsors.is_empty() && self.package_file.is_none() && !self.may_init {
            return Err(
                "orchestration.auto_join needs sponsors, a package_file or may_init".into(),
            );
        }
        if self.retry_ms == 0 {
            return Err("orchestration.auto_join.retry_ms must be positive".into());
        }
        Ok(())
    }
}

/// Where a node says it can be reached, derived from [`OrchestrationConfig`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdvertisedEndpoints {
    pub peer: String,
    pub enroll: Option<String>,
    pub gossip: SocketAddr,
}

impl OrchestrationConfig {
    fn host_port(&self, port: u16) -> String {
        if self.advertise_host.contains(':') {
            format!("[{}]:{port}", self.advertise_host)
        } else {
            format!("{}:{port}", self.advertise_host)
        }
    }

    pub fn advertised(&self) -> Result<AdvertisedEndpoints, String> {
        if self.advertise_host.trim().is_empty() {
            return Err("orchestration.advertise_host is required (an IP address or DNS name peers use to reach this node)".into());
        }
        let gossip = match self.gossip_advertise {
            Some(addr) => addr,
            None => {
                let ip: std::net::IpAddr = self.advertise_host.parse().map_err(|_| {
                    "orchestration.gossip_advertise is required when advertise_host is not an IP address (Corrosion dials peers by IP)".to_string()
                })?;
                SocketAddr::new(ip, self.gossip_listen.port())
            }
        };
        if gossip.ip().is_unspecified() {
            return Err("the advertised gossip address cannot be 0.0.0.0 or ::".into());
        }
        Ok(AdvertisedEndpoints {
            peer: self.host_port(self.peer_advertise_port.unwrap_or(self.peer_listen.port())),
            enroll: self
                .enroll_listen
                .map(|l| self.host_port(self.enroll_advertise_port.unwrap_or(l.port()))),
            gossip,
        })
    }

    fn validate(&self) -> Result<(), String> {
        let gossip = self.advertised()?.gossip;
        // Peers reach every listener at the advertised address, so each must listen in its
        // family. An unspecified address is its own family: 0.0.0.0 takes IPv4 only, and [::]
        // counts as IPv6 (binding it fails where a pod has no IPv6).
        let family = |addr: &SocketAddr| if addr.is_ipv4() { "IPv4" } else { "IPv6" };
        let listeners = [
            ("gossip_listen", Some(self.gossip_listen)),
            ("peer_listen", Some(self.peer_listen)),
            ("enroll_listen", self.enroll_listen),
        ];
        for (key, listen) in listeners {
            if let Some(listen) = listen
                && family(&listen) != family(&gossip)
            {
                return Err(format!(
                    "orchestration.{key} {listen} is {}, but the advertised gossip address {gossip} is {}: listen in the family this node advertises (0.0.0.0 for IPv4, [::] for IPv6)",
                    family(&listen),
                    family(&gossip)
                ));
            }
        }
        if !self.corrosion_api.ip().is_loopback() {
            return Err("orchestration.corrosion_api must be a loopback address".into());
        }
        if !(10..=90).contains(&self.renew_at_percent) {
            return Err("orchestration.renew_at_percent must be between 10 and 90".into());
        }
        if self.interval_ms == 0 || self.isolation_after_ms == 0 || self.cert_validity_ms < 600_000
        {
            return Err("orchestration intervals must be positive and certificates valid at least 10 minutes".into());
        }
        if let Some(auto) = &self.auto_join {
            auto.validate(self)?;
        }
        Ok(())
    }
}

/// Resolves a host name and port to socket addresses (injectable so tests need no network).
pub type Resolver = dyn Fn(&str, u16) -> std::io::Result<Vec<SocketAddr>>;

/// Resolve `orchestration.gossip_advertise_host` to the single address Corrosion dials.
fn resolve_gossip_host(host: &str, port: u16, resolve: &Resolver) -> Result<SocketAddr, String> {
    let answers = resolve(host, port)
        .map_err(|e| format!("orchestration.gossip_advertise_host {host} did not resolve: {e}"))?;
    let mut ips: Vec<std::net::IpAddr> = Vec::new();
    for addr in answers {
        if !ips.contains(&addr.ip()) {
            ips.push(addr.ip());
        }
    }
    match ips.as_slice() {
        [ip] if ip.is_unspecified() => Err(format!(
            "orchestration.gossip_advertise_host {host} resolved to {ip}, which cannot be advertised"
        )),
        [ip] => Ok(SocketAddr::new(*ip, port)),
        _ => Err(format!(
            "orchestration.gossip_advertise_host {host} must resolve to exactly one address, got {} ({})",
            ips.len(),
            ips.iter()
                .map(|i| i.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

impl Config {
    /// Load defaults, then `path` (TOML), then `MESHUPTIME__*` entries of `env`.
    pub fn load(path: Option<&Path>, env: &[(String, String)]) -> Result<Config, ConfigError> {
        Self::load_with(path, env, &|host, port| {
            use std::net::ToSocketAddrs;
            Ok((host, port).to_socket_addrs()?.collect())
        })
    }

    /// [`Config::load`] with an explicit resolver for `orchestration.gossip_advertise_host`.
    pub fn load_with(
        path: Option<&Path>,
        env: &[(String, String)],
        resolve: &Resolver,
    ) -> Result<Config, ConfigError> {
        let load = |e: config::ConfigError| ConfigError::Load(e.to_string());
        let defaults = config::Config::try_from(&Config::default()).map_err(load)?;
        let mut builder = config::Config::builder().add_source(defaults);
        if let Some(path) = path {
            if !path.exists() {
                return Err(ConfigError::Load(format!(
                    "config file {} does not exist",
                    path.display()
                )));
            }
            builder = builder.add_source(
                config::File::from(path)
                    .format(config::FileFormat::Toml)
                    .required(true),
            );
        }
        let env_map = env
            .iter()
            .filter(|(k, _)| k.starts_with("MESHUPTIME__"))
            .cloned()
            .collect::<config::Map<String, String>>();
        builder = builder.add_source(
            config::Environment::with_prefix("MESHUPTIME")
                .separator("__")
                .try_parsing(true)
                .list_separator(",")
                .with_list_parse_key("auth.passkeys.origins")
                .with_list_parse_key("http.cors.allowed_origins")
                .with_list_parse_key("http.trusted_proxies")
                .with_list_parse_key("node.roles")
                .with_list_parse_key("monitoring.allow_targets")
                .with_list_parse_key("monitoring.nameservers")
                .with_list_parse_key("orchestration.auto_join.sponsors")
                .with_list_parse_key("status_pages.hosts")
                .with_list_parse_key("status_pages.trusted_proxies")
                .source(Some(env_map)),
        );
        let mut cfg: Config = builder
            .build()
            .map_err(load)?
            .try_deserialize()
            .map_err(load)?;
        if let Some(o) = &mut cfg.orchestration
            && let Some(host) = o.gossip_advertise_host.as_deref()
        {
            if o.gossip_advertise.is_some() {
                return Err(ConfigError::Invalid(
                    "orchestration.gossip_advertise and gossip_advertise_host are mutually exclusive"
                        .into(),
                ));
            }
            let port = o.gossip_listen.port();
            o.gossip_advertise =
                Some(resolve_gossip_host(host, port, resolve).map_err(ConfigError::Invalid)?);
        }
        cfg.status_pages.normalize();
        cfg.validate()?;
        Ok(cfg)
    }

    fn validate(&self) -> Result<(), ConfigError> {
        let invalid = |m: &str| Err(ConfigError::Invalid(m.to_string()));
        if let Some(orchestration) = &self.orchestration {
            orchestration.validate().map_err(ConfigError::Invalid)?;
        }
        self.monitoring.validate().map_err(ConfigError::Invalid)?;
        self.incidents.validate().map_err(ConfigError::Invalid)?;
        self.notifications
            .validate()
            .map_err(ConfigError::Invalid)?;
        self.streams.validate().map_err(ConfigError::Invalid)?;
        self.status_pages
            .validate(&self.http, &self.metrics)
            .map_err(ConfigError::Invalid)?;
        let name_ok =
            |s: &str| !s.is_empty() && s.chars().count() <= 64 && !s.chars().any(char::is_control);
        if !name_ok(&self.node.name) {
            return invalid("node.name must be 1-64 printable characters");
        }
        if !name_ok(&self.node.region) {
            return invalid("node.region must be 1-64 printable characters");
        }
        // The node writes these fields into its replicated registration: apply the same rules
        // the storage layer enforces, so a bad value stops startup instead of the write.
        let probe = NodeRegistration {
            node_id: self
                .node
                .id
                .unwrap_or_else(|| NodeId::from_uuid(uuid::Uuid::nil())),
            name: self.node.name.clone(),
            region: self.node.region.clone(),
            deployment_id: self.node.deployment_id.clone(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            schema_version: 0,
            corrosion_actor_id: None,
            roles: self.node.roles.clone(),
            capabilities: Vec::new(),
            capacity: self.node.capacity,
            labels: self.node.labels.clone(),
            geo: self.node.geo,
            registered_at: TimestampMs(0),
            updated_at: TimestampMs(0),
        };
        if let Err(reason) = validate_registration(&probe) {
            return Err(ConfigError::Invalid(format!("node: {reason}")));
        }
        if self.mesh.heartbeat_interval_ms < 100 {
            return invalid("mesh.heartbeat_interval_ms must be at least 100");
        }
        if self.mesh.suspect_after == 0 || self.mesh.suspect_after >= self.mesh.down_after {
            return invalid("mesh.suspect_after must be at least 1 and below mesh.down_after");
        }
        if self.mesh.registration_refresh_every == 0 {
            return invalid("mesh.registration_refresh_every must be at least 1");
        }
        if self.corrosion.max_attempts == 0 {
            return invalid("corrosion.max_attempts must be at least 1");
        }
        if self.corrosion.query_timeout_ms == 0
            || self.corrosion.write_timeout_ms == 0
            || self.corrosion.connect_timeout_ms == 0
        {
            return invalid("corrosion timeouts must be positive");
        }
        if self.http.body_limit_bytes == 0
            || self.http.monitor_body_limit_bytes == 0
            || self.http.max_concurrency == 0
        {
            return invalid("http limits must be positive");
        }
        if let Some(limit) = self.http.principal_rate_limit {
            limit
                .validate("http.principal_rate_limit")
                .map_err(ConfigError::Invalid)?;
        }
        let a = &self.auth;
        if !(1..=168).contains(&a.enrollment_ttl_hours) {
            return invalid("auth.enrollment_ttl_hours must be between 1 and 168");
        }
        if !(1..=3650).contains(&a.audit_retention_days) {
            return invalid("auth.audit_retention_days must be between 1 and 3650");
        }
        if !(1..=720).contains(&a.session.ttl_hours) {
            return invalid("auth.session.ttl_hours must be between 1 and 720");
        }
        if !(1..=1440).contains(&a.session.recent_auth_minutes) {
            return invalid("auth.session.recent_auth_minutes must be between 1 and 1440");
        }
        if let Some(p) = &a.passkeys {
            validate_passkeys(p).map_err(ConfigError::Invalid)?;
        }
        for o in &self.http.cors.allowed_origins {
            if !matches!(o.scheme(), "http" | "https") || !bare_origin(o) {
                return Err(ConfigError::Invalid(format!(
                    "http.cors.allowed_origins: {o} must be an http(s) origin without a path"
                )));
            }
        }
        if !matches!(self.corrosion.api_url.scheme(), "http") {
            return invalid(
                "corrosion.api_url must be http:// (Corrosion's API has no TLS; keep it on a private network)",
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn toml_file(body: &str) -> tempfile::NamedTempFile {
        let mut f = tempfile::Builder::new().suffix(".toml").tempfile().unwrap();
        f.write_all(body.as_bytes()).unwrap();
        f
    }

    #[test]
    fn defaults_are_secure_and_complete() {
        let c = Config::load(None, &[]).unwrap();
        assert_eq!(c.mesh.heartbeat_interval_ms, 5000);
        assert_eq!(c.mesh.suspect_after, 3);
        assert_eq!(c.mesh.down_after, 6);
        assert_eq!(c.mesh.registration_refresh_every, 12);
        assert_eq!(c.mesh.warmup_timeout_ms, 120_000);
        assert_eq!(c.mesh.mode, MeshMode::Standalone);
        assert_eq!(c.http.body_limit_bytes, 65_536);
        assert_eq!(c.http.monitor_body_limit_bytes, 16_384);
        assert_eq!(c.corrosion.connect_timeout_ms, 2000);
        assert_eq!(c.corrosion.query_timeout_ms, 5000);
        assert_eq!(c.corrosion.write_timeout_ms, 10_000);
        assert_eq!(c.corrosion.max_attempts, 4);
        assert_eq!(c.log.format, LogFormat::Json);
        assert!(c.auth.bootstrap_token_file.is_none(), "no default secret");
        assert!(c.corrosion.bearer_token_file.is_none());
    }

    #[test]
    fn node_registration_limits_are_checked_at_load() {
        // A node must fail at startup, not register a row its peers would reject.
        let many: String = (0..33).map(|i| format!("k{i} = \"v\"\n")).collect();
        let f = toml_file(&format!("[node.labels]\n{many}"));
        let err = Config::load(Some(f.path()), &[]).unwrap_err().to_string();
        assert!(err.contains("labels"), "{err}");
        let wide = "😀".repeat(64);
        let heavy: String = (0..8).map(|i| format!("k{i} = \"{wide}\"\n")).collect();
        let f = toml_file(&format!("[node.labels]\n{heavy}"));
        let err = Config::load(Some(f.path()), &[]).unwrap_err().to_string();
        assert!(err.contains("labels"), "{err}");
        let f = toml_file(&format!("[node]\ndeployment_id = \"{}\"\n", "d".repeat(65)));
        let err = Config::load(Some(f.path()), &[]).unwrap_err().to_string();
        assert!(err.contains("deployment_id"), "{err}");
    }

    #[test]
    fn toml_overrides_defaults() {
        let f = toml_file(
            "[node]\nname = \"edge-1\"\nregion = \"ap-south\"\n[mesh]\nmode = \"mesh\"\n",
        );
        let c = Config::load(Some(f.path()), &[]).unwrap();
        assert_eq!(c.node.name, "edge-1");
        assert_eq!(c.node.region, "ap-south");
        assert_eq!(c.mesh.mode, MeshMode::Mesh);
        assert_eq!(
            c.http.body_limit_bytes, 65_536,
            "untouched defaults survive"
        );
    }

    #[test]
    fn principal_limit_is_optional_and_validated_before_startup() {
        assert!(
            Config::load(None, &[])
                .unwrap()
                .http
                .principal_rate_limit
                .is_none()
        );
        let f = toml_file("[http.principal_rate_limit]\nburst = 7");
        let limit = Config::load(Some(f.path()), &[])
            .unwrap()
            .http
            .principal_rate_limit
            .unwrap();
        assert_eq!((limit.per_minute, limit.burst), (600, 7));
        for invalid in ["burst = 0", "per_minute = 100001"] {
            let f = toml_file(&format!("[http.principal_rate_limit]\n{invalid}"));
            assert!(
                Config::load(Some(f.path()), &[])
                    .unwrap_err()
                    .to_string()
                    .contains("http.principal_rate_limit")
            );
        }
    }

    #[test]
    fn env_overrides_toml() {
        let f = toml_file("[http]\nlisten = \"127.0.0.1:1\"\n");
        let c = Config::load(
            Some(f.path()),
            &env(&[("MESHUPTIME__HTTP__LISTEN", "127.0.0.1:2")]),
        )
        .unwrap();
        assert_eq!(c.http.listen.port(), 2);
    }

    #[test]
    fn env_parses_numbers_and_booleans() {
        let c = Config::load(
            None,
            &env(&[
                ("MESHUPTIME__MESH__HEARTBEAT_INTERVAL_MS", "1000"),
                ("MESHUPTIME__API__DOCS_ENABLED", "false"),
            ]),
        )
        .unwrap();
        assert_eq!(c.mesh.heartbeat_interval_ms, 1000);
        assert!(!c.api.docs_enabled);
    }

    #[test]
    fn unrelated_environment_is_ignored() {
        assert!(
            Config::load(
                None,
                &env(&[("PATH", "/bin"), ("DB__PATH", "/x"), ("LOG", "y")])
            )
            .is_ok()
        );
    }

    #[test]
    fn unknown_key_is_rejected() {
        let f = toml_file("[http]\nlisen = \"x\"\n");
        let err = Config::load(Some(f.path()), &[]).unwrap_err().to_string();
        assert!(err.contains("lisen"), "{err}");
        let err = Config::load(None, &env(&[("MESHUPTIME__HTTP__LISEN", "x")]))
            .unwrap_err()
            .to_string();
        assert!(err.contains("lisen"), "{err}");
    }

    #[test]
    fn inconsistent_values_are_rejected() {
        let e = Config::load(None, &env(&[("MESHUPTIME__MESH__SUSPECT_AFTER", "6")]))
            .unwrap_err()
            .to_string();
        assert!(e.contains("suspect_after"), "{e}");
        assert!(Config::load(None, &env(&[("MESHUPTIME__CORROSION__MAX_ATTEMPTS", "0")])).is_err());
        assert!(Config::load(None, &env(&[("MESHUPTIME__NODE__NAME", "")])).is_err());
    }

    #[test]
    fn missing_config_file_is_an_error() {
        let e = Config::load(
            Some(std::path::Path::new("/nonexistent/meshuptime.toml")),
            &[],
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("/nonexistent/meshuptime.toml"), "{e}");
    }

    #[test]
    fn secret_file_trailing_newline_is_trimmed() {
        use secrecy::ExposeSecret;
        let f = toml_file("  tok\n\n");
        assert_eq!(
            read_secret_file(f.path(), 1).unwrap().expose_secret(),
            "tok"
        );
    }

    #[test]
    fn short_or_empty_secret_rejected() {
        let f = toml_file(&"a".repeat(31));
        assert!(read_secret_file(f.path(), 32).is_err());
        let f = toml_file("\n \n");
        assert!(read_secret_file(f.path(), 1).is_err());
    }

    #[test]
    fn missing_secret_file_error_names_the_path() {
        let e = read_secret_file(std::path::Path::new("/nonexistent/token"), 1)
            .unwrap_err()
            .to_string();
        assert!(e.contains("/nonexistent/token"), "{e}");
    }

    #[test]
    fn auth_defaults() {
        let c = Config::load(None, &[]).unwrap();
        assert_eq!(c.auth.enrollment_ttl_hours, 24);
        assert_eq!(c.auth.audit_retention_days, 90);
        assert_eq!(c.auth.session.ttl_hours, 168);
        assert!(c.auth.session.cookie_secure, "secure cookies by default");
        assert_eq!(c.auth.session.recent_auth_minutes, 15);
        assert!(c.http.trusted_proxies.is_empty());
        assert!(
            c.http.cors.allowed_origins.is_empty(),
            "CORS denied by default"
        );
    }

    #[test]
    fn passkeys_absent_by_default() {
        assert!(Config::load(None, &[]).unwrap().auth.passkeys.is_none());
    }

    #[test]
    fn passkeys_from_toml() {
        let f = toml_file(
            "[auth.passkeys]\nrp_id = \"monitor.example.com\"\norigins = [\"https://monitor.example.com\", \"https://status.monitor.example.com\"]\n",
        );
        let c = Config::load(Some(f.path()), &[]).unwrap();
        let p = c.auth.passkeys.unwrap();
        assert_eq!(p.rp_id, "monitor.example.com");
        assert_eq!(p.rp_name, "meshuptime");
        assert_eq!(p.origins.len(), 2);
        assert!(!p.allow_subdomains);
    }

    #[test]
    fn passkey_origins_from_env_list() {
        let c = Config::load(
            None,
            &env(&[
                ("MESHUPTIME__AUTH__PASSKEYS__RP_ID", "localhost"),
                (
                    "MESHUPTIME__AUTH__PASSKEYS__ORIGINS",
                    "http://localhost:5173,http://localhost:8080",
                ),
            ]),
        )
        .unwrap();
        let origins: Vec<String> = c
            .auth
            .passkeys
            .unwrap()
            .origins
            .iter()
            .map(|u| u.origin().ascii_serialization())
            .collect();
        assert_eq!(origins, ["http://localhost:5173", "http://localhost:8080"]);
    }

    fn passkeys_error(rp_id: &str, origin: &str) -> String {
        let f = toml_file(&format!(
            "[auth.passkeys]\nrp_id = \"{rp_id}\"\norigins = [\"{origin}\"]\n"
        ));
        Config::load(Some(f.path()), &[]).unwrap_err().to_string()
    }

    #[test]
    fn rejects_origin_not_under_rp_id() {
        let e = passkeys_error("example.com", "https://other.org");
        assert!(e.contains("auth.passkeys.origins"), "{e}");
        let e = passkeys_error("example.com", "https://notexample.com");
        assert!(e.contains("auth.passkeys.origins"), "{e}");
        let e = passkeys_error("Example.com", "https://example.com");
        assert!(e.contains("auth.passkeys.rp_id"), "{e}");
    }

    #[test]
    fn rejects_http_origin_except_localhost() {
        let e = passkeys_error("monitor.example.com", "http://monitor.example.com");
        assert!(e.contains("https"), "{e}");
        let e = passkeys_error("example.com", "https://app.example.com/path");
        assert!(e.contains("path"), "{e}");
        let f = toml_file(
            "[auth.passkeys]\nrp_id = \"localhost\"\norigins = [\"http://localhost:5173\"]\n",
        );
        assert!(Config::load(Some(f.path()), &[]).is_ok());
    }

    #[test]
    fn rejects_ttl_out_of_range() {
        for (key, value) in [
            ("MESHUPTIME__AUTH__SESSION__TTL_HOURS", "0"),
            ("MESHUPTIME__AUTH__SESSION__TTL_HOURS", "721"),
            ("MESHUPTIME__AUTH__SESSION__RECENT_AUTH_MINUTES", "0"),
            ("MESHUPTIME__AUTH__ENROLLMENT_TTL_HOURS", "169"),
            ("MESHUPTIME__AUTH__AUDIT_RETENTION_DAYS", "0"),
        ] {
            let e = Config::load(None, &env(&[(key, value)]))
                .unwrap_err()
                .to_string();
            assert!(e.contains("auth."), "{key}={value}: {e}");
        }
        let c = Config::load(
            None,
            &env(&[
                ("MESHUPTIME__AUTH__SESSION__TTL_HOURS", "12"),
                ("MESHUPTIME__AUTH__SESSION__COOKIE_SECURE", "false"),
            ]),
        )
        .unwrap();
        assert_eq!(c.auth.session.ttl_hours, 12);
        assert!(!c.auth.session.cookie_secure);
    }

    #[test]
    fn trusted_proxies_parse_cidrs() {
        let f = toml_file("[http]\ntrusted_proxies = [\"10.0.0.0/8\", \"fd00::/8\"]\n");
        let c = Config::load(Some(f.path()), &[]).unwrap();
        assert_eq!(c.http.trusted_proxies.len(), 2);
        let c = Config::load(
            None,
            &env(&[(
                "MESHUPTIME__HTTP__TRUSTED_PROXIES",
                "10.0.0.0/8,192.168.0.0/16",
            )]),
        )
        .unwrap();
        assert_eq!(c.http.trusted_proxies.len(), 2);
        let f = toml_file("[http]\ntrusted_proxies = [\"nonsense\"]\n");
        assert!(Config::load(Some(f.path()), &[]).is_err());
    }

    #[test]
    fn cors_origins_parse() {
        let f = toml_file("[http.cors]\nallowed_origins = [\"https://app.example.com\"]\n");
        let c = Config::load(Some(f.path()), &[]).unwrap();
        assert_eq!(c.http.cors.allowed_origins.len(), 1);
        let f = toml_file("[http.cors]\nallowed_origins = [\"https://app.example.com/x\"]\n");
        let e = Config::load(Some(f.path()), &[]).unwrap_err().to_string();
        assert!(e.contains("http.cors.allowed_origins"), "{e}");
        let f = toml_file("[http.cors]\nallowed_origins = [\"ftp://app.example.com\"]\n");
        assert!(Config::load(Some(f.path()), &[]).is_err());
    }

    #[test]
    fn bootstrap_token_is_optional() {
        let c = Config::load(None, &[]).unwrap();
        assert!(c.auth.bootstrap_token_file.is_none());
    }
}

#[cfg(test)]
mod orchestration_tests {
    use super::*;

    fn load(toml: &str) -> Result<Config, ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        std::fs::write(&path, toml).unwrap();
        Config::load(Some(&path), &[])
    }

    #[test]
    fn orchestration_is_absent_by_default_and_derives_endpoints() {
        assert_eq!(load("").unwrap().orchestration, None);
        let c = load("[orchestration]\nadvertise_host = \"10.0.0.5\"\n").unwrap();
        let o = c.orchestration.unwrap();
        let advertised = o.advertised().unwrap();
        assert_eq!(advertised.peer, "10.0.0.5:8790");
        assert_eq!(advertised.enroll.as_deref(), Some("10.0.0.5:8791"));
        assert_eq!(advertised.gossip, "10.0.0.5:8787".parse().unwrap());
        let named = load(
            "[orchestration]\nadvertise_host = \"node-b.mesh.example\"\ngossip_advertise = \"10.0.0.6:7000\"\npeer_advertise_port = 443\n",
        )
        .unwrap()
        .orchestration
        .unwrap()
        .advertised()
        .unwrap();
        assert_eq!(named.peer, "node-b.mesh.example:443");
        assert_eq!(named.gossip, "10.0.0.6:7000".parse().unwrap());
    }

    #[test]
    fn orchestration_settings_are_validated() {
        for bad in [
            "[orchestration]\n",
            "[orchestration]\nadvertise_host = \"node.example\"\n",
            "[orchestration]\nadvertise_host = \"10.0.0.5\"\ncorrosion_api = \"0.0.0.0:8788\"\n",
            "[orchestration]\nadvertise_host = \"10.0.0.5\"\nrenew_at_percent = 99\n",
            "[orchestration]\nadvertise_host = \"0.0.0.0\"\n",
            "[orchestration]\nadvertise_host = \"10.0.0.5\"\nnope = 1\n",
        ] {
            assert!(load(bad).is_err(), "{bad}");
        }
    }

    fn load_resolving(
        resolver: impl Fn(&str, u16) -> std::io::Result<Vec<SocketAddr>> + 'static,
        extra: &str,
    ) -> Result<Config, ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        let body =
            format!("[orchestration]\nadvertise_host = \"mu-0.ns.svc.cluster.local\"\n{extra}");
        std::fs::write(&path, body).unwrap();
        Config::load_with(Some(&path), &[], &resolver)
    }

    const HOST: &str = "gossip_advertise_host = \"mu-0.ns.svc.cluster.local\"\n";

    fn sock(s: &str) -> SocketAddr {
        s.parse().unwrap()
    }

    #[test]
    fn gossip_advertise_host_resolves_to_its_single_address() {
        let cfg = load_resolving(
            |host, port| {
                assert_eq!((host, port), ("mu-0.ns.svc.cluster.local", 8787));
                Ok(vec![sock("10.43.200.10:8787")])
            },
            HOST,
        )
        .unwrap();
        assert_eq!(
            cfg.orchestration.unwrap().advertised().unwrap().gossip,
            sock("10.43.200.10:8787")
        );
    }

    #[test]
    fn gossip_advertise_host_with_two_addresses_is_refused() {
        let err = load_resolving(
            |_, _| Ok(vec![sock("10.43.0.5:8787"), sock("[fd00::5]:8787")]),
            HOST,
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::Invalid(_)));
        let msg = err.to_string();
        assert!(
            msg.contains("10.43.0.5") && msg.contains("fd00::5"),
            "{msg}"
        );
        assert!(msg.contains("exactly one"), "{msg}");
    }

    #[test]
    fn gossip_advertise_host_that_does_not_resolve_is_refused() {
        let err = load_resolving(
            |_, _| Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
            HOST,
        )
        .unwrap_err();
        assert!(matches!(err, ConfigError::Invalid(_)));
        assert!(err.to_string().contains("mu-0.ns.svc.cluster.local"));
    }

    #[test]
    fn gossip_advertise_host_resolving_to_unspecified_is_refused() {
        let err = load_resolving(|_, _| Ok(vec![sock("0.0.0.0:8787")]), HOST).unwrap_err();
        assert!(matches!(err, ConfigError::Invalid(_)));
    }

    const V6_LISTENERS: &str = "gossip_listen = \"[::]:8787\"\npeer_listen = \"[::]:8790\"\nenroll_listen = \"[::]:8791\"\n";

    #[test]
    fn listeners_must_be_in_the_advertised_family() {
        // A name that resolves to IPv6, with the default (IPv4) listeners: the first is named.
        let v6 = || Ok(vec![sock("[fd00:10:43::a]:8787")]);
        let err = load_resolving(move |_, _| v6(), HOST).unwrap_err();
        assert!(matches!(err, ConfigError::Invalid(_)), "{err}");
        let msg = err.to_string();
        assert!(
            msg.contains("orchestration.gossip_listen") && msg.contains("IPv4"),
            "{msg}"
        );
        assert!(
            msg.contains("[fd00:10:43::a]:8787") && msg.contains("IPv6"),
            "{msg}"
        );
        // Every listener is checked, each by its own key.
        for (key, port) in [
            ("gossip_listen", 8787),
            ("peer_listen", 8790),
            ("enroll_listen", 8791),
        ] {
            let mixed = V6_LISTENERS.replace(
                &format!("{key} = \"[::]:{port}\""),
                &format!("{key} = \"0.0.0.0:{port}\""),
            );
            let err = load_resolving(move |_, _| v6(), &format!("{HOST}{mixed}")).unwrap_err();
            let msg = err.to_string();
            assert!(
                msg.contains(&format!("orchestration.{key} 0.0.0.0:{port} is IPv4")),
                "{key}: {msg}"
            );
        }
        // [::] is IPv6 only, so an IPv4 address advertised with it is refused too.
        let err =
            load("[orchestration]\nadvertise_host = \"10.0.0.5\"\npeer_listen = \"[::]:8790\"\n")
                .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("orchestration.peer_listen [::]:8790 is IPv6")
                && msg.contains("10.0.0.5:8787 is IPv4"),
            "{msg}"
        );
        // One family throughout loads: a resolved or a literal IPv6 address with [::], and an
        // IPv4 address with the defaults (0.0.0.0) or a specific address.
        load_resolving(move |_, _| v6(), &format!("{HOST}{V6_LISTENERS}")).unwrap();
        load(&format!(
            "[orchestration]\nadvertise_host = \"2001:db8:10::10\"\n{V6_LISTENERS}"
        ))
        .unwrap();
        load("[orchestration]\nadvertise_host = \"10.0.0.5\"\npeer_listen = \"10.0.0.5:8790\"\n")
            .unwrap();
    }

    #[test]
    fn gossip_advertise_and_gossip_advertise_host_together_are_refused() {
        let extra = format!("{HOST}gossip_advertise = \"10.0.0.6:7000\"\n");
        let err = load_resolving(|_, _| Ok(vec![sock("10.43.200.10:8787")]), &extra).unwrap_err();
        assert!(err.to_string().contains("mutually exclusive"), "{err}");
    }

    const AUTO_BASE: &str = "[orchestration]\nadvertise_host = \"10.0.0.5\"\n";
    const BUNDLE: &str = "authority_bundle_file = \"/s/authority.json\"\n";
    const TOKEN: &str = "join_token_file = \"/s/join.token\"\n";
    const SPONSORS: &str = "sponsors = [\"mu-1.mu.ns.svc.cluster.local:8791\"]\n";

    /// `keys` under `[orchestration]`, then `auto` under `[orchestration.auto_join]`.
    fn auto_join(keys: &str, auto: &str) -> Result<Config, ConfigError> {
        load(&format!(
            "{AUTO_BASE}{keys}[orchestration.auto_join]\n{auto}"
        ))
    }

    #[test]
    fn auto_join_may_init_needs_an_authority_bundle() {
        let err = auto_join("", "may_init = true\n").unwrap_err().to_string();
        assert!(
            err.contains("may_init") && err.contains("authority_bundle_file"),
            "{err}"
        );
        let auto = auto_join(BUNDLE, "may_init = true\n")
            .unwrap()
            .orchestration
            .unwrap()
            .auto_join
            .unwrap();
        assert!(auto.may_init);
        assert_eq!((auto.deadline_ms, auto.retry_ms), (900_000, 2_000));
    }

    #[test]
    fn auto_join_sponsors_need_a_join_token() {
        let err = auto_join(BUNDLE, SPONSORS).unwrap_err().to_string();
        assert!(
            err.contains("sponsors") && err.contains("join_token_file"),
            "{err}"
        );
        let auto = auto_join(&format!("{BUNDLE}{TOKEN}"), SPONSORS)
            .unwrap()
            .orchestration
            .unwrap()
            .auto_join
            .unwrap();
        assert_eq!(auto.sponsors, ["mu-1.mu.ns.svc.cluster.local:8791"]);
        assert!(!auto.may_init, "only the designated node founds a mesh");
    }

    #[test]
    fn auto_join_sponsors_need_an_authority_bundle() {
        // Without the bundle's CA a sponsor could not be verified.
        let err = auto_join(TOKEN, SPONSORS).unwrap_err().to_string();
        assert!(
            err.contains("sponsors") && err.contains("authority_bundle_file"),
            "{err}"
        );
    }

    #[test]
    fn auto_join_needs_something_to_do() {
        let err = auto_join(&format!("{BUNDLE}{TOKEN}"), "")
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("sponsors") && err.contains("package_file") && err.contains("may_init"),
            "{err}"
        );
        let auto = auto_join("", "package_file = \"/s/join.package\"\n")
            .unwrap()
            .orchestration
            .unwrap()
            .auto_join
            .unwrap();
        assert_eq!(auto.package_file, Some(PathBuf::from("/s/join.package")));
        assert_eq!(
            load(AUTO_BASE).unwrap().orchestration.unwrap().auto_join,
            None,
            "off unless configured"
        );
    }

    #[test]
    fn auto_join_sponsors_from_env_list() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        std::fs::write(&path, format!("{AUTO_BASE}{BUNDLE}{TOKEN}")).unwrap();
        let env = [(
            "MESHUPTIME__ORCHESTRATION__AUTO_JOIN__SPONSORS".to_string(),
            "mu-1.ns:8791,mu-2.ns:8791".to_string(),
        )];
        let auto = Config::load(Some(&path), &env)
            .unwrap()
            .orchestration
            .unwrap()
            .auto_join
            .unwrap();
        assert_eq!(auto.sponsors, ["mu-1.ns:8791", "mu-2.ns:8791"]);
    }

    #[test]
    fn auto_join_retry_must_be_positive() {
        let err = auto_join("", "package_file = \"/p\"\nretry_ms = 0\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("retry_ms"), "{err}");
    }

    #[test]
    fn duplicate_answers_for_one_address_count_once() {
        let cfg = load_resolving(
            |_, _| Ok(vec![sock("10.43.200.10:8787"), sock("10.43.200.10:8787")]),
            HOST,
        )
        .unwrap();
        assert_eq!(
            cfg.orchestration.unwrap().advertised().unwrap().gossip,
            sock("10.43.200.10:8787")
        );
    }
}

#[cfg(test)]
mod monitoring_tests {
    use super::*;

    fn load(toml: &str) -> Result<Config, ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        std::fs::write(&path, toml).unwrap();
        Config::load(Some(&path), &[])
    }

    #[test]
    fn monitoring_defaults_are_safe() {
        let m = load("").unwrap().monitoring;
        assert!(m.enabled);
        assert_eq!((m.max_concurrent_checks, m.per_target_concurrency), (64, 2));
        assert!(
            m.allow_targets.is_empty(),
            "internal ranges must be opened explicitly"
        );
        assert!(m.nameservers.is_empty());
        assert_eq!((m.retention_days, m.rollup_retention_days), (7, 400));
        assert_eq!(m.assignment_interval_ms, 10_000);
    }

    #[test]
    fn monitoring_settings_are_parsed_and_validated() {
        let m = load(
            "[monitoring]\nallow_targets = [\"10.0.0.0/8\", \"fd00::/8\"]\nnameservers = [\"10.0.0.53:53\"]\nmax_concurrent_checks = 8\n",
        )
        .unwrap()
        .monitoring;
        assert_eq!(m.allow_targets.len(), 2);
        assert_eq!(m.nameservers, vec!["10.0.0.53:53".parse().unwrap()]);
        for bad in [
            "[monitoring]\nmax_concurrent_checks = 0\n",
            "[monitoring]\nper_target_concurrency = 0\n",
            "[monitoring]\nretention_days = 0\n",
            "[monitoring]\nretention_days = 30\nrollup_retention_days = 10\n",
            "[monitoring]\nassignment_interval_ms = 10\n",
            "[monitoring]\nallow_targets = [\"not a network\"]\n",
        ] {
            assert!(load(bad).is_err(), "{bad}");
        }
    }
}

#[cfg(test)]
mod alerting_tests {
    use super::*;

    fn load_env(toml: &str, env: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        std::fs::write(&path, toml).unwrap();
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::load(Some(&path), &env)
    }

    fn load(toml: &str) -> Result<Config, ConfigError> {
        load_env(toml, &[])
    }

    #[test]
    fn incident_and_notification_defaults() {
        let c = load("").unwrap();
        let i = c.incidents;
        assert_eq!(i.evaluate_ms, 2000);
        assert_eq!(
            (i.confirm_secs, i.resolve_secs, i.reopen_secs),
            (60, 120, 600)
        );
        let n = c.notifications;
        assert!(n.enabled);
        assert_eq!(n.cooldown_secs, 300);
        assert!(n.secrets.is_empty(), "no secret is configured by default");
        assert!(n.smtp.is_none(), "email needs SMTP settings");
    }

    #[test]
    fn incident_settings_are_parsed_and_bounded() {
        let i = load(
            "[incidents]\nevaluate_ms = 500\nconfirm_secs = 5\nresolve_secs = 5\nreopen_secs = 30\n",
        )
        .unwrap()
        .incidents;
        assert_eq!(
            (i.evaluate_ms, i.confirm_secs, i.resolve_secs, i.reopen_secs),
            (500, 5, 5, 30)
        );
        for (bad, expected) in [
            ("evaluate_ms = 0", "incidents.evaluate_ms"),
            ("evaluate_ms = 99", "incidents.evaluate_ms"),
            ("evaluate_ms = 60001", "incidents.evaluate_ms"),
            ("confirm_secs = 0", "incidents.confirm_secs"),
            ("confirm_secs = 3601", "incidents.confirm_secs"),
            ("resolve_secs = 0", "incidents.resolve_secs"),
            ("resolve_secs = 3601", "incidents.resolve_secs"),
            ("reopen_secs = 0", "incidents.reopen_secs"),
            ("reopen_secs = 86401", "incidents.reopen_secs"),
            ("confirm = 5", "unknown field `confirm`"),
        ] {
            let e = load(&format!("[incidents]\n{bad}\n"))
                .unwrap_err()
                .to_string();
            assert!(e.contains(expected), "{bad}: {e}");
        }
    }

    #[test]
    fn notification_settings_are_parsed() {
        let n = load(
            r#"
[notifications]
cooldown_secs = 0
secrets = { ops-slack = "/run/secrets/ops-slack-url", hook_key = "/run/secrets/hook" }

[notifications.smtp]
host = "smtp.example.com"
username = "meshuptime"
password_file = "/run/secrets/smtp-password"
from = "meshuptime <alerts@example.com>"
"#,
        )
        .unwrap()
        .notifications;
        assert_eq!(n.cooldown_secs, 0, "zero turns the cooldown off");
        assert_eq!(
            n.secrets.keys().collect::<Vec<_>>(),
            ["hook_key", "ops-slack"]
        );
        assert_eq!(
            n.secrets["ops-slack"],
            PathBuf::from("/run/secrets/ops-slack-url")
        );
        let smtp = n.smtp.unwrap();
        assert_eq!(smtp.host, "smtp.example.com");
        assert_eq!(smtp.port, 587, "the submission port by default");
        assert_eq!(smtp.security, SmtpSecurity::StartTls);
        assert_eq!(smtp.username.as_deref(), Some("meshuptime"));
        assert_eq!(
            smtp.password_file,
            Some(PathBuf::from("/run/secrets/smtp-password"))
        );
        assert_eq!(smtp.from, "meshuptime <alerts@example.com>");

        let tls = load(
            "[notifications.smtp]\nhost = \"smtp.example.com\"\nport = 465\nsecurity = \"tls\"\nfrom = \"alerts@example.com\"\n",
        )
        .unwrap()
        .notifications
        .smtp
        .unwrap();
        assert_eq!((tls.port, tls.security), (465, SmtpSecurity::Tls));
        assert!(tls.username.is_none() && tls.password_file.is_none());
    }

    #[test]
    fn notification_settings_are_validated() {
        let many: String = (0..65).map(|i| format!("r{i} = \"/s/{i}\"\n")).collect();
        let smtp =
            "[notifications.smtp]\nhost = \"smtp.example.com\"\nfrom = \"alerts@example.com\"\n";
        for (bad, expected) in [
            (
                "[notifications]\ncooldown_secs = 86401\n".to_string(),
                "notifications.cooldown_secs",
            ),
            (
                "[notifications.secrets]\n\"Ops Slack\" = \"/s/x\"\n".to_string(),
                "\"Ops Slack\" is not a ref name",
            ),
            (
                "[notifications.secrets]\n\"-x\" = \"/s/x\"\n".to_string(),
                "\"-x\" is not a ref name",
            ),
            (
                format!("[notifications.secrets]\n{many}"),
                "at most 64 refs",
            ),
            (
                "[notifications.secrets]\nempty = \"\"\n".to_string(),
                "notifications.secrets.empty: the file path is empty",
            ),
            // A user without a password (or the reverse) would only fail at the first send.
            (
                format!("{smtp}username = \"u\"\n"),
                "set together, or neither",
            ),
            (
                format!("{smtp}password_file = \"/s/p\"\n"),
                "set together, or neither",
            ),
            (
                format!("{smtp}username = \"\"\npassword_file = \"/s/p\"\n"),
                "notifications.smtp.username",
            ),
            (
                format!("{smtp}security = \"none\"\n"),
                "notifications.smtp.security",
            ),
            (format!("{smtp}port = 0\n"), "notifications.smtp.port"),
            (format!("{smtp}nope = 1\n"), "nope"),
            (
                "[notifications.smtp]\nhost = \"\"\nfrom = \"alerts@example.com\"\n".to_string(),
                "notifications.smtp.host",
            ),
            (
                "[notifications.smtp]\nhost = \"smtp.example.com\"\nfrom = \"alerts\"\n"
                    .to_string(),
                "notifications.smtp.from",
            ),
            (
                "[notifications.smtp]\nfrom = \"alerts@example.com\"\n".to_string(),
                "notifications.smtp.host",
            ),
        ] {
            let e = load(&bad).unwrap_err().to_string();
            assert!(e.contains(expected), "{bad}: {e}");
        }
    }

    #[test]
    fn alerting_settings_from_the_environment() {
        let c = load_env(
            "",
            &[
                ("MESHUPTIME__INCIDENTS__CONFIRM_SECS", "30"),
                ("MESHUPTIME__NOTIFICATIONS__ENABLED", "false"),
                ("MESHUPTIME__NOTIFICATIONS__COOLDOWN_SECS", "60"),
                (
                    "MESHUPTIME__NOTIFICATIONS__SECRETS__OPS_SLACK",
                    "/run/secrets/ops-slack-url",
                ),
                ("MESHUPTIME__NOTIFICATIONS__SMTP__HOST", "smtp.example.com"),
                ("MESHUPTIME__NOTIFICATIONS__SMTP__PORT", "2525"),
                (
                    "MESHUPTIME__NOTIFICATIONS__SMTP__FROM",
                    "alerts@example.com",
                ),
            ],
        )
        .unwrap();
        assert_eq!(c.incidents.confirm_secs, 30);
        assert!(!c.notifications.enabled);
        assert_eq!(c.notifications.cooldown_secs, 60);
        // Environment keys are lower-cased: a ref set this way uses `_`, never `-`.
        assert_eq!(
            c.notifications.secrets.get("ops_slack"),
            Some(&PathBuf::from("/run/secrets/ops-slack-url"))
        );
        let smtp = c.notifications.smtp.unwrap();
        assert_eq!((smtp.host.as_str(), smtp.port), ("smtp.example.com", 2525));
    }
}

#[cfg(test)]
mod streams_tests {
    use super::*;

    fn load_env(toml: &str, env: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        std::fs::write(&path, toml).unwrap();
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::load(Some(&path), &env)
    }

    fn load(toml: &str) -> Result<Config, ConfigError> {
        load_env(toml, &[])
    }

    #[test]
    fn stream_defaults() {
        let s = load("").unwrap().streams;
        assert_eq!(
            (s.max_streams, s.per_principal()),
            (1000, 100),
            "one caller cannot take every slot"
        );
        assert_eq!(
            (s.lifetime_secs, s.keepalive_secs, s.recheck_secs),
            (3600, 15, 60)
        );
    }

    #[test]
    fn per_principal_defaults_to_at_most_max_streams() {
        let small = load("[streams]\nmax_streams = 50\n").unwrap().streams;
        assert_eq!(
            (small.max_streams, small.per_principal()),
            (50, 50),
            "a small node alone is valid: one caller may hold every slot"
        );
        let large = load("[streams]\nmax_streams = 5000\n").unwrap().streams;
        assert_eq!(large.per_principal(), 100);
        let set = load("[streams]\nmax_streams = 50\nper_principal = 7\n")
            .unwrap()
            .streams;
        assert_eq!(set.per_principal(), 7);
    }

    #[test]
    fn stream_settings_are_parsed_and_bounded() {
        let s = load(
            "[streams]\nmax_streams = 50\nper_principal = 5\nlifetime_secs = 600\nkeepalive_secs = 5\nrecheck_secs = 30\n",
        )
        .unwrap()
        .streams;
        assert_eq!(
            (
                s.max_streams,
                s.per_principal(),
                s.lifetime_secs,
                s.keepalive_secs,
                s.recheck_secs
            ),
            (50, 5, 600, 5, 30)
        );
        for (bad, expected) in [
            ("max_streams = 0", "streams.max_streams"),
            ("max_streams = 100001", "streams.max_streams"),
            ("per_principal = 0", "streams.per_principal"),
            // At most the node's limit.
            (
                "max_streams = 10\nper_principal = 11",
                "streams.per_principal",
            ),
            ("lifetime_secs = 59", "streams.lifetime_secs"),
            ("lifetime_secs = 86401", "streams.lifetime_secs"),
            // Clients count a stream silent for 60 s as lost (the SDK's idle timeout).
            ("keepalive_secs = 0", "streams.keepalive_secs"),
            ("keepalive_secs = 31", "streams.keepalive_secs"),
            ("recheck_secs = 4", "streams.recheck_secs"),
            ("recheck_secs = 601", "streams.recheck_secs"),
            ("max = 5", "unknown field `max`"),
        ] {
            let e = load(&format!("[streams]\n{bad}\n"))
                .unwrap_err()
                .to_string();
            assert!(e.contains(expected), "{bad}: {e}");
        }
    }

    #[test]
    fn stream_settings_from_the_environment() {
        let s = load_env(
            "",
            &[
                ("MESHUPTIME__STREAMS__MAX_STREAMS", "200"),
                ("MESHUPTIME__STREAMS__PER_PRINCIPAL", "20"),
                ("MESHUPTIME__STREAMS__RECHECK_SECS", "30"),
            ],
        )
        .unwrap()
        .streams;
        assert_eq!(
            (s.max_streams, s.per_principal(), s.recheck_secs),
            (200, 20, 30)
        );
    }
}

#[cfg(test)]
mod status_pages_tests {
    use super::*;

    fn load_env(toml: &str, env: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.toml");
        std::fs::write(&path, toml).unwrap();
        let env: Vec<(String, String)> = env
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Config::load(Some(&path), &env)
    }

    fn load(toml: &str) -> Result<Config, ConfigError> {
        load_env(toml, &[])
    }

    fn error(toml: &str) -> String {
        load(toml).unwrap_err().to_string()
    }

    #[test]
    fn status_pages_defaults_and_bounds() {
        let s = load("").unwrap().status_pages;
        assert!(!s.enabled, "an upgrade must not open a public port");
        assert_eq!(s.listen, SocketAddr::from(([0, 0, 0, 0], 8081)));
        assert!(s.hosts.is_empty() && s.trusted_proxies.is_empty());
        assert_eq!((s.default_page(), s.public_origin()), (None, None));
        assert_eq!(s.theme_dir(), None);
        assert_eq!(
            (s.max_concurrency, s.request_timeout_ms),
            (256, 10_000),
            "concurrency and timeout"
        );
        assert_eq!(
            (
                s.max_age_secs,
                s.stale_while_revalidate_secs,
                s.stale_if_error_secs
            ),
            (30, 60, 600)
        );
        assert_eq!((s.rate_limit.per_minute, s.rate_limit.burst), (600, 200));
        // Feeds, and the domain check's own bucket (Task 6).
        assert_eq!(s.feed_max_age_secs, 60);
        assert_eq!((s.domain_check.per_minute, s.domain_check.burst), (120, 60));
        // One field of a table set: the other keeps its own default, not the pages' limit.
        let s = load("[status_pages.domain_check]\nburst = 5\n")
            .unwrap()
            .status_pages;
        assert_eq!((s.domain_check.per_minute, s.domain_check.burst), (120, 5));
        assert_eq!((s.rate_limit.per_minute, s.rate_limit.burst), (600, 200));

        let s = load(
            "[status_pages]\nenabled = true\nhosts = [\"Status.Example.COM.\", \"localhost:8081\"]\n\
             default_page = \"acme\"\npublic_url = \"https://status.example.com/\"\n\
             trusted_proxies = [\"10.0.0.0/8\"]\ntheme_dir = \"/etc/meshuptime/theme\"\n\
             max_concurrency = 10000\nrequest_timeout_ms = 1000\nmax_age_secs = 300\n\
             feed_max_age_secs = 3600\n\
             stale_while_revalidate_secs = 0\nstale_if_error_secs = 86400\n\
             [status_pages.rate_limit]\nper_minute = 100000\nburst = 1\n\
             [status_pages.domain_check]\nper_minute = 1\nburst = 10000\n",
        )
        .unwrap()
        .status_pages;
        assert_eq!(s.feed_max_age_secs, 3600);
        assert_eq!(
            (s.domain_check.per_minute, s.domain_check.burst),
            (1, 10_000)
        );
        // Hosts are normalized as `Host` headers are: lowercase, no port, no trailing dot.
        assert_eq!(s.hosts, ["status.example.com", "localhost"]);
        assert_eq!(s.default_page(), Some("acme"));
        assert_eq!(
            s.public_origin().as_deref(),
            Some("https://status.example.com")
        );
        assert_eq!(
            s.theme_dir(),
            Some(std::path::Path::new("/etc/meshuptime/theme"))
        );
        assert_eq!((s.rate_limit.per_minute, s.rate_limit.burst), (100_000, 1));
        assert_eq!(
            load("[status_pages]\ntheme_dir = \"\"\n")
                .unwrap()
                .status_pages
                .theme_dir(),
            None,
            "empty is unset"
        );

        let twenty_one: Vec<String> = (0..21).map(|n| format!("\"h{n}.example\"")).collect();
        for (bad, expected) in [
            ("max_concurrency = 0", "status_pages.max_concurrency"),
            ("max_concurrency = 10001", "status_pages.max_concurrency"),
            (
                "request_timeout_ms = 999",
                "status_pages.request_timeout_ms",
            ),
            (
                "request_timeout_ms = 60001",
                "status_pages.request_timeout_ms",
            ),
            ("max_age_secs = 9", "status_pages.max_age_secs"),
            ("max_age_secs = 301", "status_pages.max_age_secs"),
            ("feed_max_age_secs = 9", "status_pages.feed_max_age_secs"),
            ("feed_max_age_secs = 3601", "status_pages.feed_max_age_secs"),
            (
                "[status_pages.domain_check]\nper_minute = 0",
                "status_pages.domain_check.per_minute",
            ),
            (
                "[status_pages.domain_check]\nper_minute = 100001",
                "status_pages.domain_check.per_minute",
            ),
            (
                "[status_pages.domain_check]\nburst = 0",
                "status_pages.domain_check.burst",
            ),
            (
                "[status_pages.domain_check]\nburst = 10001",
                "status_pages.domain_check.burst",
            ),
            (
                "[status_pages.domain_check]\nmax = 1",
                "unknown field `max`",
            ),
            (
                "stale_while_revalidate_secs = 3601",
                "status_pages.stale_while_revalidate_secs",
            ),
            (
                "stale_if_error_secs = 86401",
                "status_pages.stale_if_error_secs",
            ),
            (
                "[status_pages.rate_limit]\nper_minute = 0",
                "status_pages.rate_limit.per_minute",
            ),
            (
                "[status_pages.rate_limit]\nper_minute = 100001",
                "status_pages.rate_limit.per_minute",
            ),
            (
                "[status_pages.rate_limit]\nburst = 0",
                "status_pages.rate_limit.burst",
            ),
            (
                "[status_pages.rate_limit]\nburst = 10001",
                "status_pages.rate_limit.burst",
            ),
            (
                &format!("hosts = [{}]", twenty_one.join(",")),
                "status_pages.hosts",
            ),
            ("hosts = [\"*.example.com\"]", "status_pages.hosts"),
            ("hosts = [\"exa mple.com\"]", "status_pages.hosts"),
            ("hosts = [\"\"]", "status_pages.hosts"),
            (
                "hosts = [\"a.example\", \"A.example.\"]",
                "status_pages.hosts",
            ),
            ("default_page = \"api\"", "status_pages.default_page"),
            ("default_page = \"Not A Slug\"", "status_pages.default_page"),
            (
                "public_url = \"status.example.com\"",
                "status_pages.public_url",
            ),
            (
                "public_url = \"https://status.example.com/acme\"",
                "status_pages.public_url",
            ),
            (
                "public_url = \"https://status.example.com/?q=1\"",
                "status_pages.public_url",
            ),
            (
                "public_url = \"ftp://status.example.com\"",
                "status_pages.public_url",
            ),
            (
                "trusted_proxies = [\"nonsense\"]",
                "status_pages.trusted_proxies",
            ),
            ("max = 5", "unknown field `max`"),
        ] {
            let toml = if bad.starts_with('[') {
                format!("{bad}\n")
            } else {
                format!("[status_pages]\n{bad}\n")
            };
            let e = error(&toml);
            assert!(e.contains(expected), "{bad}: {e}");
        }
    }

    #[test]
    fn status_page_lists_come_from_the_environment() {
        let s = load_env(
            "",
            &[
                ("MESHUPTIME__STATUS_PAGES__ENABLED", "true"),
                (
                    "MESHUPTIME__STATUS_PAGES__TRUSTED_PROXIES",
                    "10.0.0.0/8,fd00::/8",
                ),
                (
                    "MESHUPTIME__STATUS_PAGES__HOSTS",
                    "status.example.com,localhost",
                ),
                ("MESHUPTIME__STATUS_PAGES__RATE_LIMIT__PER_MINUTE", "60"),
            ],
        )
        .unwrap()
        .status_pages;
        assert!(s.enabled);
        assert_eq!(s.trusted_proxies.len(), 2);
        assert_eq!(s.hosts, ["status.example.com", "localhost"]);
        assert_eq!(s.rate_limit.per_minute, 60);
    }

    #[test]
    fn the_public_listen_must_differ_from_the_api_and_metrics() {
        for (toml, clash) in [
            (
                "[http]\nlisten = \"0.0.0.0:8081\"\n[status_pages]\nenabled = true\n",
                true,
            ),
            (
                "[http]\nlisten = \"127.0.0.1:9000\"\n[status_pages]\nenabled = true\nlisten = \"0.0.0.0:9000\"\n",
                true,
            ),
            (
                "[metrics]\nlisten = \"0.0.0.0:9464\"\n[status_pages]\nenabled = true\nlisten = \"127.0.0.1:9464\"\n",
                true,
            ),
            // Another address on the same port, or ephemeral ports, do not clash.
            (
                "[http]\nlisten = \"127.0.0.1:9000\"\n[status_pages]\nenabled = true\nlisten = \"127.0.0.2:9000\"\n",
                false,
            ),
            (
                "[http]\nlisten = \"127.0.0.1:0\"\n[metrics]\nlisten = \"127.0.0.1:0\"\n[status_pages]\nenabled = true\nlisten = \"127.0.0.1:0\"\n",
                false,
            ),
            // A listener that is not opened clashes with nothing.
            ("[http]\nlisten = \"0.0.0.0:8081\"\n", false),
        ] {
            match load(toml) {
                Ok(_) => assert!(!clash, "{toml}"),
                Err(e) => {
                    let e = e.to_string();
                    assert!(clash, "{toml}: {e}");
                    assert!(e.contains("status_pages.listen"), "{e}");
                }
            }
        }
    }
}
