//! A notification channel: the JSON of a `channel` config document.

use super::NotifyOn;
use crate::ids::MonitorId;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub const MAX_CHANNEL_BYTES: usize = 4096;
pub const MAX_NAME_CHARS: usize = 100;
pub const MAX_URL_CHARS: usize = 2000;
pub const MAX_RECIPIENTS: usize = 10;
pub const MAX_ADDRESS_CHARS: usize = 254;
pub const MAX_SELECTED_MONITORS: usize = 100;
const MAX_REF_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChannelError {
    #[error("invalid channel: {0}")]
    Invalid(String),
    #[error("channel is larger than {MAX_CHANNEL_BYTES} bytes")]
    TooLarge,
}

fn bad(m: impl Into<String>) -> ChannelError {
    ChannelError::Invalid(m.into())
}

/// Which monitors a channel hears about: every one, or an explicit list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MonitorSelector {
    All,
    Only(Vec<MonitorId>),
}

#[derive(Serialize, Deserialize)]
enum AllTag {
    #[serde(rename = "all")]
    All,
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum SelectorRepr {
    All(AllTag),
    Only(Vec<MonitorId>),
}

impl Serialize for MonitorSelector {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            MonitorSelector::All => SelectorRepr::All(AllTag::All).serialize(s),
            MonitorSelector::Only(ids) => ids.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for MonitorSelector {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match SelectorRepr::deserialize(d)? {
            SelectorRepr::All(_) => MonitorSelector::All,
            SelectorRepr::Only(ids) => MonitorSelector::Only(ids),
        })
    }
}

/// Where a channel delivers. Slack and Discord hold only a `*_ref`: the webhook URL is the
/// credential and stays in a node-local secret file named by the ref (design §A4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum ChannelTarget {
    Webhook {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secret_ref: Option<String>,
    },
    Slack {
        url_ref: String,
    },
    Discord {
        url_ref: String,
    },
    Email {
        to: Vec<String>,
    },
}

/// What a channel created without `events` hears. Never `announcement`: customer-facing text
/// goes only to channels that ask for it.
pub fn default_events() -> Vec<NotifyOn> {
    vec![
        NotifyOn::Opened,
        NotifyOn::Resolved,
        NotifyOn::Reopened,
        NotifyOn::Maintenance,
    ]
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelSpec {
    pub name: String,
    pub enabled: bool,
    pub target: ChannelTarget,
    pub monitors: MonitorSelector,
    #[serde(default = "default_events")]
    pub events: Vec<NotifyOn>,
}

pub(crate) fn check_ref(what: &str, r: &str) -> Result<(), ChannelError> {
    let b = r.as_bytes();
    let ok = !b.is_empty()
        && b.len() <= MAX_REF_LEN
        && matches!(b[0], b'a'..=b'z' | b'0'..=b'9')
        && b.iter()
            .all(|c| matches!(c, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-'));
    if ok {
        Ok(())
    } else {
        Err(bad(format!(
            "{what} must match ^[a-z0-9][a-z0-9_-]{{0,63}}$"
        )))
    }
}

fn check_url(raw: &str) -> Result<(), ChannelError> {
    if raw.is_empty() || raw.chars().count() > MAX_URL_CHARS {
        return Err(bad(format!("url must be 1-{MAX_URL_CHARS} characters")));
    }
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad("url has whitespace or a control character"));
    }
    let url = url::Url::parse(raw).map_err(|_| bad("url is not an absolute URL"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(bad("url scheme must be http or https"));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(bad("url has no host"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("url must not carry credentials"));
    }
    if url.fragment().is_some() {
        return Err(bad("url must not have a fragment"));
    }
    Ok(())
}

fn check_address(a: &str) -> Result<(), ChannelError> {
    if a.is_empty() || a.chars().count() > MAX_ADDRESS_CHARS {
        return Err(bad(format!(
            "address must be 1-{MAX_ADDRESS_CHARS} characters"
        )));
    }
    if a.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(bad("address has whitespace or a control character"));
    }
    let mut parts = a.split('@');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(local), Some(domain), None) if !local.is_empty() && !domain.is_empty() => Ok(()),
        _ => Err(bad("address must be local@domain")),
    }
}

impl ChannelSpec {
    pub fn validate(&self) -> Result<(), ChannelError> {
        let n = self.name.chars().count();
        if n == 0 || n > MAX_NAME_CHARS || self.name.chars().any(char::is_control) {
            return Err(bad(format!(
                "name must be 1-{MAX_NAME_CHARS} characters without control characters"
            )));
        }
        match &self.target {
            ChannelTarget::Webhook { url, secret_ref } => {
                check_url(url)?;
                if let Some(r) = secret_ref {
                    check_ref("secret_ref", r)?;
                }
            }
            ChannelTarget::Slack { url_ref } | ChannelTarget::Discord { url_ref } => {
                check_ref("url_ref", url_ref)?;
            }
            ChannelTarget::Email { to } => {
                if to.is_empty() || to.len() > MAX_RECIPIENTS {
                    return Err(bad(format!("1-{MAX_RECIPIENTS} recipients required")));
                }
                for a in to {
                    check_address(a)?;
                }
                let mut lower: Vec<String> = to.iter().map(|a| a.to_lowercase()).collect();
                lower.sort();
                lower.dedup();
                if lower.len() != to.len() {
                    return Err(bad("recipients must be distinct"));
                }
            }
        }
        if let MonitorSelector::Only(ids) = &self.monitors {
            if ids.is_empty() || ids.len() > MAX_SELECTED_MONITORS {
                return Err(bad(format!("1-{MAX_SELECTED_MONITORS} monitors required")));
            }
            let mut sorted = ids.clone();
            sorted.sort();
            sorted.dedup();
            if sorted.len() != ids.len() {
                return Err(bad("monitors must be distinct"));
            }
        }
        if self.events.is_empty() {
            return Err(bad("events must not be empty"));
        }
        if self.events.contains(&NotifyOn::Test) {
            return Err(bad("test is not a subscribable event"));
        }
        let mut events = self.events.clone();
        events.sort_by_key(|e| e.as_str());
        events.dedup();
        if events.len() != self.events.len() {
            return Err(bad("events must be distinct"));
        }
        Ok(())
    }

    /// The one byte sequence stored for this spec. Fails rather than produce a value
    /// `parse_canonical` would reject.
    pub fn canonical_json(&self) -> Result<String, ChannelError> {
        self.validate()?;
        let json = serde_json::to_string(self).map_err(|e| bad(e.to_string()))?;
        if json.len() > MAX_CHANNEL_BYTES {
            return Err(ChannelError::TooLarge);
        }
        Ok(json)
    }

    /// Accepts only what `canonical_json` produces.
    pub fn parse_canonical(json: &str) -> Result<ChannelSpec, ChannelError> {
        if json.len() > MAX_CHANNEL_BYTES {
            return Err(ChannelError::TooLarge);
        }
        let spec: ChannelSpec =
            serde_json::from_str(json).map_err(|e| bad(format!("not a valid channel: {e}")))?;
        spec.validate()?;
        if serde_json::to_string(&spec).ok().as_deref() != Some(json) {
            return Err(bad("not in canonical form"));
        }
        Ok(spec)
    }

    /// Whether a notification about `monitors` for `on` goes to this channel. An announcement
    /// is routed by [`ChannelSpec::routes_announcement`]: the monitor selector does not apply.
    pub fn routes(&self, monitors: &[MonitorId], on: NotifyOn) -> bool {
        if !self.enabled {
            return false;
        }
        match on {
            NotifyOn::Test => return true,
            NotifyOn::Announcement => return self.routes_announcement(),
            _ => {}
        }
        if !self.events.contains(&on) {
            return false;
        }
        match &self.monitors {
            MonitorSelector::All => true,
            MonitorSelector::Only(ids) => monitors.iter().any(|m| ids.contains(m)),
        }
    }

    /// Whether an announcement's publication goes to this channel: it is enabled and opted in
    /// with `announcement`. Announcements are scoped to pages, not monitors, so the monitor
    /// selector does not apply.
    pub fn routes_announcement(&self) -> bool {
        self.enabled && self.events.contains(&NotifyOn::Announcement)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    fn mon(n: u128) -> MonitorId {
        MonitorId::from_uuid(Uuid::from_u128(n))
    }

    fn parse(json: &str) -> Result<ChannelSpec, ChannelError> {
        ChannelSpec::parse_canonical(json)
    }

    const WEBHOOK: &str = r#"{"name":"Ops","enabled":true,"target":{"type":"webhook","url":"https://hooks.example.com/x?a=1","secret_ref":"ops-hmac"},"monitors":"all","events":["opened","resolved","reopened","maintenance"]}"#;

    #[test]
    fn channel_specs_validate_and_round_trip() {
        let m1 = mon(1);
        let canonical = [
            WEBHOOK.to_string(),
            r#"{"name":"S","enabled":false,"target":{"type":"slack","url_ref":"slack-ops"},"monitors":"all","events":["opened"]}"#.to_string(),
            r#"{"name":"D","enabled":true,"target":{"type":"discord","url_ref":"d"},"monitors":"all","events":["acknowledged","updated"]}"#.to_string(),
            format!(
                r#"{{"name":"Mail","enabled":true,"target":{{"type":"email","to":["a@example.com","B@example.org"]}},"monitors":["{m1}"],"events":["resolved"]}}"#
            ),
            r#"{"name":"nosecret","enabled":true,"target":{"type":"webhook","url":"http://10.0.0.1:8080/h"},"monitors":"all","events":["opened"]}"#.to_string(),
        ];
        for json in &canonical {
            let spec = parse(json).unwrap_or_else(|e| panic!("{json}: {e}"));
            assert_eq!(&spec.canonical_json().unwrap(), json);
        }
        // `events` defaults, and the canonical form then spells them out.
        let spec: ChannelSpec = serde_json::from_str(
            r#"{"name":"x","enabled":true,"target":{"type":"slack","url_ref":"s"},"monitors":"all"}"#,
        )
        .unwrap();
        assert_eq!(
            spec.events,
            vec![
                NotifyOn::Opened,
                NotifyOn::Resolved,
                NotifyOn::Reopened,
                NotifyOn::Maintenance
            ]
        );
        spec.validate().unwrap();
        // Non-canonical forms are refused.
        assert!(parse(&WEBHOOK.replace(r#""enabled":true,"#, r#""enabled": true,"#)).is_err());
        assert!(parse(
            r#"{"name":"x","enabled":true,"target":{"type":"slack","url_ref":"s"},"monitors":"all"}"#
        )
        .is_err());

        let with = |target: &str| {
            format!(
                r#"{{"name":"x","enabled":true,"target":{target},"monitors":"all","events":["opened"]}}"#
            )
        };
        // Bad webhook URLs.
        for url in [
            "ftp://example.com/x",
            "javascript:alert(1)",
            "/relative",
            "example.com/x",
            "https://user:pw@example.com/x",
            "https://example.com/x#frag",
            "https://",
            "https://exa mple.com/",
        ] {
            let json = with(&format!(r#"{{"type":"webhook","url":"{url}"}}"#));
            assert!(parse(&json).is_err(), "{url}");
        }
        let long = format!("https://example.com/{}", "a".repeat(2000));
        assert!(parse(&with(&format!(r#"{{"type":"webhook","url":"{long}"}}"#))).is_err());
        // Bad refs.
        for r in ["", "-a", "A", "has space", "a.b", "é", &"a".repeat(65)] {
            let json = with(&format!(r#"{{"type":"slack","url_ref":"{r}"}}"#));
            assert!(parse(&json).is_err(), "{r:?}");
            let json = with(&format!(
                r#"{{"type":"webhook","url":"https://e.com/","secret_ref":"{r}"}}"#
            ));
            assert!(parse(&json).is_err(), "{r:?}");
        }
        assert!(
            parse(&with(&format!(
                r#"{{"type":"slack","url_ref":"{}"}}"#,
                "a".repeat(64)
            )))
            .is_ok()
        );
        // Bad recipients.
        let eleven: Vec<String> = (0..11).map(|i| format!("\"u{i}@example.com\"")).collect();
        let ten: Vec<String> = (0..10).map(|i| format!("\"u{i}@example.com\"")).collect();
        assert!(
            parse(&with(&format!(
                r#"{{"type":"email","to":[{}]}}"#,
                eleven.join(",")
            )))
            .is_err()
        );
        assert!(
            parse(&with(&format!(
                r#"{{"type":"email","to":[{}]}}"#,
                ten.join(",")
            )))
            .is_ok()
        );
        for to in [
            "[]",
            r#"["no-at"]"#,
            r#"["a@b@c"]"#,
            r#"["@example.com"]"#,
            r#"["a@"]"#,
            r#"["a b@example.com"]"#,
            r#"["a@example.com","A@EXAMPLE.com"]"#,
            r#"["a\n@example.com"]"#,
        ] {
            let json = with(&format!(r#"{{"type":"email","to":{to}}}"#));
            assert!(parse(&json).is_err(), "{to}");
        }
        let long_addr = format!("{}@example.com", "a".repeat(250));
        assert!(
            parse(&with(&format!(
                r#"{{"type":"email","to":["{long_addr}"]}}"#
            )))
            .is_err()
        );
        // Names.
        let named = |n: &str| WEBHOOK.replace("\"Ops\"", &format!("\"{n}\""));
        assert!(parse(&named("")).is_err());
        assert!(parse(&named(&"n".repeat(101))).is_err());
        assert!(parse(&named(&"n".repeat(100))).is_ok());
        // Events: unknown, test, duplicate, empty.
        for events in [
            r#"["exploded"]"#,
            r#"["test"]"#,
            r#"["opened","opened"]"#,
            "[]",
        ] {
            let json = WEBHOOK.replace(r#"["opened","resolved","reopened","maintenance"]"#, events);
            assert!(parse(&json).is_err(), "{events}");
        }
        // Monitor selectors.
        let sel = |m: &str| WEBHOOK.replace(r#""monitors":"all""#, &format!(r#""monitors":{m}"#));
        assert!(parse(&sel("[]")).is_err());
        assert!(parse(&sel(r#""some""#)).is_err());
        assert!(parse(&sel(&format!(r#"["{m1}","{m1}"]"#))).is_err());
        let hundred_one: Vec<String> = (0..101).map(|i| format!("\"{}\"", mon(i))).collect();
        assert!(parse(&sel(&format!("[{}]", hundred_one.join(",")))).is_err());
        // Unknown fields and unknown target types.
        assert!(
            parse(&WEBHOOK.replace(r#""enabled":true"#, r#""enabled":true,"extra":1"#)).is_err()
        );
        assert!(parse(&WEBHOOK.replace("webhook", "pager")).is_err());
    }

    #[test]
    fn the_encoder_refuses_what_the_parser_would_reject() {
        // 100 monitors of 38 bytes each push the canonical form past 4096 bytes.
        let spec = ChannelSpec {
            name: "big".into(),
            enabled: true,
            target: ChannelTarget::Email {
                to: (0..10)
                    .map(|i| format!("{}{i}@example.com", "a".repeat(240)))
                    .collect(),
            },
            monitors: MonitorSelector::Only((0..100).map(mon).collect()),
            events: default_events(),
        };
        spec.validate().unwrap();
        assert!(matches!(spec.canonical_json(), Err(ChannelError::TooLarge)));
        // An invalid spec is refused too.
        let mut bad = ChannelSpec::parse_canonical(WEBHOOK).unwrap();
        bad.name.clear();
        assert!(bad.canonical_json().is_err());
    }

    #[test]
    fn secret_values_are_not_part_of_a_channel() {
        // Slack and Discord hold a reference, never a URL: a `url` field is rejected.
        for kind in ["slack", "discord"] {
            let json = format!(
                r#"{{"name":"x","enabled":true,"target":{{"type":"{kind}","url":"https://hooks.slack.com/services/T/B/X"}},"monitors":"all","events":["opened"]}}"#
            );
            assert!(parse(&json).is_err(), "{kind}");
            // And a URL in the ref position is not a valid ref.
            let json = json.replace(r#""url":"#, r#""url_ref":"#);
            assert!(parse(&json).is_err(), "{kind} url as ref");
        }
        // A webhook's signing secret is only ever named.
        let json = WEBHOOK.replace(r#""secret_ref":"ops-hmac""#, r#""secret":"hunter2""#);
        assert!(parse(&json).is_err());
        // The serialized form of a slack channel contains no scheme at all.
        let spec = parse(
            r#"{"name":"S","enabled":true,"target":{"type":"slack","url_ref":"slack-ops"},"monitors":"all","events":["opened"]}"#,
        )
        .unwrap();
        let out = spec.canonical_json().unwrap();
        assert!(!out.contains("://"));
    }

    #[test]
    fn routes_table() {
        let mut spec = ChannelSpec::parse_canonical(WEBHOOK).unwrap();
        let (a, b) = (mon(1), mon(2));
        assert!(spec.routes(&[a], NotifyOn::Opened));
        assert!(spec.routes(&[], NotifyOn::Resolved));
        assert!(!spec.routes(&[a], NotifyOn::Acknowledged));
        assert!(!spec.routes(&[a], NotifyOn::Updated));
        // Test notifications ignore the event list and the selector but not `enabled`.
        spec.monitors = MonitorSelector::Only(vec![b]);
        assert!(spec.routes(&[], NotifyOn::Test));
        assert!(!spec.routes(&[a], NotifyOn::Opened));
        assert!(spec.routes(&[a, b], NotifyOn::Opened));
        assert!(!spec.routes(&[], NotifyOn::Opened));
        spec.enabled = false;
        assert!(!spec.routes(&[b], NotifyOn::Opened));
        assert!(!spec.routes(&[b], NotifyOn::Test));
    }

    #[test]
    fn channels_route_announcements_only_when_subscribed() {
        // Not a default: a channel created without `events` never hears announcements.
        assert!(!default_events().contains(&NotifyOn::Announcement));
        let mut spec = ChannelSpec::parse_canonical(WEBHOOK).unwrap();
        assert!(!spec.routes_announcement());
        assert!(!spec.routes(&[], NotifyOn::Announcement));

        // Opted in: the monitor selector does not apply (announcements are about pages).
        let json = WEBHOOK.replace(
            r#"["opened","resolved","reopened","maintenance"]"#,
            r#"["opened","announcement"]"#,
        );
        spec = parse(&json).unwrap();
        assert_eq!(spec.canonical_json().unwrap(), json);
        assert!(spec.routes_announcement());
        assert!(spec.routes(&[], NotifyOn::Announcement));
        spec.monitors = MonitorSelector::Only(vec![mon(9)]);
        assert!(spec.routes_announcement());
        assert!(spec.routes(&[mon(1)], NotifyOn::Announcement));
        assert!(
            !spec.routes(&[mon(1)], NotifyOn::Opened),
            "the selector still narrows incidents"
        );
        // Only the announcement opt-in: no incident event routes.
        spec.events = vec![NotifyOn::Announcement];
        spec.validate().unwrap();
        assert!(spec.routes_announcement());
        assert!(!spec.routes(&[mon(9)], NotifyOn::Opened));

        // A disabled channel hears nothing.
        spec.enabled = false;
        assert!(!spec.routes_announcement());
        assert!(!spec.routes(&[], NotifyOn::Announcement));
    }
}
