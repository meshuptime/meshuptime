//! Monitor specification: what to check, how often, and where.
//!
//! The spec is stored as canonical JSON (`spec_json`) inside immutable revisions, so its
//! serialization is part of the persistence contract: field order, tags and casing below
//! must only ever change additively (new optional fields / new variants with a bumped
//! `SPEC_VERSION_CURRENT`).

use crate::ids::SpecHash;
use crate::monitor::health::{HealthPolicy, HealthRule};
use garde::Validate;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

/// Version of the spec JSON layout written by this build.
pub const SPEC_VERSION_CURRENT: u32 = 3;
pub const MONITOR_NAME_MAX_CHARS: usize = 200;
/// Upper bound for canonical spec JSON, in bytes. Keeps every revision write far below
/// Corrosion's 8 KiB broadcast chunk (upstream #628, ADR-0004).
pub const SPEC_JSON_MAX_BYTES: usize = 4096;
pub const MIN_INTERVAL_SECS: u32 = 10;
pub const MAX_INTERVAL_SECS: u32 = 86_400;
pub const MIN_TIMEOUT_MS: u32 = 100;
pub const MAX_TIMEOUT_MS: u32 = 60_000;
pub const MAX_HEADERS: usize = 20;
pub const MAX_BODY_CONTAINS_BYTES: usize = 1024;
pub const MAX_DNS_EXPECTED: usize = 20;
pub const MAX_HOST_CHARS: usize = 253;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct MonitorSpec {
    #[garde(length(chars, min = 1, max = 200), custom(no_control_chars))]
    pub name: String,
    #[garde(dive)]
    pub check: CheckSpec,
    #[garde(range(min = 10, max = 86_400))]
    pub interval_secs: u32,
    #[garde(range(min = 100, max = 60_000))]
    pub timeout_ms: u32,
    #[garde(skip)]
    pub enabled: bool,
    #[garde(dive)]
    #[serde(default = "MonitoringPolicy::stored_default")]
    pub policy: MonitoringPolicy,
    /// How per-node verdicts combine into health (spec version 2; omitted when default).
    #[garde(skip)]
    #[serde(default, skip_serializing_if = "HealthPolicy::is_default")]
    pub health: HealthPolicy,
}

/// The oldest spec layout that can represent `spec`: specs with the default health policy
/// serialize exactly as version 1 did, so builds from before version 2 can still read them.
/// The one-runner policy modes need version 3.
pub fn required_spec_version(spec: &MonitorSpec) -> u32 {
    if spec.policy.one_runner() {
        return 3;
    }
    let header_assertions =
        matches!(&spec.check, CheckSpec::Http(h) if !h.expect_headers.is_empty());
    if spec.health.is_default() && !header_assertions {
        1
    } else {
        2
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CheckSpec {
    Http(#[garde(dive)] HttpCheck),
    Tcp(#[garde(dive)] TcpCheck),
    Dns(#[garde(dive)] DnsCheck),
    Tls(#[garde(dive)] TlsCheck),
    Heartbeat(#[garde(dive)] HeartbeatCheck),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct HttpCheck {
    #[garde(custom(http_url))]
    pub url: String,
    #[garde(skip)]
    #[serde(default)]
    pub method: HttpMethod,
    /// Accepted status codes; empty means 200–399.
    #[garde(length(max = 20), inner(range(min = 100, max = 599)))]
    #[serde(default)]
    pub expected_status: Vec<u16>,
    /// Request headers to send.
    #[garde(length(max = 20), custom(http_headers))]
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// Response headers that must be present, each containing the given text (case-insensitive
    /// names; an empty value only requires presence). Spec version 2; omitted when empty.
    #[garde(length(max = 20), custom(http_headers))]
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub expect_headers: BTreeMap<String, String>,
    #[garde(length(bytes, min = 1, max = 1024))]
    #[serde(default)]
    pub body_contains: Option<String>,
    #[garde(skip)]
    #[serde(default = "default_true")]
    pub follow_redirects: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HttpMethod {
    #[default]
    Get,
    Head,
    Post,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct TcpCheck {
    #[garde(custom(host_name))]
    pub host: String,
    #[garde(range(min = 1))]
    pub port: u16,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct DnsCheck {
    #[garde(custom(host_name))]
    pub name: String,
    #[garde(skip)]
    pub record_type: DnsRecordType,
    #[garde(length(max = 20), inner(length(chars, min = 1, max = 255)))]
    #[serde(default)]
    pub expected: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DnsRecordType {
    A,
    Aaaa,
    Cname,
    Mx,
    Txt,
    Ns,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct TlsCheck {
    #[garde(custom(host_name))]
    pub host: String,
    #[garde(range(min = 1))]
    pub port: u16,
    #[garde(range(max = 3650))]
    pub min_days_remaining: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
pub struct HeartbeatCheck {
    /// Seconds a heartbeat may be late before the monitor is considered failing.
    #[garde(range(max = 604_800))]
    pub grace_secs: u32,
}

/// Where a monitor runs (spec §14). Scheduling arrives in Phase 3; this milestone only
/// validates and stores the policy.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum MonitoringPolicy {
    AllEligible,
    /// One node per check window, rotating through the placement rank (spec version 3).
    RoundRobin,
    /// One node, the same one every window (spec version 3).
    Single,
    Regions {
        #[garde(length(min = 1, max = 20), inner(length(chars, min = 1, max = 64)))]
        regions: Vec<String>,
        #[garde(range(min = 1, max = 100))]
        per_region: u16,
    },
    Replicated {
        #[garde(range(min = 1, max = 1000))]
        replicas: u16,
    },
}

impl MonitoringPolicy {
    /// What a spec with no `policy` key means: specs stored by older builds ran everywhere.
    pub fn stored_default() -> Self {
        MonitoringPolicy::AllEligible
    }

    /// Whether exactly one node checks each window.
    pub fn one_runner(&self) -> bool {
        matches!(
            self,
            MonitoringPolicy::RoundRobin | MonitoringPolicy::Single
        )
    }

    /// The policy of a monitor written through the API without one. Heartbeat monitors are
    /// pinged, never checked by a node: `all_eligible`, since a one-runner mode would only
    /// force spec version 3 on them, which older builds cannot read (they would refuse the
    /// pings). Every other check: `round_robin`.
    pub fn default_for(check: &CheckSpec) -> Self {
        match check {
            CheckSpec::Heartbeat(_) => MonitoringPolicy::AllEligible,
            _ => MonitoringPolicy::RoundRobin,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MonitorType {
    Http,
    Tcp,
    Dns,
    Tls,
    Heartbeat,
}

impl MonitorType {
    pub const ALL: [MonitorType; 5] =
        [Self::Http, Self::Tcp, Self::Dns, Self::Tls, Self::Heartbeat];

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Tcp => "tcp",
            Self::Dns => "dns",
            Self::Tls => "tls",
            Self::Heartbeat => "heartbeat",
        }
    }
}

impl fmt::Display for MonitorType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown monitor type {0:?}")]
pub struct UnknownMonitorType(pub String);

impl FromStr for MonitorType {
    type Err = UnknownMonitorType;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|t| t.as_str() == s)
            .ok_or_else(|| UnknownMonitorType(s.to_string()))
    }
}

impl CheckSpec {
    pub fn monitor_type(&self) -> MonitorType {
        match self {
            Self::Http(_) => MonitorType::Http,
            Self::Tcp(_) => MonitorType::Tcp,
            Self::Dns(_) => MonitorType::Dns,
            Self::Tls(_) => MonitorType::Tls,
            Self::Heartbeat(_) => MonitorType::Heartbeat,
        }
    }
}

/// One failed validation rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation {
    /// Dotted field path, e.g. `check.url`; `spec` for whole-spec rules.
    pub path: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("monitor spec is invalid: {} violation(s)", .0.len())]
pub struct SpecViolations(pub Vec<Violation>);

/// Deterministic JSON for a spec: struct field order plus sorted maps. This exact string is
/// what gets hashed and persisted.
pub fn canonical_json(spec: &MonitorSpec) -> String {
    // Serialization of these plain data types cannot fail (no non-string map keys, no
    // fallible Serialize impls); an empty string would fail every downstream check loudly.
    serde_json::to_string(spec).unwrap_or_default()
}

/// SHA-256 of canonical spec JSON, lowercase hex.
pub fn spec_hash(canonical: &str) -> SpecHash {
    SpecHash::from_digest_hex(hex::encode(Sha256::digest(canonical.as_bytes())))
}

/// Validate every rule; returns all violations, not just the first.
pub fn validate_spec(spec: &MonitorSpec) -> Result<(), SpecViolations> {
    let mut violations = Vec::new();
    if let Err(report) = spec.validate() {
        for (path, error) in report.iter() {
            violations.push(Violation {
                path: normalize_path(&path.to_string()),
                message: error.message().to_string(),
            });
        }
    }
    if u64::from(spec.timeout_ms) > u64::from(spec.interval_secs) * 1000 {
        violations.push(Violation {
            path: "timeout_ms".to_string(),
            message: "must not exceed interval_secs (in milliseconds)".to_string(),
        });
    }
    if matches!(spec.check, CheckSpec::Heartbeat(_)) && spec.policy.one_runner() {
        violations.push(Violation {
            path: "policy.mode".to_string(),
            message: "heartbeat monitors are pinged, not checked: round_robin and single do \
                      not apply to them (use all_eligible)"
                .to_string(),
        });
    }
    validate_health(spec, &mut violations);
    let size = canonical_json(spec).len();
    if size > SPEC_JSON_MAX_BYTES {
        violations.push(Violation {
            path: "spec".to_string(),
            message: format!(
                "serialized spec is {size} bytes; the limit is {SPEC_JSON_MAX_BYTES} bytes"
            ),
        });
    }
    if violations.is_empty() {
        Ok(())
    } else {
        Err(SpecViolations(violations))
    }
}

/// Reject health settings the placement can never satisfy.
fn validate_policy_health(spec: &MonitorSpec, add: &mut impl FnMut(&str, &str)) {
    let h = &spec.health;
    if spec.policy.one_runner() {
        if h.rule == HealthRule::Regions {
            add(
                "rule",
                "the regions rule needs a policy that runs in several regions",
            );
        }
        if h.min_fresh > 1 {
            add(
                "min_fresh",
                "one-runner policies produce one verdict at a time; use 1",
            );
        }
        return;
    }
    let runners = match &spec.policy {
        MonitoringPolicy::Replicated { replicas } => Some(usize::from(*replicas)),
        MonitoringPolicy::Regions {
            regions,
            per_region,
        } => Some(regions.len() * usize::from(*per_region)),
        _ => None,
    };
    if let Some(runners) = runners
        && usize::from(h.min_fresh) > runners
    {
        add("min_fresh", "more fresh verdicts than the policy has nodes");
    }
    if let MonitoringPolicy::Regions { regions, .. } = &spec.policy
        && h.rule == HealthRule::Regions
        && h.regions.iter().any(|r| !regions.contains(r))
    {
        add(
            "regions",
            "every health region must be one of policy.regions",
        );
    }
}

fn validate_health(spec: &MonitorSpec, violations: &mut Vec<Violation>) {
    let h = &spec.health;
    let mut add = |path: &str, message: &str| {
        violations.push(Violation {
            path: format!("health.{path}"),
            message: message.to_string(),
        });
    };
    if !(1..=10).contains(&h.fail_after) {
        add("fail_after", "must be between 1 and 10");
    }
    if !(1..=10).contains(&h.recover_after) {
        add("recover_after", "must be between 1 and 10");
    }
    if !(1..=1000).contains(&h.min_fresh) {
        add("min_fresh", "must be between 1 and 1000");
    }
    match h.rule {
        HealthRule::Regions => {
            if h.regions.is_empty() || h.regions.len() > 20 {
                add("regions", "the regions rule needs 1 to 20 regions");
            }
            if h.regions
                .iter()
                .any(|r| r.is_empty() || r.chars().count() > 64 || r.chars().any(char::is_control))
            {
                add("regions", "each region is 1 to 64 printable characters");
            }
        }
        _ => {
            if !h.regions.is_empty() {
                add("regions", "only the regions rule takes regions");
            }
        }
    }
    validate_policy_health(spec, &mut add);
    // Verdicts are refreshed about once per refresh period (and each interval): a shorter
    // window would make healthy rows look stale between refreshes.
    let shortest = spec
        .interval_secs
        .max(crate::monitor::health::PROBE_STATE_REFRESH_SECS)
        + spec.interval_secs;
    if let Some(secs) = h.freshness_secs
        && (secs < shortest || secs > 7 * 24 * 3600)
    {
        add(
            "freshness_secs",
            &format!(
                "must be at least {shortest} (60 s or the interval, plus the interval) and at most 7 days"
            ),
        );
    }
}

/// garde reports tuple-variant hops (`check[0].url`, `check.0.url`) and collection indices;
/// API clients see the serialized shape, where newtype variants are flattened.
fn normalize_path(raw: &str) -> String {
    raw.split('.')
        .filter(|seg| !seg.is_empty() && !seg.chars().all(|c| c.is_ascii_digit()))
        .map(|seg| match seg.find('[') {
            Some(i)
                if seg[i..]
                    .trim_end_matches(']')
                    .trim_start_matches('[')
                    .chars()
                    .all(|c| c.is_ascii_digit()) =>
            {
                &seg[..i]
            }
            _ => seg,
        })
        .filter(|seg| !seg.is_empty())
        .collect::<Vec<_>>()
        .join(".")
}

fn no_control_chars(value: &str, _ctx: &()) -> garde::Result {
    if value.chars().any(char::is_control) {
        return Err(garde::Error::new("must not contain control characters"));
    }
    Ok(())
}

fn http_url(value: &str, _ctx: &()) -> garde::Result {
    let url =
        url::Url::parse(value).map_err(|e| garde::Error::new(format!("not a valid URL: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(garde::Error::new("scheme must be http or https"));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(garde::Error::new("URL must include a host"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(garde::Error::new(
            "credentials in URLs are not allowed; use headers",
        ));
    }
    if value.len() > 2048 {
        return Err(garde::Error::new("URL must be at most 2048 bytes"));
    }
    Ok(())
}

fn host_name(value: &str, _ctx: &()) -> garde::Result {
    if value.is_empty() || value.chars().count() > MAX_HOST_CHARS {
        return Err(garde::Error::new("host must be 1-253 characters"));
    }
    if value
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || c == '/')
    {
        return Err(garde::Error::new(
            "host must not contain whitespace, control characters or '/'",
        ));
    }
    Ok(())
}

/// RFC 9110 field-name `tchar`s.
fn is_tchar(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c)
}

fn http_headers(value: &BTreeMap<String, String>, _ctx: &()) -> garde::Result {
    for (name, v) in value {
        if name.is_empty() || name.len() > 128 || !name.chars().all(is_tchar) {
            return Err(garde::Error::new(format!("invalid header name {name:?}")));
        }
        if v.len() > 1024 || !v.chars().all(|c| c == '\t' || (' '..='~').contains(&c)) {
            return Err(garde::Error::new(format!(
                "header {name:?} value must be printable ASCII (max 1024 bytes)"
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::BTreeMap;

    pub(crate) fn sample_spec() -> MonitorSpec {
        http_spec("https://example.com/health")
    }

    #[test]
    fn v1_specs_read_with_default_health() {
        let v1 = r#"{"name":"a","check":{"type":"tcp","host":"example.com","port":443},"interval_secs":60,"timeout_ms":1000,"enabled":true}"#;
        let spec: MonitorSpec = serde_json::from_str(v1).unwrap();
        assert_eq!(spec.health, HealthPolicy::default());
        assert_eq!(required_spec_version(&spec), 1);
        // Default health is not serialized: existing specs keep their canonical form and hash.
        assert!(!canonical_json(&spec).contains("health"));
        let mut custom = spec.clone();
        custom.health.rule = HealthRule::Any;
        assert_eq!(required_spec_version(&custom), 2);
        assert!(canonical_json(&custom).contains(r#""rule":"any""#));
        let back: MonitorSpec = serde_json::from_str(&canonical_json(&custom)).unwrap();
        assert_eq!(back, custom);
    }

    fn with_policy(policy: MonitoringPolicy) -> MonitorSpec {
        let mut spec = sample_spec();
        spec.policy = policy;
        spec
    }

    fn has_path(spec: &MonitorSpec, path: &str) -> bool {
        validate_spec(spec).is_err_and(|e| e.0.iter().any(|v| v.path == path))
    }

    #[test]
    fn one_runner_policies_need_spec_v3() {
        assert_eq!(SPEC_VERSION_CURRENT, 3);
        for policy in [MonitoringPolicy::RoundRobin, MonitoringPolicy::Single] {
            assert!(policy.one_runner());
            let spec = with_policy(policy);
            assert_eq!(required_spec_version(&spec), 3);
            assert!(validate_spec(&spec).is_ok());
            let back: MonitorSpec = serde_json::from_str(&canonical_json(&spec)).unwrap();
            assert_eq!(back, spec);
        }
        assert!(
            canonical_json(&with_policy(MonitoringPolicy::RoundRobin))
                .contains(r#""mode":"round_robin""#)
        );
        assert!(!MonitoringPolicy::AllEligible.one_runner());
        assert_eq!(required_spec_version(&sample_spec()), 1);
    }

    #[test]
    fn stored_spec_without_policy_reads_all_eligible() {
        let v1 = r#"{"name":"a","check":{"type":"tcp","host":"example.com","port":443},"interval_secs":60,"timeout_ms":1000,"enabled":true}"#;
        let spec: MonitorSpec = serde_json::from_str(v1).unwrap();
        assert_eq!(spec.policy, MonitoringPolicy::AllEligible);
    }

    #[test]
    fn the_api_default_depends_on_the_check() {
        assert_eq!(
            MonitoringPolicy::default_for(&sample_spec().check),
            MonitoringPolicy::RoundRobin
        );
        let heartbeat = CheckSpec::Heartbeat(HeartbeatCheck { grace_secs: 60 });
        assert_eq!(
            MonitoringPolicy::default_for(&heartbeat),
            MonitoringPolicy::AllEligible
        );
    }

    #[test]
    fn heartbeat_monitors_refuse_one_runner_policies() {
        for policy in [MonitoringPolicy::RoundRobin, MonitoringPolicy::Single] {
            let mut spec = with_policy(policy);
            spec.check = CheckSpec::Heartbeat(HeartbeatCheck { grace_secs: 60 });
            assert!(has_path(&spec, "policy.mode"), "{:?}", validate_spec(&spec));
        }
        let mut spec = with_policy(MonitoringPolicy::AllEligible);
        spec.check = CheckSpec::Heartbeat(HeartbeatCheck { grace_secs: 60 });
        assert!(validate_spec(&spec).is_ok());
        assert_eq!(required_spec_version(&spec), 1);
    }

    #[test]
    fn one_runner_rejects_regions_rule_and_min_fresh_above_one() {
        for policy in [MonitoringPolicy::RoundRobin, MonitoringPolicy::Single] {
            let mut spec = with_policy(policy.clone());
            spec.health.rule = HealthRule::Regions;
            spec.health.regions = vec!["eu".into()];
            assert!(has_path(&spec, "health.rule"), "{policy:?}");
            let mut spec = with_policy(policy.clone());
            spec.health.min_fresh = 2;
            assert!(has_path(&spec, "health.min_fresh"), "{policy:?}");
        }
    }

    #[test]
    fn unmeetable_multi_runner_health_is_rejected() {
        let mut spec = with_policy(MonitoringPolicy::Replicated { replicas: 2 });
        spec.health.min_fresh = 3;
        assert!(has_path(&spec, "health.min_fresh"));
        spec.health.min_fresh = 2;
        assert!(validate_spec(&spec).is_ok());

        let mut spec = with_policy(MonitoringPolicy::Regions {
            regions: vec!["eu".into()],
            per_region: 1,
        });
        spec.health.rule = HealthRule::Regions;
        spec.health.regions = vec!["us".into()];
        assert!(has_path(&spec, "health.regions"));
        spec.health.regions = vec!["eu".into()];
        assert!(validate_spec(&spec).is_ok());
    }

    #[test]
    fn response_header_assertions_need_spec_version_2() {
        let mut spec = sample_spec();
        assert!(!canonical_json(&spec).contains("expect_headers"));
        if let CheckSpec::Http(h) = &mut spec.check {
            h.expect_headers
                .insert("content-type".into(), "application/json".into());
        }
        assert_eq!(required_spec_version(&spec), 2);
        assert!(validate_spec(&spec).is_ok());
        let back: MonitorSpec = serde_json::from_str(&canonical_json(&spec)).unwrap();
        assert_eq!(back, spec);
        if let CheckSpec::Http(h) = &mut spec.check {
            h.expect_headers.insert("bad name".into(), "x".into());
        }
        assert!(validate_spec(&spec).is_err());
    }

    #[test]
    fn health_policy_is_validated() {
        let mut spec = sample_spec();
        spec.health.rule = HealthRule::Regions;
        assert!(
            validate_spec(&spec).is_err(),
            "regions rule without regions"
        );
        spec.health.regions = vec!["eu".into()];
        assert!(validate_spec(&spec).is_ok());
        spec.health.rule = HealthRule::Majority;
        assert!(
            validate_spec(&spec).is_err(),
            "regions listed for a rule that ignores them"
        );
        let mut spec = sample_spec();
        spec.health.fail_after = 0;
        assert!(validate_spec(&spec).is_err());
        let mut spec = sample_spec();
        spec.health.freshness_secs = Some(5);
        assert!(
            validate_spec(&spec).is_err(),
            "freshness shorter than the interval"
        );
        // Verdicts are refreshed about once a minute: a window shorter than that plus one
        // interval would make healthy rows look stale between refreshes.
        spec.interval_secs = 60;
        spec.health.freshness_secs = Some(100);
        assert!(
            validate_spec(&spec).is_err(),
            "shorter than refresh + interval"
        );
        spec.health.freshness_secs = Some(120);
        assert!(validate_spec(&spec).is_ok());
    }

    fn http_check(url: &str) -> HttpCheck {
        HttpCheck {
            url: url.to_string(),
            method: HttpMethod::Get,
            expected_status: vec![],
            headers: BTreeMap::new(),
            expect_headers: Default::default(),
            body_contains: None,
            follow_redirects: true,
        }
    }

    fn http_spec(url: &str) -> MonitorSpec {
        MonitorSpec {
            name: "api health".to_string(),
            check: CheckSpec::Http(http_check(url)),
            interval_secs: 60,
            timeout_ms: 5_000,
            enabled: true,
            policy: MonitoringPolicy::AllEligible,
            health: HealthPolicy::default(),
        }
    }

    fn spec_with_headers(pairs: [(&str, &str); 2]) -> MonitorSpec {
        let mut s = http_spec("https://example.com");
        if let CheckSpec::Http(h) = &mut s.check {
            for (k, v) in pairs {
                h.headers.insert(k.to_string(), v.to_string());
            }
        }
        s
    }

    fn paths(e: &SpecViolations) -> Vec<&str> {
        e.0.iter().map(|v| v.path.as_str()).collect()
    }

    #[test]
    fn valid_specs_of_every_kind_pass() {
        let mut specs = vec![http_spec("https://example.com/health")];
        for check in [
            CheckSpec::Tcp(TcpCheck {
                host: "db.internal".into(),
                port: 5432,
            }),
            CheckSpec::Dns(DnsCheck {
                name: "example.com".into(),
                record_type: DnsRecordType::Aaaa,
                expected: vec!["2001:db8::1".into()],
            }),
            CheckSpec::Tls(TlsCheck {
                host: "example.com".into(),
                port: 443,
                min_days_remaining: 14,
            }),
            CheckSpec::Heartbeat(HeartbeatCheck { grace_secs: 300 }),
        ] {
            let mut s = http_spec("https://x.y");
            s.check = check;
            specs.push(s);
        }
        for s in specs {
            assert_eq!(
                validate_spec(&s).map_err(|e| paths(&e).join(",")),
                Ok(()),
                "{s:?}"
            );
        }
    }

    #[test]
    fn non_http_scheme_rejected_with_path() {
        let e = validate_spec(&http_spec("ftp://x")).unwrap_err();
        assert!(paths(&e).contains(&"check.url"), "{:?}", paths(&e));
        let e = validate_spec(&http_spec("not a url")).unwrap_err();
        assert!(paths(&e).contains(&"check.url"));
    }

    #[test]
    fn name_limit_is_200_chars_not_bytes() {
        let mut s = http_spec("https://a.b");
        s.name = "é".repeat(200);
        assert!(validate_spec(&s).is_ok());
        s.name = "é".repeat(201);
        assert!(paths(&validate_spec(&s).unwrap_err()).contains(&"name"));
        s.name = String::new();
        assert!(validate_spec(&s).is_err());
    }

    #[test]
    fn spec_size_limit_counts_bytes_not_chars() {
        let mut s = http_spec("https://a.b");
        s.name = "😀".repeat(200); // 200 chars, 800 bytes
        if let CheckSpec::Http(h) = &mut s.check {
            h.body_contains = Some("😀".repeat(256)); // 256 chars, 1024 bytes
            for i in 0..20 {
                h.headers.insert(format!("x-h{i:02}"), "v".repeat(100));
            }
        }
        let json = canonical_json(&s);
        assert!(
            json.chars().count() <= 4096 && json.len() > 4096,
            "fixture must straddle the limit: {} chars, {} bytes",
            json.chars().count(),
            json.len()
        );
        let e = validate_spec(&s).unwrap_err();
        assert!(
            e.0.iter()
                .any(|v| v.path == "spec" && v.message.contains("4096")),
            "{:?}",
            e.0
        );
    }

    #[test]
    fn timeout_must_not_exceed_interval() {
        let mut s = http_spec("https://a.b");
        s.interval_secs = 10;
        s.timeout_ms = 10_000;
        assert!(validate_spec(&s).is_ok());
        s.timeout_ms = 10_001;
        assert!(paths(&validate_spec(&s).unwrap_err()).contains(&"timeout_ms"));
    }

    #[test]
    fn interval_and_timeout_ranges_are_enforced() {
        let mut s = http_spec("https://a.b");
        s.interval_secs = 9;
        assert!(paths(&validate_spec(&s).unwrap_err()).contains(&"interval_secs"));
        s.interval_secs = 86_401;
        assert!(validate_spec(&s).is_err());
        s.interval_secs = 60;
        s.timeout_ms = 99;
        assert!(paths(&validate_spec(&s).unwrap_err()).contains(&"timeout_ms"));
    }

    #[test]
    fn header_injection_is_rejected() {
        let s = spec_with_headers([("x-ok", "fine"), ("x-bad", "a\r\nInjected: yes")]);
        assert!(paths(&validate_spec(&s).unwrap_err()).contains(&"check.headers"));
        let s = spec_with_headers([("x-ok", "fine"), ("bad name", "v")]);
        assert!(validate_spec(&s).is_err());
    }

    #[test]
    fn host_with_whitespace_or_empty_is_rejected() {
        let mut s = http_spec("https://a.b");
        s.check = CheckSpec::Tcp(TcpCheck {
            host: "bad host".into(),
            port: 80,
        });
        assert!(paths(&validate_spec(&s).unwrap_err()).contains(&"check.host"));
        s.check = CheckSpec::Tcp(TcpCheck {
            host: "ok.host".into(),
            port: 0,
        });
        assert!(paths(&validate_spec(&s).unwrap_err()).contains(&"check.port"));
    }

    #[test]
    fn canonical_json_is_order_independent_and_hash_is_sha256_hex() {
        let a = spec_with_headers([("b", "2"), ("a", "1")]);
        let b = spec_with_headers([("a", "1"), ("b", "2")]);
        assert_eq!(canonical_json(&a), canonical_json(&b));
        // sha256("abc"), FIPS 180-2 test vector.
        assert_eq!(
            spec_hash("abc").as_str(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn canonical_json_uses_tagged_snake_case_shapes() {
        let mut s = http_spec("https://a.b/");
        s.check = CheckSpec::Tcp(TcpCheck {
            host: "h".into(),
            port: 1,
        });
        assert_eq!(
            canonical_json(&s),
            r#"{"name":"api health","check":{"type":"tcp","host":"h","port":1},"interval_secs":60,"timeout_ms":5000,"enabled":true,"policy":{"mode":"all_eligible"}}"#
        );
    }

    #[test]
    fn sql_metacharacters_are_plain_data() {
        let mut s = http_spec("https://a.b");
        s.name = "x'; DROP TABLE monitors; --\"".into();
        assert!(validate_spec(&s).is_ok());
        let back: MonitorSpec = serde_json::from_str(&canonical_json(&s)).unwrap();
        assert_eq!(back.name, s.name);
    }

    #[test]
    fn unknown_fields_are_rejected_when_decoding() {
        let json = r#"{"name":"n","check":{"type":"tcp","host":"h","port":1,"extra":1},"interval_secs":60,"timeout_ms":5000,"enabled":true,"policy":{"mode":"all_eligible"}}"#;
        assert!(serde_json::from_str::<MonitorSpec>(json).is_err());
    }

    #[test]
    fn monitor_type_matches_check() {
        assert_eq!(
            http_spec("https://a.b").check.monitor_type(),
            MonitorType::Http
        );
        assert_eq!(MonitorType::Heartbeat.as_str(), "heartbeat");
        assert_eq!("dns".parse::<MonitorType>().unwrap(), MonitorType::Dns);
        assert!("icmp".parse::<MonitorType>().is_err());
    }
}
