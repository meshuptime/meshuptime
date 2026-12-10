//! An announcement: the canonical JSON of an `announcement` config document (design D5).
//!
//! A document of at most [`MAX_DOC_BYTES`] bytes, validated like a page: every violation at
//! once, with dotted paths (`pages.2`; the API maps `starts_at_ms` and `ends_at_ms` to its own
//! field names), and the document's own size as one more violation, at
//! `announcement`. Its lifecycle state is not stored: it is computed from the spec and the
//! reading node's clock.

use crate::config_doc::MAX_DOC_BYTES;
use crate::ids::ConfigDocId;
use crate::monitor::{SpecViolations, Violation};
use crate::time::{MAX_CLOCK_MS, TimestampMs};
use serde::{Deserialize, Serialize, Serializer};
use std::cmp::Reverse;

/// Live announcements per install (checked on create against this node's view; 409
/// `limit-reached`).
pub const MAX_ANNOUNCEMENTS: usize = 500;
pub const MAX_ANNOUNCEMENT_TITLE_CHARS: usize = 120;
pub const MAX_ANNOUNCEMENT_BODY_CHARS: usize = 2000;
pub const MIN_ANNOUNCEMENT_PAGES: usize = 1;
pub const MAX_ANNOUNCEMENT_PAGES: usize = 20;
/// The longest window: `ends_at - starts_at`.
pub const MAX_WINDOW_DAYS: i64 = 366;
const MAX_WINDOW_MS: i64 = MAX_WINDOW_DAYS * 24 * 60 * 60 * 1000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

impl Severity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Critical => "critical",
        }
    }
}

/// Which pages show an announcement: every published page (future ones too), or a list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageSelector {
    All,
    Only(Vec<ConfigDocId>),
}

impl PageSelector {
    pub fn covers(&self, page: ConfigDocId) -> bool {
        match self {
            PageSelector::All => true,
            PageSelector::Only(ids) => ids.contains(&page),
        }
    }
}

#[derive(Serialize, Deserialize)]
enum AllTag {
    #[serde(rename = "all")]
    All,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SelectorRepr {
    All(AllTag),
    Only(Vec<ConfigDocId>),
}

impl Serialize for PageSelector {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            PageSelector::All => AllTag::All.serialize(s),
            PageSelector::Only(ids) => ids.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for PageSelector {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match SelectorRepr::deserialize(d)? {
            SelectorRepr::All(_) => PageSelector::All,
            SelectorRepr::Only(ids) => PageSelector::Only(ids),
        })
    }
}

/// Where an announcement is in its life, at a moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AnnouncementState {
    /// Not published.
    Draft,
    /// Published, and `now` is before `starts_at`.
    Scheduled,
    /// Published, and inside the window (or without one).
    Active,
    /// Published, and `now` is at or after `ends_at`.
    Expired,
}

impl AnnouncementState {
    pub const ALL: [AnnouncementState; 4] = [
        AnnouncementState::Draft,
        AnnouncementState::Scheduled,
        AnnouncementState::Active,
        AnnouncementState::Expired,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            AnnouncementState::Draft => "draft",
            AnnouncementState::Scheduled => "scheduled",
            AnnouncementState::Active => "active",
            AnnouncementState::Expired => "expired",
        }
    }
}

/// The JSON of an `announcement` document. Fields serialize in this order and an unset window
/// end is left out; [`AnnouncementSpec::parse_canonical`] accepts only those bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnouncementSpec {
    pub title: String,
    pub body: String,
    pub severity: Severity,
    pub pages: PageSelector,
    /// `false`: a draft.
    pub published: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starts_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends_at_ms: Option<i64>,
    /// Send notifications on first publication.
    pub notify: bool,
}

fn violation(path: impl Into<String>, message: impl Into<String>) -> Violation {
    Violation {
        path: path.into(),
        message: message.into(),
    }
}

fn plain(s: &str, max: usize, allow_newline: bool) -> bool {
    let n = s.chars().count();
    (1..=max).contains(&n)
        && !s
            .chars()
            .any(|c| c.is_control() && !(allow_newline && c == '\n'))
}

fn in_clock_range(ms: i64) -> bool {
    (0..=MAX_CLOCK_MS).contains(&ms)
}

impl AnnouncementSpec {
    /// Every rule, all violations at once.
    pub fn validate(&self) -> Result<(), SpecViolations> {
        let mut v = Vec::new();
        if !plain(&self.title, MAX_ANNOUNCEMENT_TITLE_CHARS, false) {
            v.push(violation(
                "title",
                format!(
                    "must be 1-{MAX_ANNOUNCEMENT_TITLE_CHARS} characters without control characters"
                ),
            ));
        }
        if !plain(&self.body, MAX_ANNOUNCEMENT_BODY_CHARS, true) {
            v.push(violation(
                "body",
                format!(
                    "must be 1-{MAX_ANNOUNCEMENT_BODY_CHARS} characters; a line break is the only control character allowed"
                ),
            ));
        }
        if let PageSelector::Only(ids) = &self.pages {
            if !(MIN_ANNOUNCEMENT_PAGES..=MAX_ANNOUNCEMENT_PAGES).contains(&ids.len()) {
                v.push(violation(
                    "pages",
                    format!(
                        "\"all\" or {MIN_ANNOUNCEMENT_PAGES}-{MAX_ANNOUNCEMENT_PAGES} page ids"
                    ),
                ));
            }
            for (i, id) in ids.iter().enumerate() {
                if let Some(first) = ids[..i].iter().position(|e| e == id) {
                    v.push(violation(
                        format!("pages.{i}"),
                        format!("this page is already pages.{first}"),
                    ));
                }
            }
        }
        let mut times_ok = true;
        for (path, at) in [
            ("starts_at_ms", self.starts_at_ms),
            ("ends_at_ms", self.ends_at_ms),
        ] {
            if let Some(ms) = at
                && !in_clock_range(ms)
            {
                times_ok = false;
                v.push(violation(
                    path,
                    "must be between 1970-01-01T00:00:00Z and 3000-01-01T00:00:00Z",
                ));
            }
        }
        if times_ok && let (Some(starts), Some(ends)) = (self.starts_at_ms, self.ends_at_ms) {
            if ends <= starts {
                v.push(violation("ends_at_ms", "must be after starts_at"));
            } else if ends - starts > MAX_WINDOW_MS {
                v.push(violation(
                    "ends_at_ms",
                    format!("at most {MAX_WINDOW_DAYS} days after starts_at"),
                ));
            }
        }
        // Measured with room for an end: expiring adds one to an announcement without it, so
        // every valid announcement can always be expired.
        let reserved = AnnouncementSpec {
            ends_at_ms: self.ends_at_ms.or(Some(MAX_CLOCK_MS)),
            ..self.clone()
        };
        let len = serde_json::to_string(&reserved).map_or(usize::MAX, |j| j.len());
        if len > MAX_DOC_BYTES {
            v.push(violation(
                "announcement",
                format!(
                    "the announcement is {len} bytes; at most {MAX_DOC_BYTES}: shorten the title or body, or list fewer pages"
                ),
            ));
        }
        if v.is_empty() {
            Ok(())
        } else {
            Err(SpecViolations(v))
        }
    }

    /// The one byte sequence stored for this announcement.
    pub fn canonical_json(&self) -> Result<String, SpecViolations> {
        self.validate()?;
        serde_json::to_string(self)
            .map_err(|e| SpecViolations(vec![violation("announcement", e.to_string())]))
    }

    /// Accepts only what `canonical_json` produces.
    pub fn parse_canonical(json: &str) -> Result<AnnouncementSpec, String> {
        if json.len() > MAX_DOC_BYTES {
            return Err(format!("an announcement is at most {MAX_DOC_BYTES} bytes"));
        }
        let spec: AnnouncementSpec =
            serde_json::from_str(json).map_err(|e| format!("not a valid announcement: {e}"))?;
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

    /// Where the announcement is in its life at `now`.
    pub fn state(&self, now: TimestampMs) -> AnnouncementState {
        if !self.published {
            AnnouncementState::Draft
        } else if self.starts_at_ms.is_some_and(|s| now.0 < s) {
            AnnouncementState::Scheduled
        } else if self.ends_at_ms.is_some_and(|e| now.0 >= e) {
            AnnouncementState::Expired
        } else {
            AnnouncementState::Active
        }
    }

    /// The announcement as `expire` leaves it at `now`: ended now, and without a start that
    /// would leave no valid window (one at or after `now`, or more than
    /// [`MAX_WINDOW_DAYS`] days back). Valid whenever `self` is: the size check leaves room for
    /// the end this adds.
    pub fn expired_at(&self, now: TimestampMs) -> AnnouncementSpec {
        let mut spec = self.clone();
        spec.ends_at_ms = Some(now.0);
        spec.starts_at_ms = self
            .starts_at_ms
            .filter(|s| *s < now.0 && now.0 - *s <= MAX_WINDOW_MS);
        spec
    }

    /// Sorts ascending into the order a page lists its announcements: critical first, then
    /// the latest start (`starts_at`, else the creation time) first, then the smaller id.
    /// Total, so every node orders the same announcements alike.
    pub fn shown_key(
        &self,
        created_at: TimestampMs,
        id: ConfigDocId,
    ) -> (Reverse<Severity>, Reverse<i64>, ConfigDocId) {
        (
            Reverse(self.severity),
            Reverse(self.starts_at_ms.unwrap_or(created_at.0)),
            id,
        )
    }

    /// A page shows the announcement when it is published, inside its window and scoped to
    /// the page.
    pub fn shows_on(&self, page: ConfigDocId, now: TimestampMs) -> bool {
        self.state(now) == AnnouncementState::Active && self.pages.covers(page)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    const T: i64 = 1_800_000_000_000;
    const DAY: i64 = 24 * 60 * 60 * 1000;

    fn page(n: u128) -> ConfigDocId {
        ConfigDocId::from_uuid(Uuid::from_u128(n))
    }

    fn spec() -> AnnouncementSpec {
        AnnouncementSpec {
            title: "Planned upgrade".into(),
            body: "We upgrade the database.\nExpect brief errors.".into(),
            severity: Severity::Warning,
            pages: PageSelector::All,
            published: true,
            starts_at_ms: None,
            ends_at_ms: None,
            notify: false,
        }
    }

    fn paths(s: &AnnouncementSpec) -> Vec<String> {
        s.validate()
            .err()
            .map(|e| e.0.into_iter().map(|v| v.path).collect())
            .unwrap_or_default()
    }

    #[test]
    fn announcement_specs_validate_and_round_trip() {
        let mut full = spec();
        full.pages = PageSelector::Only(vec![page(1), page(2)]);
        full.starts_at_ms = Some(T);
        full.ends_at_ms = Some(T + DAY);
        full.notify = true;
        for s in [spec(), full.clone()] {
            let json = s.canonical_json().unwrap();
            assert_eq!(AnnouncementSpec::parse_canonical(&json).unwrap(), s);
        }
        // The field order and the shape of `pages` are fixed.
        assert_eq!(
            spec().canonical_json().unwrap(),
            r#"{"title":"Planned upgrade","body":"We upgrade the database.\nExpect brief errors.","severity":"warning","pages":"all","published":true,"notify":false}"#
        );
        assert!(
            full.canonical_json()
                .unwrap()
                .contains(r#""pages":["00000000-0000-0000-0000-000000000001","#)
        );
        // Only canonical bytes parse.
        let json = spec().canonical_json().unwrap();
        assert!(AnnouncementSpec::parse_canonical(&format!(" {json}")).is_err());
        assert!(
            AnnouncementSpec::parse_canonical(
                &json.replace(r#""notify":false"#, r#""notify":false,"x":1"#)
            )
            .is_err()
        );
        assert!(
            AnnouncementSpec::parse_canonical(&json.replace(r#""warning""#, r#""severe""#))
                .is_err()
        );
        assert!(AnnouncementSpec::parse_canonical(&json.replace(r#""all""#, "[]")).is_err());

        // Every violation, at once, with paths.
        let mut bad = spec();
        bad.title = String::new();
        bad.body = "x".repeat(MAX_ANNOUNCEMENT_BODY_CHARS + 1);
        bad.pages = PageSelector::Only(vec![page(1), page(2), page(1)]);
        bad.starts_at_ms = Some(-1);
        assert_eq!(paths(&bad), ["title", "body", "pages.2", "starts_at_ms"]);
        for (title, ok) in [
            ("t".repeat(MAX_ANNOUNCEMENT_TITLE_CHARS), true),
            ("t".repeat(MAX_ANNOUNCEMENT_TITLE_CHARS + 1), false),
            ("two\nlines".into(), false),
            ("bell\u{7}".into(), false),
        ] {
            let mut s = spec();
            s.title = title;
            assert_eq!(s.validate().is_ok(), ok);
        }
        let mut s = spec();
        s.body = "a\nb".repeat(2);
        assert!(s.validate().is_ok());
        s.body = "a\r\nb".into();
        assert_eq!(paths(&s), ["body"]);
        s.body = String::new();
        assert_eq!(paths(&s), ["body"]);
        // Pages: 1-20, distinct.
        let mut s = spec();
        s.pages = PageSelector::Only(vec![]);
        assert_eq!(paths(&s), ["pages"]);
        s.pages = PageSelector::Only((1..=20).map(page).collect());
        assert!(s.validate().is_ok());
        s.pages = PageSelector::Only((1..=21).map(page).collect());
        assert_eq!(paths(&s), ["pages"]);
        // The window.
        let window = |a: Option<i64>, b: Option<i64>| {
            let mut s = spec();
            s.starts_at_ms = a;
            s.ends_at_ms = b;
            paths(&s)
        };
        assert!(window(Some(T), Some(T + 1)).is_empty());
        assert!(window(Some(T), Some(T + 366 * DAY)).is_empty());
        assert_eq!(window(Some(T), Some(T + 366 * DAY + 1)), ["ends_at_ms"]);
        assert_eq!(window(Some(T), Some(T)), ["ends_at_ms"]);
        assert_eq!(window(Some(T), Some(T - 1)), ["ends_at_ms"]);
        assert!(window(Some(T), None).is_empty() && window(None, Some(T)).is_empty());
        assert_eq!(window(Some(MAX_CLOCK_MS + 1), None), ["starts_at_ms"]);
        assert_eq!(window(None, Some(-5)), ["ends_at_ms"]);
        assert!(window(Some(0), Some(MAX_CLOCK_MS.min(366 * DAY))).is_empty());
    }

    #[test]
    fn an_announcement_over_the_budget_names_its_size() {
        // Within every field's limit, but over the document's.
        let mut s = spec();
        s.title = "t".repeat(MAX_ANNOUNCEMENT_TITLE_CHARS);
        s.body = "b".repeat(MAX_ANNOUNCEMENT_BODY_CHARS);
        s.pages = PageSelector::Only((1..=20).map(page).collect());
        assert!(s.validate().is_ok(), "{:?}", s.validate());
        s.body = "é".repeat(MAX_ANNOUNCEMENT_BODY_CHARS);
        let violations = s.validate().unwrap_err();
        assert_eq!(violations.0.len(), 1, "{violations:?}");
        assert_eq!(violations.0[0].path, "announcement");
        assert!(violations.0[0].message.contains("bytes; at most 4096"));
        assert!(s.canonical_json().is_err());
        // A document stored over the budget does not parse.
        assert!(AnnouncementSpec::parse_canonical(&"x".repeat(MAX_DOC_BYTES + 1)).is_err());
    }

    /// A body of `n` bytes: two-byte characters, then one ASCII one if odd.
    fn body_of(n: usize) -> String {
        format!("{}{}", "é".repeat(n / 2), "a".repeat(n % 2))
    }

    #[test]
    fn every_valid_announcement_can_be_expired() {
        // The edge: the largest body that is valid with no end set.
        let fits = |n: usize| {
            let mut s = spec();
            s.title = "t".into();
            s.body = body_of(n);
            s.severity = Severity::Info;
            s
        };
        let largest = (1..=MAX_ANNOUNCEMENT_BODY_CHARS * 2)
            .rev()
            .find(|&n| {
                let s = fits(n);
                s.body.chars().count() <= MAX_ANNOUNCEMENT_BODY_CHARS && s.validate().is_ok()
            })
            .unwrap();
        let edge = fits(largest);
        let json = edge.canonical_json().unwrap();
        let now = TimestampMs(MAX_CLOCK_MS);
        let ended = edge.expired_at(now);
        assert!(ended.validate().is_ok(), "{:?}", ended.validate());
        assert!(ended.canonical_json().unwrap().len() <= MAX_DOC_BYTES);
        // Room for the end is kept: the stored document is short of the budget by at least
        // the bytes `"ends_at_ms":<14 digits>,` adds.
        assert!(json.len() + 27 <= MAX_DOC_BYTES, "{}", json.len());
        // One byte more, which would only fit without an end, is refused at create.
        let over = fits(largest + 1);
        assert!(
            serde_json::to_string(&over).unwrap().len() <= MAX_DOC_BYTES,
            "it fits without an end"
        );
        let e = over.validate().unwrap_err();
        assert_eq!(e.0[0].path, "announcement");
        // A window whose end is set measures what it has.
        let mut windowed = fits(largest + 1);
        windowed.ends_at_ms = Some(MAX_CLOCK_MS);
        assert!(windowed.validate().is_err());
    }

    #[test]
    fn state_table_over_the_window_and_draft() {
        use AnnouncementState::*;
        let with = |published: bool, a: Option<i64>, b: Option<i64>| {
            let mut s = spec();
            s.published = published;
            s.starts_at_ms = a;
            s.ends_at_ms = b;
            s
        };
        let at = |s: &AnnouncementSpec, t: i64| s.state(TimestampMs(t));
        // A draft is a draft in every window.
        for t in [0, T, T + 5 * DAY] {
            assert_eq!(at(&with(false, Some(T), Some(T + DAY)), t), Draft);
            assert_eq!(at(&with(false, None, None), t), Draft);
        }
        let windowed = with(true, Some(T), Some(T + DAY));
        assert_eq!(at(&windowed, T - 1), Scheduled);
        assert_eq!(at(&windowed, T), Active);
        assert_eq!(at(&windowed, T + DAY - 1), Active);
        assert_eq!(at(&windowed, T + DAY), Expired);
        let open = with(true, None, None);
        assert_eq!((at(&open, 0), at(&open, T)), (Active, Active));
        let from = with(true, Some(T), None);
        assert_eq!(
            (at(&from, T - 1), at(&from, T + 400 * DAY)),
            (Scheduled, Active)
        );
        let until = with(true, None, Some(T));
        assert_eq!((at(&until, T - 1), at(&until, T)), (Active, Expired));
        assert_eq!(
            AnnouncementState::ALL.map(AnnouncementState::as_str),
            ["draft", "scheduled", "active", "expired"]
        );
    }

    #[test]
    fn shown_order_is_severity_then_latest_start_then_id() {
        let at = |severity, starts: Option<i64>| {
            let mut s = spec();
            s.severity = severity;
            s.starts_at_ms = starts;
            s
        };
        let created = TimestampMs(T);
        let mut rows = [
            (at(Severity::Info, Some(T + 9)), page(1)),
            (at(Severity::Critical, Some(T - 5)), page(2)),
            // No start: the creation time stands in for it.
            (at(Severity::Warning, None), page(3)),
            (at(Severity::Warning, Some(T + 1)), page(5)),
            (at(Severity::Warning, Some(T + 1)), page(4)),
            (at(Severity::Critical, Some(T - 6)), page(6)),
        ];
        rows.sort_by_key(|(s, id)| s.shown_key(created, *id));
        let ids: Vec<u128> = rows.iter().map(|(_, id)| id.as_uuid().as_u128()).collect();
        assert_eq!(ids, [2, 6, 4, 5, 3, 1]);
    }

    #[test]
    fn shows_on_respects_scope_window_and_publication() {
        let now = TimestampMs(T + 10);
        let mut s = spec();
        assert!(s.shows_on(page(1), now) && s.shows_on(page(99), now));
        s.pages = PageSelector::Only(vec![page(1), page(2)]);
        assert!(s.shows_on(page(2), now));
        assert!(!s.shows_on(page(3), now));
        s.starts_at_ms = Some(T + 11);
        assert!(!s.shows_on(page(1), now), "scheduled");
        s.starts_at_ms = Some(T);
        s.ends_at_ms = Some(T + 10);
        assert!(!s.shows_on(page(1), now), "expired at its end");
        s.ends_at_ms = Some(T + 11);
        assert!(s.shows_on(page(1), now));
        s.published = false;
        assert!(!s.shows_on(page(1), now), "a draft shows nowhere");
        let mut all = spec();
        all.published = false;
        assert!(!all.shows_on(page(1), now));
    }
}
