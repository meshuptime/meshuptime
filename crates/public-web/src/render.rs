//! The theme and its renderer (design D16): one minijinja environment per node, built at
//! startup from the embedded default theme and an optional override directory, and validated
//! then, so a request never meets a template that cannot render.
//!
//! - **Every** template is auto-escaped as HTML, whatever its name; undefined values are errors
//!   ([`UndefinedBehavior::Strict`]); each render has [`FUEL`].
//! - Templates and assets are read once: a theme change needs a restart.
//! - An override directory holds `templates/` and `assets/` only. A file replaces the embedded
//!   file of the same name, and new names are added. Kubernetes projected links must resolve
//!   inside the theme root. No dotfiles, nested content directories or script overrides; at most [`MAX_THEME_FILES`] files of
//!   [`MAX_THEME_FILE_BYTES`] each and [`MAX_THEME_BYTES`] in all.
//! - Every template must parse, and every required template must render the fixtures within
//!   its fuel, the largest page the summary's bounds allow among them ([`bounds_summary`]); an
//!   error names the file and the line.
//!
//! The template context (documented in `docs/architecture/status-pages.md`):
//!
//! - `page.html`: `page` (the summary's page), `summary` (the public summary, exactly as
//!   `summary.json`), `urls {base, summary_json, assets}`, `theme {version, assets}` and
//!   `preview` (true on the admin API's HTML preview, which shows a "Preview — not published"
//!   banner in the default `base.html`).
//! - `error.html`: `error {status, title, message}`, `urls {assets}`, `theme` and `preview`.
//!
//! Rendering is a pure function of a summary and a [`Base`], so a static export can call it.

use bytes::Bytes;
use meshuptime_application::{PageRenderer, PageSnapshot, PreviewLinks, RenderFailed, ThemeAsset};
use meshuptime_domain::status::{
    ComponentState, DayLevel, FeedItem, FeedItemKind, FeedStatus, OverallState, Percent,
    PublicAnnouncement, PublicComponent, PublicIncident, PublicIncidentDetail,
    PublicIncidentStatus, PublicIncidents, PublicMaintenance, PublicMaintenanceWindows, PublicPage,
    PublicPhase, PublicSection, PublicSummary, PublicUpdate, PublicUpdateStatus, Severity,
    UptimeDay, UptimeSummary,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_observability::names::STATUS_RENDER_ERRORS_TOTAL;
use minijinja::value::{Serde, Value};
use minijinja::{AutoEscape, Environment, Error, ErrorKind, UndefinedBehavior, context};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

/// The work one render may do: about 128 MB (minijinja charges one fuel per instruction and per
/// 64 bytes produced). Design D16 set 500 000; the largest page the summary's bounds allow
/// ([`bounds_summary`]: link-dense text, about 20 MB of HTML) takes about 905 000 in the
/// default theme, so this leaves it more than half to spare (fix round 1, a proposal).
pub const FUEL: u64 = 2_000_000;
/// Files an override directory may hold, in all.
pub const MAX_THEME_FILES: usize = 200;
pub const MAX_THEME_FILE_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_THEME_BYTES: u64 = 10 * 1024 * 1024;
/// Asset file types an override may add or replace. No `js`: the only script a page may run is
/// the project's own.
pub const ASSET_EXTENSIONS: [&str; 10] = [
    "css", "svg", "png", "jpg", "jpeg", "webp", "gif", "ico", "woff2", "txt",
];
/// Template file types.
pub const TEMPLATE_EXTENSIONS: [&str; 2] = ["html", "xml"];
/// The templates the listener renders; each is validated against the fixtures at startup.
pub const REQUIRED_TEMPLATES: [&str; 5] = [
    "page.html",
    "error.html",
    "incident.html",
    "feed.rss.xml",
    "feed.atom.xml",
];
/// The statuses an error page is rendered for, all at startup.
pub const ERROR_STATUSES: [u16; 5] = [404, 405, 429, 500, 503];

const EMBEDDED_TEMPLATES: [(&str, &str); 7] = [
    (
        "event.html",
        include_str!("../theme/default/templates/event.html"),
    ),
    (
        "incident.html",
        include_str!("../theme/default/templates/incident.html"),
    ),
    (
        "feed.rss.xml",
        include_str!("../theme/default/templates/feed.rss.xml"),
    ),
    (
        "feed.atom.xml",
        include_str!("../theme/default/templates/feed.atom.xml"),
    ),
    (
        "base.html",
        include_str!("../theme/default/templates/base.html"),
    ),
    (
        "page.html",
        include_str!("../theme/default/templates/page.html"),
    ),
    (
        "error.html",
        include_str!("../theme/default/templates/error.html"),
    ),
];

const EMBEDDED_ASSETS: [(&str, &[u8]); 4] = [
    ("live.js", include_bytes!("../theme/default/assets/live.js")),
    (
        "style.css",
        include_bytes!("../theme/default/assets/style.css"),
    ),
    (
        "mark.svg",
        include_bytes!("../theme/default/assets/mark.svg"),
    ),
    (
        "favicon.svg",
        include_bytes!("../theme/default/assets/favicon.svg"),
    ),
];

/// The default theme's templates, as embedded (their names and sources).
pub fn default_templates() -> impl Iterator<Item = (&'static str, &'static str)> {
    EMBEDDED_TEMPLATES.into_iter()
}

/// The default theme's assets, as embedded.
pub fn default_assets() -> impl Iterator<Item = (&'static str, &'static [u8])> {
    EMBEDDED_ASSETS.into_iter()
}

/// Why the theme cannot be used; startup stops.
#[derive(Debug, thiserror::Error)]
pub enum ThemeError {
    /// A file of the override directory, or the directory itself, is refused.
    #[error("status_pages.theme_dir: {path}: {reason}")]
    File { path: String, reason: String },
    /// A template does not parse or does not render the fixtures; the message names the
    /// template and the line.
    #[error("status_pages.theme_dir: {path}: {error}")]
    Template { path: String, error: String },
}

fn refused(path: &Path, reason: impl Into<String>) -> ThemeError {
    ThemeError::File {
        path: path.display().to_string(),
        reason: reason.into(),
    }
}

/// Where a rendered page's links point: the template context's `urls`, and whether it is the
/// admin preview.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Base {
    /// The page itself: `/` on its own domain, `/{slug}` on a default host.
    pub path: String,
    pub summary_json: String,
    /// The theme assets, without a trailing slash.
    pub assets: String,
    pub preview: bool,
}

impl Base {
    /// A public page served below `prefix`: `""` on its own domain, `/{slug}` on a default
    /// host. Links are relative to the host, so every node renders the same bytes.
    pub fn public(prefix: &str, theme_version: &str) -> Base {
        Base {
            path: if prefix.is_empty() {
                "/".to_string()
            } else {
                prefix.to_string()
            },
            summary_json: format!("{prefix}/summary.json"),
            assets: format!("/_assets/{theme_version}"),
            preview: false,
        }
    }
}

/// A theme asset with its content type.
#[derive(Clone, Debug)]
struct Asset {
    bytes: Bytes,
    content_type: &'static str,
}

fn content_type(extension: &str) -> &'static str {
    match extension {
        "css" => "text/css; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        _ => "text/plain; charset=utf-8",
    }
}

fn extension(name: &str) -> &str {
    name.rsplit_once('.').map_or("", |(_, e)| e)
}

/// The fixed title and message of an error page.
pub fn error_text(status: u16) -> (&'static str, &'static str) {
    match status {
        404 => ("Not found", "There is no status page here."),
        405 => ("Method not allowed", "Status pages can only be read."),
        429 => (
            "Too many requests",
            "Too many requests came from your address. Try again shortly.",
        ),
        503 => (
            "Unavailable",
            "This status page is not available right now. Try again shortly.",
        ),
        _ => (
            "Something went wrong",
            "This page could not be shown. Try again shortly.",
        ),
    }
}

/// The node's theme: its templates (in one environment), its assets and its version.
pub struct Renderer {
    env: Environment<'static>,
    version: String,
    assets: BTreeMap<String, Asset>,
    asset_names: Vec<String>,
    /// Rendered at startup: an error page never fails to render.
    errors: BTreeMap<u16, Bytes>,
}

impl std::fmt::Debug for Renderer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renderer")
            .field("version", &self.version)
            .field("assets", &self.asset_names)
            .finish_non_exhaustive()
    }
}

/// What an override directory adds or replaces.
#[derive(Default)]
struct Overrides {
    templates: BTreeMap<String, String>,
    assets: BTreeMap<String, Vec<u8>>,
}

fn safe_name(name: &str) -> bool {
    let b = name.as_bytes();
    !b.is_empty()
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// Reads and checks an override directory (see the module doc).
fn read_overrides(dir: &Path) -> Result<Overrides, ThemeError> {
    let root = dir
        .canonicalize()
        .map_err(|e| refused(dir, e.to_string()))?;
    let inside = |path: &Path| -> Result<std::path::PathBuf, ThemeError> {
        let target = path
            .canonicalize()
            .map_err(|e| refused(path, e.to_string()))?;
        if !target.starts_with(&root) {
            return Err(refused(
                path,
                "symlinks must resolve inside the theme directory",
            ));
        }
        Ok(target)
    };
    let meta = std::fs::metadata(dir).map_err(|e| refused(dir, e.to_string()))?;
    if !meta.is_dir() {
        return Err(refused(dir, "not a directory"));
    }
    let mut out = Overrides::default();
    let (mut files, mut total) = (0usize, 0u64);
    let mut top: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| refused(dir, e.to_string()))?
        .collect::<Result<_, _>>()
        .map_err(|e| refused(dir, e.to_string()))?;
    top.sort_by_key(std::fs::DirEntry::file_name);
    for entry in top {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("..") {
            continue;
        } // Kubernetes' ..data and its generation directories.
        if name.starts_with('.') {
            return Err(refused(&path, "dotfiles are not allowed in a theme"));
        }
        let target = inside(&path)?;
        let meta = std::fs::metadata(&target).map_err(|e| refused(&path, e.to_string()))?;
        let templates = match name.as_str() {
            "templates" if meta.is_dir() => true,
            "assets" if meta.is_dir() => false,
            _ => {
                return Err(refused(
                    &path,
                    "a theme holds only the directories templates/ and assets/",
                ));
            }
        };
        let mut inner: Vec<_> = std::fs::read_dir(&target)
            .map_err(|e| refused(&path, e.to_string()))?
            .collect::<Result<_, _>>()
            .map_err(|e| refused(&path, e.to_string()))?;
        inner.sort_by_key(std::fs::DirEntry::file_name);
        for entry in inner {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("..") {
                continue;
            }
            if name.starts_with('.') {
                return Err(refused(&path, "dotfiles are not allowed in a theme"));
            }
            let file = inside(&path)?;
            let meta = std::fs::metadata(&file).map_err(|e| refused(&path, e.to_string()))?;
            if meta.is_dir() {
                return Err(refused(
                    &path,
                    "subdirectories are not allowed in templates/ or assets/",
                ));
            }
            // A FIFO or a device would block or stream: only regular files, sized before reading.
            if !meta.is_file() {
                return Err(refused(&path, "a theme file must be a regular file"));
            }
            if !safe_name(&name) {
                return Err(refused(
                    &path,
                    "a theme file name has letters, digits, dots, hyphens and underscores only",
                ));
            }
            let ext = extension(&name).to_ascii_lowercase();
            if ext == "js" || ext == "mjs" {
                return Err(refused(
                    &path,
                    "scripts are not allowed: a theme serves no JavaScript",
                ));
            }
            let allowed: &[&str] = if templates {
                &TEMPLATE_EXTENSIONS
            } else {
                &ASSET_EXTENSIONS
            };
            if !allowed.contains(&ext.as_str()) {
                return Err(refused(
                    &path,
                    format!(
                        "a theme {} has one of the extensions {}",
                        if templates { "template" } else { "asset" },
                        allowed.join(", ")
                    ),
                ));
            }
            files += 1;
            if files > MAX_THEME_FILES {
                return Err(refused(
                    &path,
                    format!("a theme holds at most {MAX_THEME_FILES} files"),
                ));
            }
            if meta.len() > MAX_THEME_FILE_BYTES {
                return Err(refused(
                    &path,
                    format!("a theme file is at most {MAX_THEME_FILE_BYTES} bytes"),
                ));
            }
            // Read at most one byte past the limit: a file that grew since is still refused.
            let mut bytes = Vec::new();
            std::fs::File::open(&file)
                .and_then(|f| {
                    std::io::Read::read_to_end(
                        &mut std::io::Read::take(f, MAX_THEME_FILE_BYTES + 1),
                        &mut bytes,
                    )
                })
                .map_err(|e| refused(&path, e.to_string()))?;
            // Checked again on what was read: the file may have grown.
            let len = bytes.len() as u64;
            if len > MAX_THEME_FILE_BYTES {
                return Err(refused(
                    &path,
                    format!("a theme file is at most {MAX_THEME_FILE_BYTES} bytes"),
                ));
            }
            total += len;
            if total > MAX_THEME_BYTES {
                return Err(refused(
                    &path,
                    format!("a theme holds at most {MAX_THEME_BYTES} bytes in all"),
                ));
            }
            if templates {
                let source = String::from_utf8(bytes)
                    .map_err(|_| refused(&path, "a template must be UTF-8"))?;
                out.templates.insert(name, source);
            } else {
                out.assets.insert(name, bytes);
            }
        }
    }
    Ok(out)
}

/// `hex(SHA-256(every template and asset))[..12]`, over names and contents in name order.
fn theme_version(templates: &BTreeMap<String, String>, assets: &BTreeMap<String, Asset>) -> String {
    let mut h = Sha256::new();
    let mut add = |kind: &[u8], name: &str, bytes: &[u8]| {
        h.update(kind);
        h.update((name.len() as u64).to_be_bytes());
        h.update(name.as_bytes());
        h.update((bytes.len() as u64).to_be_bytes());
        h.update(bytes);
    };
    for (name, source) in templates {
        add(b"template\0", name, source.as_bytes());
    }
    for (name, asset) in assets {
        add(b"asset\0", name, &asset.bytes);
    }
    hex::encode(&h.finalize()[..6])
}

fn html_escape(out: &mut String, s: &str) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            c => out.push(c),
        }
    }
}

/// Characters a link may not contain (they end it): whitespace, and what would break out of an
/// attribute or a tag.
fn ends_link(c: char) -> bool {
    c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'' | '`')
}

/// Escapes `text` as HTML, turns `http://` and `https://` URLs into links with
/// `rel="nofollow ugc noopener"`, and newlines into `<br>` (design D16: published text is the
/// operator's, and its links are not endorsed).
pub fn paragraphs(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    // Lowercased once (ASCII only, so every byte offset is the same as in `text`), and searched
    // from where the last match ended: linear in the text however many links it holds.
    let lower = text.to_ascii_lowercase();
    let (mut written, mut from) = (0, 0);
    while let Some(found) = lower[from..].find("http") {
        let at = from + found;
        let after = &lower[at + 4..];
        let scheme = if after.starts_with("://") {
            7
        } else if after.starts_with("s://") {
            8
        } else {
            from = at + 4;
            continue;
        };
        push_text(&mut out, &text[written..at]);
        let candidate = &text[at..];
        let end = candidate.find(ends_link).unwrap_or(candidate.len());
        let mut url = &candidate[..end];
        // Punctuation that ends a sentence ends the link, as does an unbalanced parenthesis.
        let (open, mut close) = (url.matches('(').count(), url.matches(')').count());
        while let Some(last) = url.chars().last() {
            let unbalanced = last == ')' && open < close;
            if matches!(last, '.' | ',' | ';' | ':' | '!' | '?') || unbalanced {
                if last == ')' {
                    close -= 1;
                }
                url = &url[..url.len() - last.len_utf8()];
            } else {
                break;
            }
        }
        if url.len() <= scheme {
            push_text(&mut out, url);
        } else {
            out.push_str("<a href=\"");
            html_escape(&mut out, url);
            out.push_str("\" rel=\"nofollow ugc noopener\">");
            html_escape(&mut out, url);
            out.push_str("</a>");
        }
        written = at + url.len();
        from = written;
    }
    push_text(&mut out, &text[written..]);
    out
}

fn push_text(out: &mut String, text: &str) {
    let mut lines = text.split('\n').peekable();
    while let Some(line) = lines.next() {
        html_escape(out, line.strip_suffix('\r').unwrap_or(line));
        if lines.peek().is_some() {
            out.push_str("<br>\n");
        }
    }
}

fn timestamp(value: &str) -> Result<jiff::Timestamp, Error> {
    value.parse::<jiff::Timestamp>().map_err(|e| {
        Error::new(
            ErrorKind::InvalidOperation,
            format!("not an RFC 3339 time: {value:?}: {e}"),
        )
    })
}

fn strftime(value: &str, format: &str) -> Result<String, Error> {
    Ok(timestamp(value)?.strftime(format).to_string())
}

/// "7 Dec 2026, 14:03 UTC".
fn datetime_filter(value: &str) -> Result<String, Error> {
    strftime(value, "%-d %b %Y, %H:%M UTC")
}

/// Short label for a UTC day on the uptime chart.
fn short_date_filter(value: &str) -> Result<String, Error> {
    let date = value.parse::<jiff::civil::Date>().map_err(|e| {
        Error::new(
            ErrorKind::InvalidOperation,
            format!("not a date: {value}: {e}"),
        )
    })?;
    Ok(date.strftime("%-d %b").to_string())
}

/// `2026-12-07T14:03:00Z`.
fn rfc3339_filter(value: &str) -> Result<String, Error> {
    Ok(format!("{:.0}", timestamp(value)?))
}

/// `Mon, 07 Dec 2026 14:03:00 +0000` (RSS dates).
fn rfc822_filter(value: &str) -> Result<String, Error> {
    strftime(value, "%a, %d %b %Y %H:%M:%S +0000")
}

fn paragraphs_filter(value: &str) -> Value {
    Value::from_safe_string(paragraphs(value))
}

/// Prints values as minijinja does, except that strings are escaped for HTML without escaping
/// `/` (needless in HTML, and it would turn every link path into `&#x2f;…`).
fn formatter(
    out: &mut minijinja::Output,
    state: &mut minijinja::State,
    value: &Value,
) -> Result<(), Error> {
    if *state.auto_escape() == AutoEscape::Html
        && !value.is_safe()
        && let Some(s) = value.as_str()
    {
        let mut escaped = String::with_capacity(s.len() + s.len() / 8);
        html_escape(&mut escaped, s);
        return out.write_str(&escaped).map_err(|_| {
            Error::new(
                ErrorKind::WriteFailure,
                "writing a template's output failed",
            )
        });
    }
    minijinja::escape_formatter(out, state, value)
}

fn environment() -> Environment<'static> {
    let mut env = Environment::new();
    // Every template is HTML-escaped, whatever its name (XML feeds are safe with it too).
    env.set_auto_escape_callback(|_| AutoEscape::Html);
    env.set_formatter(formatter);
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_fuel(Some(FUEL));
    env.add_filter("datetime", datetime_filter);
    env.add_filter("short_date", short_date_filter);
    env.add_filter("rfc3339", rfc3339_filter);
    env.add_filter("rfc822", rfc822_filter);
    env.add_filter("paragraphs", paragraphs_filter);
    env
}

/// A summary that reaches every branch of the default page: what startup renders each page
/// template with.
pub fn fixture_summary() -> PublicSummary {
    let at = |ms: i64| TimestampMs(1_796_651_000_000 + ms);
    let update = |status, message: Option<&str>| PublicUpdate {
        at: at(60_000),
        status,
        message: message.map(str::to_string),
    };
    let days = [
        DayLevel::NoData,
        DayLevel::Operational,
        DayLevel::Degraded,
        DayLevel::PartialOutage,
        DayLevel::MajorOutage,
        DayLevel::Maintenance,
    ]
    .into_iter()
    .enumerate()
    .map(|(n, level)| UptimeDay {
        date: format!("2026-12-0{}", n + 1),
        percent: (level != DayLevel::NoData).then(|| Percent::from_milli(99_998)),
        downtime_secs: 2,
        level,
    })
    .collect();
    let component = |name: &str, state, uptime: bool| PublicComponent {
        id: "0123456789abcdef".into(),
        name: name.into(),
        state,
        uptime: uptime.then(|| {
            Arc::new(UptimeSummary {
                percent: Some(Percent::from_milli(99_998)),
                days: Vec::clone(&days),
            })
        }),
    };
    let incident = |resolved: bool| PublicIncident {
        id: meshuptime_domain::ids::IncidentId::from_uuid(uuid_from(1)),
        title: "Fixture incident".into(),
        impact: Some(meshuptime_domain::incident::Impact::Major),
        status: if resolved {
            PublicIncidentStatus::Resolved
        } else {
            PublicIncidentStatus::Identified
        },
        started_at: at(0),
        resolved_at: resolved.then(|| at(120_000)),
        components: vec!["Fixture component".into()],
        updates: vec![
            update(
                PublicUpdateStatus::Identified,
                Some("Line one\nhttps://example.com/"),
            ),
            update(PublicUpdateStatus::Investigating, None),
        ],
    };
    let window = |phase| PublicMaintenance {
        id: meshuptime_domain::ids::IncidentId::from_uuid(uuid_from(2)),
        title: "Fixture window".into(),
        phase,
        starts_at: at(0),
        ends_at: at(3_600_000),
        components: vec!["Fixture component".into()],
        updates: vec![update(PublicUpdateStatus::Scheduled, Some("Fixture note"))],
    };
    PublicSummary {
        page: PublicPage {
            slug: "fixture".into(),
            title: "Fixture status".into(),
            description: Some("Fixture description".into()),
            home_url: Some("https://example.com/".into()),
            uptime_days: 6,
        },
        overall: OverallState::PartialOutage,
        status_etag: "0123456789abcdef".into(),
        sections: vec![PublicSection {
            name: "Fixture section".into(),
            state: ComponentState::Outage,
            components: vec![
                component("Fixture component", ComponentState::Outage, true),
                component("Fixture plain", ComponentState::Unknown, false),
            ],
        }],
        incidents: PublicIncidents {
            active: vec![incident(false)],
            recent: vec![incident(true)],
        },
        maintenance: PublicMaintenanceWindows {
            active: vec![window(PublicPhase::InProgress)],
            upcoming: vec![window(PublicPhase::Scheduled)],
        },
        announcements: vec![PublicAnnouncement {
            id: meshuptime_domain::ids::ConfigDocId::from_uuid(uuid_from(3)),
            title: "Fixture notice".into(),
            body: "Fixture notice body".into(),
            severity: Severity::Warning,
            starts_at: Some(at(0)),
            ends_at: Some(at(86_400_000)),
            updated_at: at(0),
        }],
    }
}

/// `chars` characters of published text at its worst for a page: a little that needs escaping
/// and some multi-byte characters, then as many links as fit (a link is the costliest text to
/// render: `http://a` becomes about 60 bytes), and newlines.
pub fn bounds_text(chars: usize) -> String {
    let mut out: String = "<b>&\"'é漢\n".chars().cycle().take(chars.min(10)).collect();
    let links = "http://a ".chars().cycle();
    out.extend(links.take(chars - out.chars().count()));
    out
}

/// Every value of each enum the page shows, so a fixture reaches every label.
fn component_states() -> [ComponentState; 5] {
    use ComponentState::*;
    // An exhaustive match: a new state fails to compile here until it is listed.
    match Operational {
        Operational | Degraded | Outage | Maintenance | Unknown => {}
    }
    [Operational, Degraded, Outage, Maintenance, Unknown]
}

fn overall_states() -> [OverallState; 6] {
    use OverallState::*;
    match Operational {
        Operational | Degraded | PartialOutage | MajorOutage | Maintenance | Unknown => {}
    }
    [
        Operational,
        Degraded,
        PartialOutage,
        MajorOutage,
        Maintenance,
        Unknown,
    ]
}

fn update_statuses() -> [PublicUpdateStatus; 7] {
    use PublicUpdateStatus::*;
    match Investigating {
        Investigating | Identified | Monitoring | Resolved | Reopened | Scheduled | Cancelled => {}
    }
    [
        Investigating,
        Identified,
        Monitoring,
        Resolved,
        Reopened,
        Scheduled,
        Cancelled,
    ]
}

fn incident_statuses() -> [PublicIncidentStatus; 4] {
    use PublicIncidentStatus::*;
    match Investigating {
        Investigating | Identified | Monitoring | Resolved => {}
    }
    [Investigating, Identified, Monitoring, Resolved]
}

fn day_levels() -> [DayLevel; 6] {
    use DayLevel::*;
    match NoData {
        NoData | MajorOutage | PartialOutage | Degraded | Maintenance | Operational => {}
    }
    [
        NoData,
        MajorOutage,
        PartialOutage,
        Degraded,
        Maintenance,
        Operational,
    ]
}

fn severities() -> [Severity; 3] {
    use Severity::*;
    match Info {
        Info | Warning | Critical => {}
    }
    [Info, Warning, Critical]
}

fn impacts() -> [Option<meshuptime_domain::incident::Impact>; 4] {
    use meshuptime_domain::incident::Impact::*;
    match Minor {
        Minor | Major | Critical => {}
    }
    [None, Some(Minor), Some(Major), Some(Critical)]
}

/// The largest page the summary's bounds allow (the plan's Summary bounds and the page and
/// text limits), with every enum value the page shows: what startup renders each page
/// template with, so a page within the bounds never runs out of fuel.
pub fn bounds_summary() -> PublicSummary {
    use meshuptime_domain::incident::{MAX_MESSAGE_CHARS, MAX_TITLE_CHARS as INCIDENT_TITLE};
    use meshuptime_domain::status::{
        MAX_ACTIVE_INCIDENTS, MAX_ACTIVE_MAINTENANCE, MAX_ANNOUNCEMENT_BODY_CHARS,
        MAX_ANNOUNCEMENT_TITLE_CHARS, MAX_COMPONENT_NAME_CHARS, MAX_COMPONENTS,
        MAX_DESCRIPTION_CHARS, MAX_HOME_URL_CHARS, MAX_RECENT_INCIDENTS, MAX_SECTION_NAME_CHARS,
        MAX_SECTIONS, MAX_SHOWN_ANNOUNCEMENTS, MAX_SUMMARY_UPDATES, MAX_TITLE_CHARS,
        MAX_UPCOMING_MAINTENANCE, MAX_UPTIME_DAYS,
    };
    let at = |ms: i64| TimestampMs(1_796_651_000_000 + ms);
    let days = usize::from(MAX_UPTIME_DAYS);
    let levels = day_levels();
    let uptime = Arc::new(UptimeSummary {
        percent: Some(Percent::from_milli(99_998)),
        days: (0..days)
            .map(|n| {
                let level = levels[n % levels.len()];
                UptimeDay {
                    date: format!("2026-{:02}-{:02}", 1 + n / 28, 1 + n % 28),
                    percent: (level != DayLevel::NoData)
                        .then(|| Percent::from_milli(99_998 - u32::try_from(n).unwrap_or(0))),
                    downtime_secs: 86_400,
                    level,
                }
            })
            .collect(),
    });
    let states = component_states();
    let names: Vec<String> = (0..MAX_COMPONENTS)
        .map(|n| format!("{n:02}{}", bounds_text(MAX_COMPONENT_NAME_CHARS - 2)))
        .collect();
    let per_section = MAX_COMPONENTS.div_ceil(MAX_SECTIONS);
    let sections = names
        .chunks(per_section)
        .enumerate()
        .map(|(s, chunk)| PublicSection {
            name: bounds_text(MAX_SECTION_NAME_CHARS),
            state: states[s % states.len()],
            components: chunk
                .iter()
                .enumerate()
                .map(|(c, name)| PublicComponent {
                    id: format!("{:016x}", s * 100 + c),
                    name: name.clone(),
                    state: states[(s + c) % states.len()],
                    uptime: Some(uptime.clone()),
                })
                .collect(),
        })
        .collect();
    let statuses = update_statuses();
    let updates = |n: usize| -> Vec<PublicUpdate> {
        (0..MAX_SUMMARY_UPDATES)
            .map(|u| PublicUpdate {
                at: at(i64::try_from(u).unwrap_or(0) * 60_000),
                status: statuses[(n + u) % statuses.len()],
                message: (u % 5 != 4).then(|| bounds_text(MAX_MESSAGE_CHARS)),
            })
            .collect()
    };
    let incident_statuses = incident_statuses();
    let impacts = impacts();
    let incident = |n: usize, resolved: bool| PublicIncident {
        id: meshuptime_domain::ids::IncidentId::from_uuid(uuid_from(n as u128)),
        title: bounds_text(INCIDENT_TITLE),
        impact: impacts[n % impacts.len()],
        status: incident_statuses[n % incident_statuses.len()],
        started_at: at(0),
        resolved_at: resolved.then(|| at(3_600_000)),
        components: names.clone(),
        updates: updates(n),
    };
    let window = |n: usize, phase| PublicMaintenance {
        id: meshuptime_domain::ids::IncidentId::from_uuid(uuid_from(1000 + n as u128)),
        title: bounds_text(INCIDENT_TITLE),
        phase,
        starts_at: at(0),
        ends_at: at(3_600_000),
        components: names.clone(),
        updates: updates(n),
    };
    let severities = severities();
    PublicSummary {
        page: PublicPage {
            slug: "bounds".into(),
            title: bounds_text(MAX_TITLE_CHARS),
            description: Some(bounds_text(MAX_DESCRIPTION_CHARS)),
            home_url: Some(format!(
                "https://example.com/{}",
                "a".repeat(MAX_HOME_URL_CHARS - 20)
            )),
            uptime_days: MAX_UPTIME_DAYS,
        },
        overall: OverallState::MajorOutage,
        status_etag: "0123456789abcdef".into(),
        sections,
        incidents: PublicIncidents {
            active: (0..MAX_ACTIVE_INCIDENTS)
                .map(|n| incident(n, false))
                .collect(),
            recent: (0..MAX_RECENT_INCIDENTS)
                .map(|n| incident(n, true))
                .collect(),
        },
        maintenance: PublicMaintenanceWindows {
            active: (0..MAX_ACTIVE_MAINTENANCE)
                .map(|n| window(n, PublicPhase::InProgress))
                .collect(),
            upcoming: (0..MAX_UPCOMING_MAINTENANCE)
                .map(|n| window(n, PublicPhase::Scheduled))
                .collect(),
        },
        announcements: (0..MAX_SHOWN_ANNOUNCEMENTS)
            .map(|n| PublicAnnouncement {
                id: meshuptime_domain::ids::ConfigDocId::from_uuid(uuid_from(2000 + n as u128)),
                title: bounds_text(MAX_ANNOUNCEMENT_TITLE_CHARS),
                body: bounds_text(MAX_ANNOUNCEMENT_BODY_CHARS),
                severity: severities[n % severities.len()],
                starts_at: Some(at(0)),
                ends_at: (n % 2 == 0).then(|| at(86_400_000)),
                updated_at: at(0),
            })
            .collect(),
    }
}

/// One page per overall state (the bounds fixture shows one), each otherwise bare.
fn overall_fixtures() -> Vec<PublicSummary> {
    overall_states()
        .into_iter()
        .map(|overall| PublicSummary {
            overall,
            ..bare_fixture()
        })
        .collect()
}

/// The same page with nothing optional: no description, link, lists or bars.
fn bare_fixture() -> PublicSummary {
    let mut s = fixture_summary();
    s.page.description = None;
    s.page.home_url = None;
    s.page.uptime_days = 0;
    s.overall = OverallState::Unknown;
    for c in s.sections.iter_mut().flat_map(|s| s.components.iter_mut()) {
        c.uptime = None;
    }
    s.incidents = PublicIncidents {
        active: Vec::new(),
        recent: Vec::new(),
    };
    s.maintenance = PublicMaintenanceWindows {
        active: Vec::new(),
        upcoming: Vec::new(),
    };
    s.announcements = Vec::new();
    s
}

fn uuid_from(n: u128) -> uuid::Uuid {
    uuid::Uuid::from_u128(n)
}

/// Theme versions whose page template has rendered the bounds fixture in this process. The
/// version digests every template and asset, so an equal version renders it alike; the render
/// (about 20 MB of HTML) is done once per theme, not once per `Renderer`.
static BOUNDS_VALIDATED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn bounds_validated(version: &str) -> bool {
    BOUNDS_VALIDATED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|v| v == version)
}

fn remember_bounds_validated(version: &str) {
    let mut validated = BOUNDS_VALIDATED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !validated.iter().any(|v| v == version) {
        validated.push(version.to_string());
    }
}

impl Renderer {
    /// The embedded default theme, with `theme_dir`'s overrides when it is set. Every template
    /// parses and every required one renders the fixtures, or this fails naming the file.
    pub fn new(theme_dir: Option<&Path>) -> Result<Renderer, ThemeError> {
        let overrides = match theme_dir {
            Some(dir) => read_overrides(dir)?,
            None => Overrides::default(),
        };
        let mut templates: BTreeMap<String, String> = EMBEDDED_TEMPLATES
            .iter()
            .map(|(n, s)| ((*n).to_string(), (*s).to_string()))
            .collect();
        let mut sources: BTreeMap<String, String> = templates
            .keys()
            .map(|n| (n.clone(), format!("embedded theme: templates/{n}")))
            .collect();
        for (name, source) in overrides.templates {
            if let Some(dir) = theme_dir {
                sources.insert(
                    name.clone(),
                    dir.join("templates").join(&name).display().to_string(),
                );
            }
            templates.insert(name, source);
        }
        let mut assets: BTreeMap<String, Asset> = EMBEDDED_ASSETS
            .iter()
            .map(|(n, b)| {
                (
                    (*n).to_string(),
                    Asset {
                        bytes: Bytes::from_static(b),
                        content_type: content_type(extension(n)),
                    },
                )
            })
            .collect();
        for (name, bytes) in overrides.assets {
            let content_type = content_type(&extension(&name).to_ascii_lowercase());
            assets.insert(
                name,
                Asset {
                    bytes: Bytes::from(bytes),
                    content_type,
                },
            );
        }
        let version = theme_version(&templates, &assets);
        let mut env = environment();
        let source_of = |name: &str| sources.get(name).cloned().unwrap_or_else(|| name.into());
        for (name, source) in templates {
            let path = source_of(&name);
            env.add_template_owned(name, source)
                .map_err(|e| ThemeError::Template {
                    path,
                    error: e.to_string(),
                })?;
        }
        let asset_names: Vec<String> = assets.keys().cloned().collect();
        let mut renderer = Renderer {
            env,
            version,
            assets,
            asset_names,
            errors: BTreeMap::new(),
        };
        // Startup validation: every required template renders the fixtures within its fuel: a
        // page with every optional part, a bare one, one per overall state, and the largest page
        // the summary's bounds allow.
        let base = Base::public("/fixture", &renderer.version);
        let mut fixtures = vec![
            ("full".to_string(), fixture_summary()),
            ("bare".to_string(), bare_fixture()),
        ];
        fixtures.extend(
            overall_fixtures()
                .into_iter()
                .map(|s| (format!("overall {:?}", s.overall), s)),
        );
        for (name, fixture) in &fixtures {
            for preview in [false, true] {
                let base = Base {
                    preview,
                    ..base.clone()
                };
                renderer
                    .render("page.html", renderer.page_context(fixture, &base))
                    .map_err(|e| ThemeError::Template {
                        path: source_of("page.html"),
                        error: format!("{e} (rendering the {name} fixture)"),
                    })?;
            }
        }
        let s = &fixtures[0].1;
        let sample = &s.incidents.active[0];
        let detail = PublicIncidentDetail {
            id: sample.id,
            kind: FeedItemKind::Incident,
            title: sample.title.clone(),
            impact: sample.impact,
            status: sample.status.into(),
            started_at: sample.started_at,
            ends_at: None,
            resolved_at: None,
            components: sample.components.clone(),
            updates: sample.updates.clone().into(),
        };
        let item = FeedItem {
            id: sample.id.as_uuid(),
            kind: FeedItemKind::Incident,
            title: sample.title.clone(),
            status: FeedStatus::Investigating,
            updated_at: sample.started_at,
            published_at: sample.started_at,
            text: "Fixture update".into(),
        };
        let ctx = renderer.incident_context(s, &base, &detail);
        renderer
            .render("incident.html", ctx)
            .map_err(|e| ThemeError::Template {
                path: source_of("incident.html"),
                error: e.to_string(),
            })?;
        for name in ["feed.rss.xml", "feed.atom.xml"] {
            for items in [&[][..], std::slice::from_ref(&item)] {
                let ctx = renderer.feed_context(
                    s,
                    &base,
                    items,
                    "https://status.example",
                    sample.started_at,
                );
                renderer
                    .render(name, ctx)
                    .map_err(|e| ThemeError::Template {
                        path: source_of(name),
                        error: e.to_string(),
                    })?;
            }
        }
        if !bounds_validated(&renderer.version) {
            renderer
                .render("page.html", renderer.page_context(&bounds_summary(), &base))
                .map_err(|e| ThemeError::Template {
                    path: source_of("page.html"),
                    error: format!(
                        "{e} (rendering the bounds fixture: the largest page the summary's bounds allow)"
                    ),
                })?;
            remember_bounds_validated(&renderer.version);
        }
        for status in ERROR_STATUSES {
            let body = renderer
                .render("error.html", renderer.error_context(status))
                .map_err(|e| ThemeError::Template {
                    path: source_of("error.html"),
                    error: e.to_string(),
                })?;
            renderer.errors.insert(status, Bytes::from(body));
        }
        Ok(renderer)
    }

    /// The theme's version: 12 hex digits.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Every asset's name.
    pub fn asset_names(&self) -> &[String] {
        &self.asset_names
    }

    /// The asset `file` of theme version `version`.
    pub fn asset(&self, version: &str, file: &str) -> Option<ThemeAsset> {
        if version != self.version {
            return None;
        }
        self.assets.get(file).map(|a| ThemeAsset {
            bytes: a.bytes.clone(),
            content_type: a.content_type,
        })
    }

    /// The error page for `status` (rendered at startup; a status without one gets the 500
    /// page).
    pub fn error_page(&self, status: u16) -> Bytes {
        self.errors
            .get(&status)
            .or_else(|| self.errors.get(&500))
            .cloned()
            .unwrap_or_default()
    }

    fn theme_value(&self) -> Value {
        context! {
            version => self.version.clone(),
            assets => self.asset_names.clone(),
        }
    }

    fn page_context(&self, summary: &PublicSummary, base: &Base) -> Value {
        let prefix = base.path.trim_end_matches('/');
        context! {
            page => Value::from(Serde(&summary.page)),
            summary => Value::from(Serde(summary)),
            urls => context! {
                base => base.path.clone(),
                summary_json => base.summary_json.clone(),
                assets => base.assets.clone(),
                prefix => prefix,
                feed_rss => format!("{prefix}/feed.rss"),
                feed_atom => format!("{prefix}/feed.atom"),
                events => format!("{prefix}/events"),
            },
            theme => self.theme_value(),
            preview => base.preview,
            live => false,
        }
    }

    fn incident_context(
        &self,
        summary: &PublicSummary,
        base: &Base,
        incident: &PublicIncidentDetail,
    ) -> Value {
        context! { incident => Value::from(Serde(incident)), ..self.page_context(summary, base) }
    }

    fn feed_context(
        &self,
        summary: &PublicSummary,
        base: &Base,
        items: &[FeedItem],
        origin: &str,
        updated_at: TimestampMs,
    ) -> Value {
        let updated = items
            .first()
            .map_or(updated_at, |i| i.updated_at.max(updated_at));
        context! { items => Value::from(Serde(items)), origin => origin, updated => updated.to_rfc3339(), ..self.page_context(summary, base) }
    }

    pub(crate) fn incident(
        &self,
        snapshot: &PageSnapshot,
        base: &Base,
        incident: &PublicIncidentDetail,
    ) -> Result<Bytes, RenderFailed> {
        self.output(
            "incident.html",
            self.incident_context(&snapshot.summary, base, incident),
        )
    }

    pub(crate) fn feed(
        &self,
        snapshot: &PageSnapshot,
        base: &Base,
        origin: &str,
        atom: bool,
    ) -> Result<Bytes, RenderFailed> {
        let name = if atom {
            "feed.atom.xml"
        } else {
            "feed.rss.xml"
        };
        let ctx = self.feed_context(
            &snapshot.summary,
            base,
            &snapshot.feed,
            origin,
            snapshot.updated_at,
        );
        self.output(name, ctx)
    }

    fn error_context(&self, status: u16) -> Value {
        let (title, message) = error_text(status);
        context! {
            error => context! { status => status, title => title, message => message },
            urls => context! { assets => format!("/_assets/{}", self.version) },
            theme => self.theme_value(),
            preview => false,
        }
    }

    fn render(&self, template: &str, ctx: Value) -> Result<String, Error> {
        self.env.get_template(template)?.render(ctx)
    }

    /// `summary` as HTML, linking as `base` says. A failure is logged and counted, and only
    /// [`RenderFailed`] is returned: the reason is not for a response.
    pub fn render_summary(
        &self,
        summary: &PublicSummary,
        base: &Base,
    ) -> Result<Bytes, RenderFailed> {
        self.output("page.html", self.page_context(summary, base))
    }

    fn output(&self, name: &'static str, context: Value) -> Result<Bytes, RenderFailed> {
        match self.render(name, context) {
            Ok(mut text) => {
                if name.ends_with(".xml") {
                    // Auto-escaping handles markup; XML 1.0 also forbids some Unicode scalars.
                    text.retain(|c| matches!(c, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}'));
                }
                Ok(Bytes::from(text))
            }
            Err(error) => {
                metrics::counter!(STATUS_RENDER_ERRORS_TOTAL, "template" => name).increment(1);
                tracing::error!(template = name, error = %error, "rendering a status page failed");
                Err(RenderFailed)
            }
        }
    }

    /// The fuel rendering `summary` takes (`Err`: it does not render within [`FUEL`]).
    pub fn page_fuel(&self, summary: &PublicSummary, base: &Base) -> Result<u64, String> {
        let captured = self
            .env
            .get_template("page.html")
            .and_then(|t| t.render_captured(self.page_context(summary, base)))
            .map_err(|e| e.to_string())?;
        Ok(captured.state().fuel_levels().map_or(0, |(used, _)| used))
    }

    /// The page of a board snapshot (pure: the same snapshot and base give the same bytes).
    pub fn render_page(&self, snapshot: &PageSnapshot, base: &Base) -> Result<Bytes, RenderFailed> {
        self.render_summary(&snapshot.summary, base)
    }

    pub(crate) fn render_public(
        &self,
        snapshot: &PageSnapshot,
        base: &Base,
        enabled: bool,
    ) -> Result<Bytes, RenderFailed> {
        self.output(
            "page.html",
            context! { live => enabled, ..self.page_context(&snapshot.summary, base) },
        )
    }

    /// The error page for `status` (pure, like [`Renderer::render_page`]).
    pub fn render_error(&self, status: u16) -> Bytes {
        self.error_page(status)
    }
}

impl PageRenderer for Renderer {
    fn theme_version(&self) -> &str {
        &self.version
    }

    fn render_preview(
        &self,
        summary: &PublicSummary,
        links: &PreviewLinks,
    ) -> Result<Bytes, RenderFailed> {
        self.render_summary(
            summary,
            &Base {
                path: links.base.clone(),
                summary_json: links.summary_json.clone(),
                assets: links.assets.clone(),
                preview: true,
            },
        )
    }

    fn asset(&self, version: &str, file: &str) -> Option<ThemeAsset> {
        Renderer::asset(self, version, file)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_format_times() {
        assert_eq!(
            datetime_filter("2026-12-07T14:03:00.000Z").unwrap(),
            "7 Dec 2026, 14:03 UTC"
        );
        assert_eq!(
            rfc3339_filter("2026-12-07T14:03:00.123Z").unwrap(),
            "2026-12-07T14:03:00Z"
        );
        assert_eq!(
            rfc822_filter("2026-12-07T14:03:00.000Z").unwrap(),
            "Mon, 07 Dec 2026 14:03:00 +0000"
        );
        assert!(datetime_filter("yesterday").is_err());
    }
}
