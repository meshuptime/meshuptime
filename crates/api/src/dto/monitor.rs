use super::rfc3339;
use meshuptime_application::{MonitorSummary, MonitorView};
use meshuptime_domain::monitor::{
    CheckSpec, DnsCheck, DnsRecordType, HealthPolicy, HealthRule, HealthState, HeartbeatCheck,
    HttpCheck, HttpMethod, MonitorRevision, MonitorSpec, MonitorType, MonitoringPolicy,
    RevisionBody, RevisionKind, TcpCheck, TlsCheck,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

fn default_true() -> bool {
    true
}

/// A monitor's configuration, as written by clients (POST and PUT replace it entirely).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MonitorWrite {
    /// 1–200 characters, no control characters.
    #[schema(min_length = 1, max_length = 200)]
    pub name: String,
    pub check: CheckDto,
    /// How often the check runs.
    #[schema(minimum = 10, maximum = 86400)]
    pub interval_seconds: u32,
    /// Per-attempt timeout; at most `interval_seconds * 1000`.
    #[schema(minimum = 100, maximum = 60000)]
    pub timeout_ms: u32,
    #[serde(default = "default_true")]
    #[schema(default = true)]
    pub enabled: bool,
    /// Which nodes run the monitor. Omitted: `all_eligible` for `heartbeat` monitors and
    /// `round_robin` for the others. Heartbeat monitors are pinged, not checked, so `round_robin`
    /// and `single` are refused for them (422 at `policy.mode`). POST and PUT replace the whole
    /// configuration: a PUT without `policy` sets this default too, whatever the stored policy
    /// was (a stored `all_eligible` HTTP monitor becomes `round_robin`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(nullable = false)]
    pub policy: Option<PolicyDto>,
    /// How the nodes' verdicts combine into the monitor's health.
    #[serde(default)]
    pub health: HealthPolicyDto,
}

/// How per-node verdicts make a monitor down (spec §16). Omitted fields take their defaults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct HealthPolicyDto {
    /// `any` node down, a `majority` (default), `all`, or every node in one of `regions`.
    #[serde(default)]
    pub rule: HealthRuleDto,
    /// The regions the `regions` rule watches (1–20; only with that rule).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regions: Vec<String>,
    /// Consecutive failures before a node calls the target down (1–10, default 2).
    #[serde(default = "two")]
    #[schema(minimum = 1, maximum = 10, default = 2)]
    pub fail_after: u8,
    /// Consecutive successes before a node calls it up again (1–10, default 2).
    #[serde(default = "two")]
    #[schema(minimum = 1, maximum = 10, default = 2)]
    pub recover_after: u8,
    /// Fresh verdicts needed to decide at all (default 1).
    #[serde(default = "one")]
    #[schema(minimum = 1, maximum = 1000, default = 1)]
    pub min_fresh: u16,
    /// How old a verdict may be and still count; default three times the larger of the
    /// interval and 60 s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freshness_seconds: Option<u32>,
}

fn two() -> u8 {
    2
}

fn one() -> u16 {
    1
}

impl Default for HealthPolicyDto {
    fn default() -> Self {
        HealthPolicyDto::from(&HealthPolicy::default())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum HealthRuleDto {
    Any,
    #[default]
    Majority,
    All,
    Regions,
}

impl From<&HealthPolicy> for HealthPolicyDto {
    fn from(h: &HealthPolicy) -> Self {
        HealthPolicyDto {
            rule: match h.rule {
                HealthRule::Any => HealthRuleDto::Any,
                HealthRule::Majority => HealthRuleDto::Majority,
                HealthRule::All => HealthRuleDto::All,
                HealthRule::Regions => HealthRuleDto::Regions,
            },
            regions: h.regions.clone(),
            fail_after: h.fail_after,
            recover_after: h.recover_after,
            min_fresh: h.min_fresh,
            freshness_seconds: h.freshness_secs,
        }
    }
}

impl From<HealthPolicyDto> for HealthPolicy {
    fn from(h: HealthPolicyDto) -> Self {
        HealthPolicy {
            rule: match h.rule {
                HealthRuleDto::Any => HealthRule::Any,
                HealthRuleDto::Majority => HealthRule::Majority,
                HealthRuleDto::All => HealthRule::All,
                HealthRuleDto::Regions => HealthRule::Regions,
            },
            regions: h.regions,
            fail_after: h.fail_after,
            recover_after: h.recover_after,
            min_fresh: h.min_fresh,
            freshness_secs: h.freshness_seconds,
        }
    }
}

/// What the monitor checks. Variants are inline objects so the `type` tag sits in the same
/// schema as the fields (an `allOf` of a closed struct schema and the tag would reject every
/// valid body).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum CheckDto {
    Http {
        /// `http` or `https` URL without credentials.
        #[schema(max_length = 2048)]
        url: String,
        #[serde(default)]
        method: HttpMethodDto,
        /// Accepted status codes; empty means 200–399.
        #[serde(default)]
        #[schema(max_items = 20)]
        expected_status: Vec<u16>,
        /// Extra request headers (at most 20).
        #[serde(default)]
        headers: BTreeMap<String, String>,
        /// Response headers that must be present, each containing the given text (header names
        /// are case-insensitive; an empty value only requires presence; at most 20).
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        expect_headers: BTreeMap<String, String>,
        /// The response body must contain this text (at most 1024 bytes).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schema(max_length = 1024)]
        body_contains: Option<String>,
        #[serde(default = "default_true")]
        #[schema(default = true)]
        follow_redirects: bool,
    },
    Tcp {
        #[schema(max_length = 253)]
        host: String,
        #[schema(minimum = 1)]
        port: u16,
    },
    Dns {
        #[schema(max_length = 253)]
        name: String,
        record_type: DnsRecordTypeDto,
        /// Values that must be present in the answer (at most 20).
        #[serde(default)]
        #[schema(max_items = 20)]
        expected: Vec<String>,
    },
    Tls {
        #[schema(max_length = 253)]
        host: String,
        #[schema(minimum = 1)]
        port: u16,
        /// Fail when the certificate expires in fewer days.
        #[schema(maximum = 3650)]
        min_days_remaining: u32,
    },
    Heartbeat {
        /// How late a heartbeat may be before the monitor fails.
        #[schema(maximum = 604800)]
        grace_seconds: u32,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum HttpMethodDto {
    #[default]
    Get,
    Head,
    Post,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum DnsRecordTypeDto {
    A,
    Aaaa,
    Cname,
    Mx,
    Txt,
    Ns,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum PolicyDto {
    /// One node per check window, rotating through the nodes (the default, except for
    /// heartbeat monitors).
    RoundRobin,
    /// One node, the same node every window.
    Single,
    /// Every eligible node runs it.
    AllEligible,
    /// `per_region` nodes in each listed region.
    Regions {
        regions: Vec<String>,
        per_region: u16,
    },
    /// A fixed number of nodes anywhere.
    Replicated { replicas: u16 },
}

/// A policy's `mode` alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PolicyModeDto {
    RoundRobin,
    Single,
    AllEligible,
    Regions,
    Replicated,
}

impl From<&MonitoringPolicy> for PolicyModeDto {
    fn from(p: &MonitoringPolicy) -> Self {
        match p {
            MonitoringPolicy::RoundRobin => PolicyModeDto::RoundRobin,
            MonitoringPolicy::Single => PolicyModeDto::Single,
            MonitoringPolicy::AllEligible => PolicyModeDto::AllEligible,
            MonitoringPolicy::Regions { .. } => PolicyModeDto::Regions,
            MonitoringPolicy::Replicated { .. } => PolicyModeDto::Replicated,
        }
    }
}

impl From<PolicyDto> for MonitoringPolicy {
    fn from(p: PolicyDto) -> Self {
        match p {
            PolicyDto::AllEligible => MonitoringPolicy::AllEligible,
            PolicyDto::RoundRobin => MonitoringPolicy::RoundRobin,
            PolicyDto::Single => MonitoringPolicy::Single,
            PolicyDto::Regions {
                regions,
                per_region,
            } => MonitoringPolicy::Regions {
                regions,
                per_region,
            },
            PolicyDto::Replicated { replicas } => MonitoringPolicy::Replicated { replicas },
        }
    }
}

impl From<MonitorWrite> for MonitorSpec {
    fn from(w: MonitorWrite) -> Self {
        let check: CheckSpec = w.check.into();
        MonitorSpec {
            name: w.name,
            policy: match w.policy {
                Some(policy) => policy.into(),
                None => MonitoringPolicy::default_for(&check),
            },
            check,
            interval_secs: w.interval_seconds,
            timeout_ms: w.timeout_ms,
            enabled: w.enabled,
            health: w.health.into(),
        }
    }
}

impl From<CheckDto> for CheckSpec {
    fn from(c: CheckDto) -> Self {
        match c {
            CheckDto::Http {
                url,
                method,
                expected_status,
                headers,
                expect_headers,
                body_contains,
                follow_redirects,
            } => CheckSpec::Http(HttpCheck {
                url,
                method: match method {
                    HttpMethodDto::Get => HttpMethod::Get,
                    HttpMethodDto::Head => HttpMethod::Head,
                    HttpMethodDto::Post => HttpMethod::Post,
                },
                expected_status,
                headers,
                expect_headers,
                body_contains,
                follow_redirects,
            }),
            CheckDto::Tcp { host, port } => CheckSpec::Tcp(TcpCheck { host, port }),
            CheckDto::Dns {
                name,
                record_type,
                expected,
            } => CheckSpec::Dns(DnsCheck {
                name,
                record_type: match record_type {
                    DnsRecordTypeDto::A => DnsRecordType::A,
                    DnsRecordTypeDto::Aaaa => DnsRecordType::Aaaa,
                    DnsRecordTypeDto::Cname => DnsRecordType::Cname,
                    DnsRecordTypeDto::Mx => DnsRecordType::Mx,
                    DnsRecordTypeDto::Txt => DnsRecordType::Txt,
                    DnsRecordTypeDto::Ns => DnsRecordType::Ns,
                },
                expected,
            }),
            CheckDto::Tls {
                host,
                port,
                min_days_remaining,
            } => CheckSpec::Tls(TlsCheck {
                host,
                port,
                min_days_remaining,
            }),
            CheckDto::Heartbeat { grace_seconds } => CheckSpec::Heartbeat(HeartbeatCheck {
                grace_secs: grace_seconds,
            }),
        }
    }
}

impl From<&MonitorSpec> for MonitorWrite {
    fn from(s: &MonitorSpec) -> Self {
        MonitorWrite {
            name: s.name.clone(),
            check: match &s.check {
                CheckSpec::Http(h) => CheckDto::Http {
                    url: h.url.clone(),
                    method: match h.method {
                        HttpMethod::Get => HttpMethodDto::Get,
                        HttpMethod::Head => HttpMethodDto::Head,
                        HttpMethod::Post => HttpMethodDto::Post,
                    },
                    expected_status: h.expected_status.clone(),
                    headers: h.headers.clone(),
                    expect_headers: h.expect_headers.clone(),
                    body_contains: h.body_contains.clone(),
                    follow_redirects: h.follow_redirects,
                },
                CheckSpec::Tcp(t) => CheckDto::Tcp {
                    host: t.host.clone(),
                    port: t.port,
                },
                CheckSpec::Dns(d) => CheckDto::Dns {
                    name: d.name.clone(),
                    record_type: match d.record_type {
                        DnsRecordType::A => DnsRecordTypeDto::A,
                        DnsRecordType::Aaaa => DnsRecordTypeDto::Aaaa,
                        DnsRecordType::Cname => DnsRecordTypeDto::Cname,
                        DnsRecordType::Mx => DnsRecordTypeDto::Mx,
                        DnsRecordType::Txt => DnsRecordTypeDto::Txt,
                        DnsRecordType::Ns => DnsRecordTypeDto::Ns,
                    },
                    expected: d.expected.clone(),
                },
                CheckSpec::Tls(t) => CheckDto::Tls {
                    host: t.host.clone(),
                    port: t.port,
                    min_days_remaining: t.min_days_remaining,
                },
                CheckSpec::Heartbeat(h) => CheckDto::Heartbeat {
                    grace_seconds: h.grace_secs,
                },
            },
            interval_seconds: s.interval_secs,
            timeout_ms: s.timeout_ms,
            enabled: s.enabled,
            policy: Some(match &s.policy {
                MonitoringPolicy::AllEligible => PolicyDto::AllEligible,
                MonitoringPolicy::RoundRobin => PolicyDto::RoundRobin,
                MonitoringPolicy::Single => PolicyDto::Single,
                MonitoringPolicy::Regions {
                    regions,
                    per_region,
                } => PolicyDto::Regions {
                    regions: regions.clone(),
                    per_region: *per_region,
                },
                MonitoringPolicy::Replicated { replicas } => PolicyDto::Replicated {
                    replicas: *replicas,
                },
            }),
            health: HealthPolicyDto::from(&s.health),
        }
    }
}

/// A domain validation path in API field names (`interval_secs` → `interval_seconds`).
pub fn api_path(domain_path: &str) -> String {
    domain_path
        .split('.')
        .map(|segment| match segment {
            "interval_secs" => "interval_seconds",
            "grace_secs" => "grace_seconds",
            "freshness_secs" => "freshness_seconds",
            "starts_at_ms" => "starts_at",
            "ends_at_ms" => "ends_at",
            other => other,
        })
        .collect::<Vec<_>>()
        .join(".")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MonitorStatus {
    Active,
    Deleted,
    /// Written by a newer build; read-only here.
    Unsupported,
    /// The current configuration fails this build's validation (rules differ between
    /// versions); this node cannot run it. Replace it with a PUT.
    Unreadable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RevisionKindDto {
    Create,
    Update,
    Delete,
    Unknown,
}

/// One immutable revision of a monitor's configuration.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct RevisionRef {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    /// Ordering clock (ms); a child's clock is always greater than its parent's.
    pub clock: i64,
    pub kind: RevisionKindDto,
    pub created_at: String,
    /// The node that accepted the write.
    pub author_node_id: Uuid,
}

impl From<&MonitorRevision> for RevisionRef {
    fn from(r: &MonitorRevision) -> Self {
        RevisionRef {
            id: r.revision_id.as_uuid(),
            parent_id: r.parent.map(|p| p.as_uuid()),
            clock: r.clock.0,
            kind: match r.kind {
                RevisionKind::Create => RevisionKindDto::Create,
                RevisionKind::Update => RevisionKindDto::Update,
                RevisionKind::Delete => RevisionKindDto::Delete,
                RevisionKind::Unknown => RevisionKindDto::Unknown,
            },
            created_at: rfc3339(r.created_at),
            author_node_id: r.author.node_id.as_uuid(),
        }
    }
}

/// A monitor as the serving node currently sees it. The spec fields are absent when the
/// current revision was written by a newer build (`status = unsupported`).
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct MonitorResponse {
    pub id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check: Option<CheckDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub interval_seconds: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<PolicyDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health: Option<HealthPolicyDto>,
    pub status: MonitorStatus,
    pub read_only: bool,
    /// The current revision; send its id in `If-Match` to update safely.
    pub revision: RevisionRef,
    /// Concurrent edits from other nodes that lost to `revision` (resolve with a PUT).
    pub conflicts: Vec<RevisionRef>,
    pub created_at: String,
    /// Why this node cannot use the current configuration (status `unreadable`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unreadable_reason: Option<String>,
}

impl From<&MonitorView> for MonitorResponse {
    fn from(v: &MonitorView) -> Self {
        let spec = v.head.spec().map(MonitorWrite::from);
        let status = match &v.head.body {
            RevisionBody::Spec { .. } => MonitorStatus::Active,
            RevisionBody::Tombstone => MonitorStatus::Deleted,
            RevisionBody::Unsupported { .. } => MonitorStatus::Unsupported,
            RevisionBody::Unreadable { .. } => MonitorStatus::Unreadable,
        };
        let unreadable_reason = match &v.head.body {
            RevisionBody::Unreadable { reason, .. } => Some(reason.clone()),
            _ => None,
        };
        MonitorResponse {
            id: v.identity.monitor_id.as_uuid(),
            name: spec.as_ref().map(|s| s.name.clone()),
            check: spec.as_ref().map(|s| s.check.clone()),
            interval_seconds: spec.as_ref().map(|s| s.interval_seconds),
            timeout_ms: spec.as_ref().map(|s| s.timeout_ms),
            enabled: spec.as_ref().map(|s| s.enabled),
            policy: spec.as_ref().and_then(|s| s.policy.clone()),
            health: spec.map(|s| s.health),
            status,
            read_only: v.read_only,
            revision: RevisionRef::from(&v.head),
            conflicts: v.conflicts.iter().map(RevisionRef::from).collect(),
            created_at: rfc3339(v.identity.created_at),
            unreadable_reason,
        }
    }
}

/// A revision in a monitor's history.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct RevisionResponse {
    #[serde(flatten)]
    pub revision: RevisionRef,
    pub author_principal: String,
    /// The configuration this revision set (absent for deletes and newer-build revisions).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec: Option<MonitorWrite>,
    /// Set when this build cannot read the revision's configuration.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec_version: Option<u32>,
}

impl From<&MonitorRevision> for RevisionResponse {
    fn from(r: &MonitorRevision) -> Self {
        RevisionResponse {
            revision: RevisionRef::from(r),
            author_principal: r.author.principal.as_str().to_string(),
            spec: r.spec().map(MonitorWrite::from),
            spec_version: match &r.body {
                RevisionBody::Unsupported { spec_version, .. }
                | RevisionBody::Unreadable { spec_version, .. } => Some(*spec_version),
                _ => None,
            },
        }
    }
}

/// Live monitors by health, as this node computes it now (the states of `GET /monitors/{id}/health`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct HealthCounts {
    pub operational: u32,
    pub degraded: u32,
    pub down: u32,
    pub unknown: u32,
    pub maintenance: u32,
    pub paused: u32,
}

/// Counts over the live monitors (deleted ones excluded), from this node's replica.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct MonitorSummaryResponse {
    pub total: u32,
    pub enabled: u32,
    pub disabled: u32,
    /// Monitors whose `conflicts` is not empty.
    pub conflicted: u32,
    /// Every type (`http`, `tcp`, `dns`, `tls`, `heartbeat`), with 0 for those with no monitor.
    pub by_type: BTreeMap<String, u32>,
    pub by_health: HealthCounts,
}

impl From<&MonitorSummary> for MonitorSummaryResponse {
    fn from(s: &MonitorSummary) -> Self {
        let health = |state| s.by_health.get(&state).copied().unwrap_or(0);
        MonitorSummaryResponse {
            total: s.total,
            enabled: s.enabled,
            disabled: s.disabled,
            conflicted: s.conflicted,
            by_type: MonitorType::ALL
                .iter()
                .map(|t| {
                    (
                        t.as_str().to_string(),
                        s.by_type.get(t).copied().unwrap_or(0),
                    )
                })
                .collect(),
            by_health: HealthCounts {
                operational: health(HealthState::Operational),
                degraded: health(HealthState::Degraded),
                down: health(HealthState::Down),
                unknown: health(HealthState::Unknown),
                maintenance: health(HealthState::Maintenance),
                paused: health(HealthState::Paused),
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct MonitorPage {
    pub items: Vec<MonitorResponse>,
    /// Pass as `cursor` to get the next page; absent on the last page.
    pub next_cursor: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct RevisionPage {
    pub items: Vec<RevisionResponse>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListMonitorsQuery {
    /// Page size, 1–200 (default 50).
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page.
    pub cursor: Option<String>,
    /// Only monitors of this check type (`http`, `tcp`, `dns`, `tls`, `heartbeat`).
    #[serde(rename = "type")]
    #[param(rename = "type")]
    pub monitor_type: Option<String>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct HistoryQuery {
    /// Page size, 1–200 (default 50).
    pub limit: Option<u32>,
    pub cursor: Option<String>,
}
