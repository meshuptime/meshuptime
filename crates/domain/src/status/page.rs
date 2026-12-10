//! A status page: the canonical JSON of a `status_page` config document (design D1, D2).
//!
//! A page is one document of at most [`MAX_DOC_BYTES`] bytes, so one event (with its identity
//! row) fits one replicated batch. Validation reports every violation at once, with dotted
//! paths (`sections.0.components.2.name`); the document's own size is one more violation, at
//! `page`, because the per-field limits alone allow more than the document holds.

use crate::config_doc::MAX_DOC_BYTES;
use crate::ids::{ConfigDocId, MonitorId};
use crate::monitor::{SpecViolations, Violation};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

/// Live pages per install (checked on create against this node's view; 409 `limit-reached`).
pub const MAX_STATUS_PAGES: usize = 200;
pub const MAX_SECTIONS: usize = 20;
/// Components per page, over all its sections.
pub const MAX_COMPONENTS: usize = 50;
pub const MAX_DOMAINS: usize = 5;
pub const MAX_TITLE_CHARS: usize = 100;
pub const MAX_DESCRIPTION_CHARS: usize = 500;
pub const MAX_HOME_URL_CHARS: usize = 300;
pub const MAX_UPTIME_DAYS: u16 = 90;
pub const DEFAULT_UPTIME_DAYS: u16 = 90;
pub const MAX_SECTION_NAME_CHARS: usize = 60;
pub const MAX_COMPONENT_NAME_CHARS: usize = 60;
pub const SLUG_PATTERN: &str = "^[a-z0-9][a-z0-9-]{1,62}$";
pub const MIN_SLUG_LEN: usize = 2;
pub const MAX_SLUG_LEN: usize = 63;
/// A hostname's length, normalized (without the trailing dot).
pub const MAX_HOSTNAME_LEN: usize = 253;
const MAX_LABEL_LEN: usize = 63;
/// The shape of a hostname as a client may send it (any case, one optional trailing dot): at
/// least two dot-separated labels of 1-63 ASCII letters, digits and hyphens, none starting or
/// ending with a hyphen. A necessary condition, published in the API schema: the last label
/// must also not be all digits, the name is at most [`MAX_HOSTNAME_LEN`] characters, and
/// `localhost` and the names under it are refused.
pub const HOSTNAME_PATTERN: &str = r"^([A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.)+[A-Za-z0-9]([A-Za-z0-9-]{0,61}[A-Za-z0-9])?\.?$";
/// Slugs the public listener's own routes use.
pub const RESERVED_SLUGS: [&str; 8] = [
    "api",
    "admin",
    "assets",
    "docs",
    "events",
    "feeds",
    "static",
    "well-known",
];

/// A page's path segment: `^[a-z0-9][a-z0-9-]{1,62}$`, not one of [`RESERVED_SLUGS`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Slug(String);

impl Slug {
    pub fn parse(s: &str) -> Result<Slug, String> {
        let b = s.as_bytes();
        let shaped = (MIN_SLUG_LEN..=MAX_SLUG_LEN).contains(&b.len())
            && matches!(b[0], b'a'..=b'z' | b'0'..=b'9')
            && b[1..]
                .iter()
                .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'));
        if !shaped {
            return Err(format!("must match {SLUG_PATTERN}"));
        }
        if RESERVED_SLUGS.contains(&s) {
            return Err(format!(
                "{s:?} is reserved (reserved slugs: {})",
                RESERVED_SLUGS.join(", ")
            ));
        }
        Ok(Slug(s.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Slug {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        Slug::parse(&s)
    }
}

impl From<Slug> for String {
    fn from(s: Slug) -> String {
        s.0
    }
}

impl fmt::Display for Slug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A public DNS name a page is served at, normalized: lowercase, without a trailing dot.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Hostname(String);

const LABEL_RULE: &str =
    "each label must be 1-63 letters, digits or hyphens, not starting or ending with a hyphen";

/// A host as a `Host` header, a URL authority or a configured host carries it, normalized for
/// comparison (F18): lowercase, without a port, without one trailing dot. This is the one
/// normalizer of page domains, the public listener's `Host` and `status_pages.hosts`. Nothing
/// is validated: the result may be no valid name at all. An IPv6 literal keeps its brackets.
pub fn normalize_host(raw: &str) -> String {
    let host = match raw.strip_prefix('[') {
        Some(rest) => rest.find(']').map_or(raw, |end| &raw[..end + 2]),
        None => match raw.rsplit_once(':') {
            Some((name, port))
                if !name.contains(':') && port.bytes().all(|b| b.is_ascii_digit()) =>
            {
                name
            }
            _ => raw,
        },
    };
    let lower = host.to_ascii_lowercase();
    match lower.strip_suffix('.') {
        Some(name) => name.to_string(),
        None => lower,
    }
}

impl Hostname {
    /// Normalizes ([`normalize_host`]; a port is refused first), then checks: ASCII LDH labels
    /// of 1-63 characters, at least two of them, at most 253 characters, a last label that is
    /// not all digits, and not `localhost` or a name under it.
    pub fn parse(raw: &str) -> Result<Hostname, String> {
        if !raw.is_ascii() {
            return Err("not ASCII: use the punycode (xn--) form".into());
        }
        if raw.contains('*') {
            return Err("wildcards are not allowed".into());
        }
        if raw.contains(':') {
            return Err("must not have a port".into());
        }
        let name = normalize_host(raw);
        if name.is_empty() {
            return Err("must not be empty".into());
        }
        if name.len() > MAX_HOSTNAME_LEN {
            return Err(format!("must be at most {MAX_HOSTNAME_LEN} characters"));
        }
        let labels: Vec<&str> = name.split('.').collect();
        let ldh = |l: &&str| {
            let b = l.as_bytes();
            (1..=MAX_LABEL_LEN).contains(&b.len())
                && b[0] != b'-'
                && b[b.len() - 1] != b'-'
                && b.iter()
                    .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'-'))
        };
        if !labels.iter().all(ldh) {
            return Err(LABEL_RULE.into());
        }
        if labels.len() < 2 {
            return Err("must have at least two labels, like status.example.com".into());
        }
        if labels
            .last()
            .is_some_and(|l| l.bytes().all(|c| c.is_ascii_digit()))
        {
            return Err(
                "the last label must not be all digits: an IP address is not a domain".into(),
            );
        }
        if labels.last() == Some(&"localhost") {
            return Err("localhost is not a public domain".into());
        }
        Ok(Hostname(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Hostname {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        Hostname::parse(&s)
    }
}

impl From<Hostname> for String {
    fn from(h: Hostname) -> String {
        h.0
    }
}

impl fmt::Display for Hostname {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One monitor shown on a page, under a display name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Component {
    pub monitor_id: MonitorId,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Section {
    pub name: String,
    pub components: Vec<Component>,
}

/// The JSON of a `status_page` document. Fields serialize in this order and empty optional
/// fields are left out; [`StatusPageSpec::parse_canonical`] accepts only those bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusPageSpec {
    pub slug: Slug,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home_url: Option<String>,
    /// `false`: a draft, never served publicly (design D3).
    pub public: bool,
    /// Days of uptime bars, 0-90; 0 hides them.
    pub uptime_days: u16,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub domains: Vec<Hostname>,
    pub sections: Vec<Section>,
}

/// A page as a client sends it: the slug and domains are still text, so a request with a bad
/// slug still learns everything else that is wrong with it. Its fields serialize exactly as
/// [`StatusPageSpec`]'s do, which is how the size of a page that does not parse is measured.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct StatusPageInput {
    pub slug: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_url: Option<String>,
    pub public: bool,
    pub uptime_days: u16,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub domains: Vec<String>,
    pub sections: Vec<Section>,
}

fn violation(path: impl Into<String>, message: impl Into<String>) -> Violation {
    Violation {
        path: path.into(),
        message: message.into(),
    }
}

fn plain_text(s: &str, max: usize) -> bool {
    let n = s.chars().count();
    (1..=max).contains(&n) && !s.chars().any(char::is_control)
}

fn check_url(raw: &str) -> Result<(), String> {
    let n = raw.chars().count();
    if n == 0 || n > MAX_HOME_URL_CHARS {
        return Err(format!("must be 1-{MAX_HOME_URL_CHARS} characters"));
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("must not contain whitespace or control characters".into());
    }
    let url = url::Url::parse(raw).map_err(|_| "must be an absolute URL".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("the scheme must be http or https".into());
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err("must have a host".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("must not carry credentials".into());
    }
    if url.fragment().is_some() {
        return Err("must not have a fragment".into());
    }
    Ok(())
}

/// Every rule but the slug's and each hostname's own, which their types check. `domains` are
/// the normalized names, or why one does not parse.
#[allow(clippy::too_many_arguments)]
fn check(
    slug: Result<(), String>,
    title: &str,
    description: &str,
    home_url: Option<&str>,
    uptime_days: u16,
    domains: &[Result<String, String>],
    sections: &[Section],
    json_len: usize,
) -> Result<(), SpecViolations> {
    let mut v = Vec::new();
    if let Err(m) = slug {
        v.push(violation("slug", m));
    }
    if !plain_text(title, MAX_TITLE_CHARS) {
        v.push(violation(
            "title",
            format!("must be 1-{MAX_TITLE_CHARS} characters without control characters"),
        ));
    }
    if description.chars().count() > MAX_DESCRIPTION_CHARS
        || description.chars().any(|c| c.is_control() && c != '\n')
    {
        v.push(violation(
            "description",
            format!(
                "must be at most {MAX_DESCRIPTION_CHARS} characters; a line break is the only control character allowed"
            ),
        ));
    }
    if let Some(Err(m)) = home_url.map(check_url) {
        v.push(violation("home_url", m));
    }
    if uptime_days > MAX_UPTIME_DAYS {
        v.push(violation(
            "uptime_days",
            format!("must be 0-{MAX_UPTIME_DAYS}"),
        ));
    }
    if domains.len() > MAX_DOMAINS {
        v.push(violation(
            "domains",
            format!("at most {MAX_DOMAINS} domains"),
        ));
    }
    for (i, d) in domains.iter().enumerate() {
        match d {
            Err(m) => v.push(violation(format!("domains.{i}"), m.clone())),
            Ok(name) => {
                if let Some(first) = domains[..i]
                    .iter()
                    .position(|e| e.as_ref().is_ok_and(|e| e == name))
                {
                    v.push(violation(
                        format!("domains.{i}"),
                        format!("{name} is already domains.{first}"),
                    ));
                }
            }
        }
    }
    if sections.is_empty() || sections.len() > MAX_SECTIONS {
        v.push(violation(
            "sections",
            format!("1-{MAX_SECTIONS} sections required"),
        ));
    }
    let components: usize = sections.iter().map(|s| s.components.len()).sum();
    if components > MAX_COMPONENTS {
        v.push(violation(
            "sections",
            format!("at most {MAX_COMPONENTS} components in all; this page has {components}"),
        ));
    }
    let mut shown: Vec<(MonitorId, usize, usize)> = Vec::new();
    for (s, section) in sections.iter().enumerate() {
        if !plain_text(&section.name, MAX_SECTION_NAME_CHARS) {
            v.push(violation(
                format!("sections.{s}.name"),
                format!("must be 1-{MAX_SECTION_NAME_CHARS} characters without control characters"),
            ));
        }
        if section.components.is_empty() {
            v.push(violation(
                format!("sections.{s}.components"),
                "a section needs at least one component",
            ));
        }
        for (c, component) in section.components.iter().enumerate() {
            if !plain_text(&component.name, MAX_COMPONENT_NAME_CHARS) {
                v.push(violation(
                    format!("sections.{s}.components.{c}.name"),
                    format!(
                        "must be 1-{MAX_COMPONENT_NAME_CHARS} characters without control characters"
                    ),
                ));
            }
            match shown.iter().find(|(m, ..)| *m == component.monitor_id) {
                Some((_, s0, c0)) => v.push(violation(
                    format!("sections.{s}.components.{c}.monitor_id"),
                    format!("this monitor is already shown at sections.{s0}.components.{c0}"),
                )),
                None => shown.push((component.monitor_id, s, c)),
            }
        }
    }
    if json_len > MAX_DOC_BYTES {
        v.push(violation(
            "page",
            format!(
                "the page is {json_len} bytes; at most {MAX_DOC_BYTES}: shorten names or split it into two pages"
            ),
        ));
    }
    if v.is_empty() {
        Ok(())
    } else {
        Err(SpecViolations(v))
    }
}

impl StatusPageInput {
    /// The page, with its domains normalized, or every violation.
    pub fn into_spec(mut self) -> Result<StatusPageSpec, SpecViolations> {
        let slug = Slug::parse(&self.slug);
        let hosts: Vec<Result<Hostname, String>> =
            self.domains.iter().map(|d| Hostname::parse(d)).collect();
        // Measured as it would be stored: normalized names where they parse.
        for (raw, host) in self.domains.iter_mut().zip(&hosts) {
            if let Ok(h) = host {
                *raw = h.as_str().to_string();
            }
        }
        let json_len = serde_json::to_string(&self).map_or(usize::MAX, |j| j.len());
        let names: Vec<Result<String, String>> = hosts
            .iter()
            .map(|h| {
                h.as_ref()
                    .map(|h| h.as_str().to_string())
                    .map_err(Clone::clone)
            })
            .collect();
        check(
            slug.as_ref().map(|_| ()).map_err(Clone::clone),
            &self.title,
            &self.description,
            self.home_url.as_deref(),
            self.uptime_days,
            &names,
            &self.sections,
            json_len,
        )?;
        let (Ok(slug), Ok(domains)) = (slug, hosts.into_iter().collect::<Result<Vec<_>, _>>())
        else {
            // `check` reported both.
            return Err(SpecViolations(vec![violation("page", "invalid page")]));
        };
        Ok(StatusPageSpec {
            slug,
            title: self.title,
            description: self.description,
            home_url: self.home_url,
            public: self.public,
            uptime_days: self.uptime_days,
            domains,
            sections: self.sections,
        })
    }
}

impl StatusPageSpec {
    /// Every rule, all violations at once.
    pub fn validate(&self) -> Result<(), SpecViolations> {
        let domains: Vec<Result<String, String>> = self
            .domains
            .iter()
            .map(|d| Ok(d.as_str().to_string()))
            .collect();
        check(
            Ok(()),
            &self.title,
            &self.description,
            self.home_url.as_deref(),
            self.uptime_days,
            &domains,
            &self.sections,
            serde_json::to_string(self).map_or(usize::MAX, |j| j.len()),
        )
    }

    /// The one byte sequence stored for this page. Fails rather than produce a value
    /// `parse_canonical` would reject.
    pub fn canonical_json(&self) -> Result<String, SpecViolations> {
        self.validate()?;
        serde_json::to_string(self)
            .map_err(|e| SpecViolations(vec![violation("page", e.to_string())]))
    }

    /// Accepts only what `canonical_json` produces.
    pub fn parse_canonical(json: &str) -> Result<StatusPageSpec, String> {
        if json.len() > MAX_DOC_BYTES {
            return Err(format!("a page is at most {MAX_DOC_BYTES} bytes"));
        }
        let spec: StatusPageSpec =
            serde_json::from_str(json).map_err(|e| format!("not a valid status page: {e}"))?;
        spec.validate().map_err(|e| {
            e.0.iter()
                .map(|v| format!("{}: {}", v.path, v.message))
                .collect::<Vec<_>>()
                .join("; ")
        })?;
        if serde_json::to_string(&spec).ok().as_deref() != Some(json) {
            return Err("not in canonical form".into());
        }
        Ok(spec)
    }

    /// Every component, with its section and position.
    pub fn components(&self) -> impl Iterator<Item = (usize, usize, &Component)> {
        self.sections.iter().enumerate().flat_map(|(s, section)| {
            section
                .components
                .iter()
                .enumerate()
                .map(move |(c, component)| (s, c, component))
        })
    }
}

/// A component's public id: `hex(SHA-256("meshuptime/status-component/v1\0" ‖ page ‖
/// monitor)[..8])`, over the ids' 16 bytes each. Stable for a monitor on a page, and it does
/// not reveal the monitor id.
pub fn component_id(page: ConfigDocId, monitor: MonitorId) -> String {
    let mut hash = Sha256::new();
    hash.update(b"meshuptime/status-component/v1\0");
    hash.update(page.as_uuid().as_bytes());
    hash.update(monitor.as_uuid().as_bytes());
    hex::encode(&hash.finalize()[..8])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_doc::MAX_DOC_BYTES;
    use crate::ids::{ConfigDocId, MonitorId};
    use uuid::Uuid;

    fn monitor(n: u128) -> MonitorId {
        MonitorId::from_uuid(Uuid::from_u128(n))
    }

    fn component(n: u128, name: &str) -> Component {
        Component {
            monitor_id: monitor(n),
            name: name.into(),
        }
    }

    fn input() -> StatusPageInput {
        StatusPageInput {
            slug: "status".into(),
            title: "Acme status".into(),
            description: "How our services are doing.\nUpdated live.".into(),
            home_url: Some("https://acme.example/".into()),
            public: true,
            uptime_days: 90,
            domains: vec!["status.acme.example".into()],
            sections: vec![
                Section {
                    name: "API".into(),
                    components: vec![component(1, "REST API"), component(2, "Webhooks")],
                },
                Section {
                    name: "Website".into(),
                    components: vec![component(3, "Dashboard")],
                },
            ],
        }
    }

    fn paths(e: &SpecViolations) -> Vec<&str> {
        e.0.iter().map(|v| v.path.as_str()).collect()
    }

    fn violations(i: StatusPageInput) -> Vec<String> {
        match i.into_spec() {
            Ok(_) => Vec::new(),
            Err(e) => paths(&e).into_iter().map(str::to_string).collect(),
        }
    }

    #[test]
    fn page_specs_validate_every_field_and_round_trip() {
        let spec = input().into_spec().unwrap();
        assert_eq!(spec.slug.as_str(), "status");
        let json = spec.canonical_json().unwrap();
        assert_eq!(StatusPageSpec::parse_canonical(&json).unwrap(), spec);
        // Field order, and empty optional fields left out.
        let bare = StatusPageInput {
            description: String::new(),
            home_url: None,
            domains: vec![],
            uptime_days: 0,
            ..input()
        }
        .into_spec()
        .unwrap();
        let bare_json = bare.canonical_json().unwrap();
        assert!(
            bare_json.starts_with(r#"{"slug":"status","title":"Acme status","public":true,"uptime_days":0,"sections":["#),
            "{bare_json}"
        );
        assert_eq!(StatusPageSpec::parse_canonical(&bare_json).unwrap(), bare);

        // Only the bytes canonical_json writes parse back.
        let reordered = json.replacen(
            r#"{"slug":"status","title":"Acme status""#,
            r#"{"title":"Acme status","slug":"status""#,
            1,
        );
        assert_ne!(reordered, json);
        for bad in [
            reordered,
            json.replacen(':', ": ", 1),
            json.replacen('{', r#"{"extra":1,"#, 1),
            bare_json.replacen(r#""public""#, r#""description":"","public""#, 1),
            json.replacen("status.acme.example", "Status.acme.example", 1),
            json.replacen("Acme status", "", 1),
            "x".repeat(MAX_DOC_BYTES + 1),
        ] {
            assert!(StatusPageSpec::parse_canonical(&bad).is_err(), "{bad}");
        }

        // Every limit, at the boundary and one past it.
        let ok = |f: &dyn Fn(&mut StatusPageInput)| {
            let mut i = input();
            f(&mut i);
            violations(i)
        };
        assert!(ok(&|i| i.title = "é".repeat(MAX_TITLE_CHARS)).is_empty());
        assert_eq!(
            ok(&|i| i.title = "é".repeat(MAX_TITLE_CHARS + 1)),
            ["title"]
        );
        assert_eq!(ok(&|i| i.title = String::new()), ["title"]);
        assert_eq!(ok(&|i| i.title = "a\tb".into()), ["title"]);
        assert!(ok(&|i| i.description = "é".repeat(MAX_DESCRIPTION_CHARS)).is_empty());
        assert_eq!(
            ok(&|i| i.description = "é".repeat(MAX_DESCRIPTION_CHARS + 1)),
            ["description"]
        );
        assert_eq!(ok(&|i| i.description = "a\rb".into()), ["description"]);
        assert!(
            ok(&|i| i.home_url = Some(format!(
                "https://acme.example/{}",
                "a".repeat(MAX_HOME_URL_CHARS - 21)
            )))
            .is_empty()
        );
        assert_eq!(
            ok(&|i| i.home_url = Some(format!(
                "https://acme.example/{}",
                "a".repeat(MAX_HOME_URL_CHARS - 20)
            ))),
            ["home_url"]
        );
        for bad in [
            "",
            "acme.example",
            "ftp://acme.example/",
            "https://user:pw@acme.example/",
            "https://acme.example/#top",
            "https://acme.example/a b",
            "https://",
            "mailto:ops@acme.example",
        ] {
            assert_eq!(
                ok(&|i| i.home_url = Some(bad.into())),
                ["home_url"],
                "{bad}"
            );
        }
        assert!(ok(&|i| i.uptime_days = MAX_UPTIME_DAYS).is_empty());
        assert_eq!(
            ok(&|i| i.uptime_days = MAX_UPTIME_DAYS + 1),
            ["uptime_days"]
        );
        assert!(
            ok(&|i| i.domains = (0..MAX_DOMAINS)
                .map(|n| format!("s{n}.acme.example"))
                .collect())
            .is_empty()
        );
        assert_eq!(
            ok(&|i| i.domains = (0..=MAX_DOMAINS)
                .map(|n| format!("s{n}.acme.example"))
                .collect()),
            ["domains"]
        );
        assert_eq!(
            ok(&|i| i.domains = vec!["a.example".into(), "localhost".into()]),
            ["domains.1"]
        );
        assert_eq!(ok(&|i| i.sections = vec![]), ["sections"]);
        assert_eq!(
            ok(&|i| i.sections = (0..=MAX_SECTIONS as u128)
                .map(|n| Section {
                    name: format!("s{n}"),
                    components: vec![component(n + 1, "c")],
                })
                .collect()),
            ["sections"]
        );
        assert!(ok(&|i| i.sections[0].name = "é".repeat(MAX_SECTION_NAME_CHARS)).is_empty());
        assert_eq!(
            ok(&|i| i.sections[0].name = "é".repeat(MAX_SECTION_NAME_CHARS + 1)),
            ["sections.0.name"]
        );
        assert_eq!(
            ok(&|i| i.sections[1].components.clear()),
            ["sections.1.components"]
        );
        assert!(
            ok(&|i| i.sections[1].components[0].name = "é".repeat(MAX_COMPONENT_NAME_CHARS))
                .is_empty()
        );
        assert_eq!(
            ok(&|i| i.sections[1].components[0].name = "é".repeat(MAX_COMPONENT_NAME_CHARS + 1)),
            ["sections.1.components.0.name"]
        );
        assert_eq!(
            ok(&|i| i.sections[1].components[0].name = String::new()),
            ["sections.1.components.0.name"]
        );
        // A monitor appears once per page.
        assert_eq!(
            ok(&|i| i.sections[1].components[0].monitor_id = monitor(1)),
            ["sections.1.components.0.monitor_id"]
        );
        // 50 components in all, however they are split.
        let many = |n: u128| -> Vec<Section> {
            (0..n)
                .collect::<Vec<_>>()
                .chunks(10)
                .enumerate()
                .map(|(s, chunk)| Section {
                    name: format!("s{s}"),
                    components: chunk.iter().map(|&c| component(c + 1, "c")).collect(),
                })
                .collect()
        };
        assert!(ok(&|i| i.sections = many(MAX_COMPONENTS as u128)).is_empty());
        assert_eq!(
            ok(&|i| i.sections = many(MAX_COMPONENTS as u128 + 1)),
            ["sections"]
        );

        // Every violation at once, in field order.
        let all = StatusPageInput {
            slug: "API".into(),
            title: String::new(),
            description: "\u{7}".into(),
            home_url: Some("nope".into()),
            public: false,
            uptime_days: 91,
            domains: vec!["example".into(), "a.example".into(), "A.example.".into()],
            sections: vec![
                Section {
                    name: String::new(),
                    components: vec![],
                },
                Section {
                    name: "ok".into(),
                    components: vec![component(1, ""), component(1, "dup")],
                },
            ],
        };
        assert_eq!(
            violations(all),
            [
                "slug",
                "title",
                "description",
                "home_url",
                "uptime_days",
                "domains.0",
                "domains.2",
                "sections.0.name",
                "sections.0.components",
                "sections.1.components.0.name",
                "sections.1.components.1.monitor_id",
            ]
        );
    }

    #[test]
    fn a_page_over_the_document_budget_names_its_size() {
        let name = "n".repeat(MAX_COMPONENT_NAME_CHARS);
        let mut i = input();
        i.sections = (0..5)
            .map(|s| Section {
                name: name.clone(),
                components: (0..10).map(|c| component(s * 10 + c + 1, &name)).collect(),
            })
            .collect();
        // Within every per-field limit, over the document's.
        let mut ok = i.clone();
        ok.sections.truncate(1);
        assert!(ok.into_spec().is_ok());
        let e = i.clone().into_spec().unwrap_err();
        assert_eq!(paths(&e), ["page"]);
        // The size is the canonical JSON's, as it would be stored.
        let mut domains_free = i.clone();
        domains_free.domains = vec!["status.acme.example".into()];
        let size = serde_json::to_string(&domains_free).unwrap().len();
        assert!(size > MAX_DOC_BYTES);
        assert_eq!(
            e.0[0].message,
            format!(
                "the page is {size} bytes; at most 4096: shorten names or split it into two pages"
            )
        );
    }

    #[test]
    fn reserved_slugs_and_bad_hostnames_are_refused() {
        assert_eq!(
            RESERVED_SLUGS,
            [
                "api",
                "admin",
                "assets",
                "docs",
                "events",
                "feeds",
                "static",
                "well-known"
            ]
        );
        for reserved in RESERVED_SLUGS {
            let e = Slug::parse(reserved).unwrap_err();
            assert!(e.contains("reserved"), "{reserved}: {e}");
        }
        for good in ["ab", "status", "a-b", "0day", "ab-", &"a".repeat(63)] {
            assert_eq!(Slug::parse(good).unwrap().as_str(), good);
        }
        for bad in [
            "",
            "a",
            "-ab",
            "Ab",
            "a_b",
            "a.b",
            "ab ",
            &"a".repeat(64),
            "é",
        ] {
            assert!(Slug::parse(bad).is_err(), "{bad}");
        }
        // The slug deserializes only when valid.
        assert!(serde_json::from_str::<Slug>("\"api\"").is_err());
        assert!(serde_json::from_str::<Slug>("\"status\"").is_ok());

        let label = "a".repeat(63);
        let long = [label.as_str(); 4].join(".");
        assert_eq!(long.len(), 255);
        for good in [
            "status.example.com",
            "a.b",
            "xn--bcher-kva.example",
            "1a.example",
            &format!("{label}.example"),
        ] {
            assert_eq!(Hostname::parse(good).unwrap().as_str(), good);
        }
        for bad in [
            "",
            ".",
            "example",
            "localhost",
            "LocalHost.",
            "api.localhost",
            "1.2.3.4",
            "example.123",
            "*.example.com",
            "a*.example.com",
            "exa mple.com",
            "-a.example.com",
            "a-.example.com",
            "a..example.com",
            ".example.com",
            "example.com..",
            "example.com:8080",
            "a_b.example.com",
            &format!("a{label}.example"),
            &long,
        ] {
            assert!(Hostname::parse(bad).is_err(), "{bad:?}");
        }
        let unicode = Hostname::parse("bücher.example").unwrap_err();
        assert!(
            unicode.contains("use the punycode (xn--) form"),
            "{unicode}"
        );
        // Deserializing never accepts what parse refuses.
        assert!(serde_json::from_str::<Hostname>("\"localhost\"").is_err());
    }

    #[test]
    fn hostnames_are_normalized() {
        assert_eq!(
            Hostname::parse("Status.Example.COM.").unwrap().as_str(),
            "status.example.com"
        );
        assert_eq!(
            Hostname::parse("XN--BCHER-KVA.example").unwrap().as_str(),
            "xn--bcher-kva.example"
        );
        // One trailing dot, not two.
        assert!(Hostname::parse("example.com..").is_err());
        // The page stores the normalized name, and two spellings of one name are one domain.
        let mut i = input();
        i.domains = vec!["Status.Acme.Example.".into()];
        let spec = i.clone().into_spec().unwrap();
        assert_eq!(spec.domains[0].as_str(), "status.acme.example");
        assert!(
            spec.canonical_json()
                .unwrap()
                .contains("\"status.acme.example\"")
        );
        i.domains = vec!["status.acme.example".into(), "STATUS.acme.example.".into()];
        let e = i.into_spec().unwrap_err();
        assert_eq!(paths(&e), ["domains.1"]);
        assert!(e.0[0].message.contains("domains.0"), "{}", e.0[0].message);
    }

    #[test]
    fn hosts_are_normalized_one_way_everywhere() {
        // `Host` headers, URL authorities and configured hosts: lowercase, no port, one
        // trailing dot removed. Nothing is validated.
        for (raw, normalized) in [
            ("Status.Example.COM", "status.example.com"),
            ("status.example.com.", "status.example.com"),
            ("status.example.com:8081", "status.example.com"),
            ("Status.Example.com.:443", "status.example.com"),
            ("localhost:8081", "localhost"),
            ("LOCALHOST", "localhost"),
            ("10.0.0.5:8081", "10.0.0.5"),
            ("[::1]:8081", "[::1]"),
            ("[2001:DB8::1]", "[2001:db8::1]"),
            ("example.com..", "example.com."),
            ("exa mple.com", "exa mple.com"),
            ("example.com:http", "example.com:http"),
            ("", ""),
        ] {
            assert_eq!(normalize_host(raw), normalized, "{raw:?}");
        }
        // The page's domains go through the same normalizer, and still refuse a port.
        assert_eq!(
            Hostname::parse("Status.Example.COM.").unwrap().as_str(),
            normalize_host("Status.Example.COM.:8081")
        );
        let port = Hostname::parse("status.example.com:8081").unwrap_err();
        assert!(port.contains("port"), "{port}");
    }

    #[test]
    fn component_ids_are_stable_and_opaque() {
        let page =
            ConfigDocId::from_uuid(Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef));
        let m = monitor(0xfedc_ba98_7654_3210_fedc_ba98_7654_3210);
        let id = component_id(page, m);
        // hex(SHA-256("meshuptime/status-component/v1\0" ‖ page ‖ monitor)[..8]), pinned: it is
        // published, so it must never change.
        assert_eq!(id, "ef949f76f5f89bfa");
        assert_eq!(id.len(), 16);
        assert!(id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')));
        assert_eq!(component_id(page, m), id, "stable");
        let other_page = ConfigDocId::from_uuid(Uuid::from_u128(1));
        assert_ne!(component_id(other_page, m), id, "per page");
        assert_ne!(component_id(page, monitor(2)), id, "per monitor");
        // Nothing of the monitor id shows through.
        let simple = m.as_uuid().simple().to_string();
        for window in simple.as_bytes().windows(6) {
            assert!(!id.contains(std::str::from_utf8(window).unwrap()));
        }
    }
}
