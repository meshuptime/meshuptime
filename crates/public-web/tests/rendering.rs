#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The theme (design D16): the embedded default, branded from `site/`; escaping; filters;
//! overrides and their validation; fuel.

use meshuptime_application::{PageRenderer, PreviewLinks};
use meshuptime_domain::status::{ComponentState, PublicSummary};
use meshuptime_public_web::{
    Base, FUEL, MAX_THEME_FILE_BYTES, Renderer, bounds_summary, bounds_text, default_assets,
    default_templates, fixture_summary, paragraphs,
};
use std::path::{Path, PathBuf};

fn render(renderer: &Renderer, summary: &PublicSummary, prefix: &str) -> String {
    let base = Base::public(prefix, renderer.version());
    String::from_utf8(renderer.render_summary(summary, &base).unwrap().to_vec()).unwrap()
}

fn site(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../site")
        .join(path)
}

fn assert_attribution(html: &str) {
    let (_, credit) = html
        .split_once(r#"<a class="powered" href="https://www.meshuptime.dev/">"#)
        .expect("footer links to the MeshUptime homepage");
    let (label, _) = credit.split_once("</a>").unwrap();
    assert!(label.contains("Powered by meshuptime"));
}

#[test]
fn the_default_theme_renders_the_fixture() {
    let r = Renderer::new(None).unwrap();
    let v = r.version();
    assert_eq!(v.len(), 12);
    assert!(
        v.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    assert_eq!(
        Renderer::new(None).unwrap().version(),
        v,
        "the version is the theme's digest"
    );
    let summary = fixture_summary();
    let html = render(&r, &summary, "/acme");
    for expected in [
        "<!doctype html>",
        "<title>Fixture status</title>",
        &format!(r#"<link rel="stylesheet" href="/_assets/{v}/style.css">"#),
        &format!(r#"href="/_assets/{v}/favicon.svg""#),
        &format!(r#"src="/_assets/{v}/mark.svg""#),
        r#"<main id="mu-main">"#,
        r#"<meta name="mu-status" content="0123456789abcdef">"#,
        r#"<meta http-equiv="refresh" content="60">"#,
        r#"<a class="brand" href="/acme">"#,
        r#"<a href="/acme/summary.json">"#,
        // States in words as well as colour.
        "Partial outage",
        r#"<span class="state state-outage">Outage</span>"#,
        r#"data-day="2026-12-05: Major outage, 99.998%""#,
        r#"data-day="2026-12-01: No data""#,
        "99.998% uptime",
        "Last 6 days",
        "Fixture incident",
        "Fixture window",
        "Upcoming maintenance",
        "Resolved in the last 14 days",
        "Fixture notice",
        "Fixture description",
        // Times through the filters.
        "<time datetime=\"2026-12-07T13:43:20Z\">7 Dec 2026, 13:43 UTC</time>",
        // Published text through `paragraphs`.
        r#"Line one<br>"#,
        r#"<a href="https://example.com/" rel="nofollow ugc noopener">https://example.com/</a>"#,
    ] {
        assert!(html.contains(expected), "missing {expected:?} in\n{html}");
    }
    assert_attribution(&html);
    assert!(!html.contains("Preview — not published"));
    // On its own domain, links are below `/`.
    let html = render(&r, &summary, "");
    assert!(html.contains(r#"<a class="brand" href="/">"#), "{html}");
    assert!(html.contains(r#"<a href="/summary.json">"#), "{html}");
    // The same summary and base give the same bytes.
    assert_eq!(render(&r, &summary, ""), html);
    // The preview shows its banner, and links where it is told to.
    let preview = r
        .render_preview(
            &summary,
            &PreviewLinks {
                base: "/api/v1/status-pages/x/preview.html".into(),
                summary_json: "/api/v1/status-pages/x/preview".into(),
                assets: format!("/api/v1/status-pages/assets/{v}"),
            },
        )
        .unwrap();
    let preview = String::from_utf8(preview.to_vec()).unwrap();
    assert!(preview.contains("Preview — not published"), "{preview}");
    assert!(preview.contains(&format!(
        r#"href="/api/v1/status-pages/assets/{v}/style.css""#
    )));
    assert!(!preview.contains("/_assets/"));
    assert_attribution(&preview);
    assert!(!preview.contains("/incidents/"));
    // Every error page renders.
    for status in [404u16, 405, 429, 500, 503] {
        let page = String::from_utf8(r.render_error(status).to_vec()).unwrap();
        assert!(page.contains(&status.to_string()), "{page}");
        assert_attribution(&page);
    }
}

#[test]
fn active_updates_are_readable_before_history_and_without_scripts() {
    let renderer = Renderer::new(None).unwrap();
    let mut summary = fixture_summary();
    summary.incidents.active[0].updates[1].message = Some("Earlier report".into());
    let html = render(&renderer, &summary, "/status");
    let latest = html.find("Line one").unwrap();
    let older = html.find("Earlier report").unwrap();
    let services = html.find("Fixture section").unwrap();
    assert!(latest < older && older < services);
    assert!(html[latest..older].contains("<summary>"));
    assert!(html[older..services].contains("</details>"));
    assert!(services < html.find("Upcoming maintenance").unwrap());
    assert!(services < html.find("Resolved in the last 14 days").unwrap());
    assert!(!html.contains("<script"));
}

#[test]
fn unknown_services_do_not_receive_an_all_clear() {
    let r = Renderer::new(None).unwrap();
    let mut s = fixture_summary();
    s.sections[0].components[0].state = ComponentState::Operational;
    s.sections[0].state = ComponentState::Operational;
    s.overall = meshuptime_domain::status::OverallState::Operational;
    s.incidents.active.clear();
    s.maintenance.active.clear();
    let html = render(&r, &s, "");
    assert!(html.contains("2 services (1 unknown)"));
    assert!(!html.contains("All systems operational"));
}

#[test]
fn daily_history_has_a_text_alternative_and_can_be_disabled() {
    let r = Renderer::new(None).unwrap();
    let mut s = fixture_summary();
    let html = render(&r, &s, "");
    // A single disclosure per history, not a tab stop per day. Day details are available
    // to touch and keyboard users, not only as a hover tooltip.
    assert_eq!(html.matches("<table").count(), 1);
    let table = html
        .split_once("<table")
        .unwrap()
        .1
        .split_once("</table>")
        .unwrap()
        .0;
    for day in &s.sections[0].components[0].uptime.as_ref().unwrap().days {
        assert!(table.contains(&day.date));
    }
    for value in ["No data", "Maintenance", "Major outage", "99.998%"] {
        assert!(table.contains(value));
    }
    s.page.uptime_days = 0;
    s.sections[0].components[0].uptime = None;
    let html = render(&r, &s, "");
    assert!(!html.contains("<table") && !html.contains("data-day="));
    assert!(!html.contains("Last 0 days"));
    assert!(html.contains("Fixture plain") && html.contains("Unknown"));
}

#[test]
fn brand_assets_match_the_site() {
    let assets: Vec<(&str, &[u8])> = default_assets().collect();
    let asset = |name: &str| assets.iter().find(|(n, _)| *n == name).unwrap().1;
    assert_eq!(
        asset("mark.svg"),
        std::fs::read(site("src/assets/mark.svg")).unwrap(),
        "mark.svg drifted from site/src/assets/mark.svg"
    );
    assert_eq!(
        asset("favicon.svg"),
        std::fs::read(site("public/favicon.svg")).unwrap(),
        "favicon.svg drifted from site/public/favicon.svg"
    );
    // The brand tokens of site/src/styles/theme.css, dark and light.
    let theme = std::fs::read_to_string(site("src/styles/theme.css")).unwrap();
    let css = std::str::from_utf8(asset("style.css")).unwrap();
    let block = |text: &str, opener: &str| -> String {
        let start = text.find(opener).unwrap_or_else(|| panic!("no {opener}"));
        let rest = &text[start + opener.len()..];
        rest[..rest.find('}').unwrap()].to_string()
    };
    let tokens = |block: &str| -> Vec<(String, String)> {
        block
            .split(';')
            .filter_map(|decl| decl.trim().split_once(':'))
            .filter(|(name, _)| name.trim().starts_with("--mu-"))
            .map(|(n, v)| (n.trim().to_string(), v.trim().to_string()))
            .collect()
    };
    let dark = tokens(&block(&theme, ":root {"));
    let light = tokens(&block(&theme, ":root[data-theme='light'] {"));
    assert_eq!(dark.len(), 5, "{dark:?}");
    assert_eq!(light.len(), 3, "{light:?}");
    let css_dark = tokens(&block(css, ":root {"));
    let css_light = tokens(&block(
        css,
        "@media (prefers-color-scheme: light) {\n  :root {",
    ));
    for token in &dark {
        assert!(
            css_dark.contains(token),
            "{token:?} not in style.css's :root"
        );
    }
    for token in &light {
        assert!(
            css_light.contains(token),
            "{token:?} not in style.css's light :root"
        );
    }
    // The site's system font stacks: no font files.
    let system = std::fs::read_to_string(site("public/assets/system.css")).unwrap();
    for stack in [
        r#"system-ui, -apple-system, "Segoe UI", sans-serif"#,
        r#"ui-monospace, "SFMono-Regular", Menlo, Consolas, monospace"#,
    ] {
        assert!(system.contains(stack) && css.contains(stack), "{stack}");
    }
    assert!(!css.contains("@font-face") && !css.contains("url("));
}

#[test]
fn templates_never_use_safe_or_inline_styles_or_scripts() {
    let forbidden = [
        "|safe",
        "| safe",
        "style=",
        "<style",
        "<script",
        "javascript:",
    ];
    for (name, source) in default_templates() {
        let source = source.replace(
            r#"<script src="{{ urls.assets }}/live.js" defer></script>"#,
            "",
        );
        for f in forbidden {
            assert!(!source.contains(f), "{name} contains {f:?}");
        }
        assert!(
            !source.contains(" on")
                || !source
                    .split_whitespace()
                    .any(|w| w.starts_with("on") && w.contains('=')),
            "{name} has an event handler attribute"
        );
    }
    let r = Renderer::new(None).unwrap();
    let mut pages = vec![render(&r, &fixture_summary(), "/acme")];
    for status in [404u16, 405, 429, 500, 503] {
        pages.push(String::from_utf8(r.render_error(status).to_vec()).unwrap());
    }
    for html in pages {
        for f in ["style=", "<style", "<script", "javascript:"] {
            assert!(!html.contains(f), "rendered {f:?}");
        }
        let lower = html.to_ascii_lowercase();
        for attr in [" onclick=", " onload=", " onerror=", " onmouseover="] {
            assert!(!lower.contains(attr), "rendered {attr}");
        }
    }
}

#[test]
fn html_escapes_everything() {
    let r = Renderer::new(None).unwrap();
    let mut s = fixture_summary();
    let evil = "<script>alert(1)</script>";
    let attr = r#"" onmouseover="x"#;
    s.page.title = evil.into();
    s.page.description = Some(format!("{evil}{attr}"));
    s.page.home_url = Some(format!("https://example.com/{attr}"));
    s.sections[0].name = attr.into();
    s.sections[0].components[0].name = format!("{evil}{attr}");
    s.sections[0].components[0].state = ComponentState::Degraded;
    s.incidents.active[0].title = evil.into();
    s.incidents.active[0].components = vec![attr.into()];
    s.incidents.active[0].updates[0].message = Some(format!("{evil}\n{attr}"));
    s.announcements[0].title = attr.into();
    s.announcements[0].body = evil.into();
    s.maintenance.upcoming[0].title = evil.into();
    let html = render(&r, &s, "/acme");
    assert!(!html.contains("<script"), "{html}");
    assert!(!html.contains("onmouseover=\"x"), "{html}");
    assert!(!html.contains("\" onmouseover"), "{html}");
    assert!(html.contains("&lt;script&gt;alert(1)&lt;"), "{html}");
    // The error pages hold nothing from a request at all.
    for status in [404u16, 405, 429, 500, 503] {
        let page = String::from_utf8(r.render_error(status).to_vec()).unwrap();
        assert!(!page.contains("alert") && !page.contains("onmouseover"));
    }
}

#[test]
fn paragraphs_autolinks_without_injection() {
    let link = |url: &str| format!(r#"<a href="{url}" rel="nofollow ugc noopener">{url}</a>"#);
    for (text, expected) in [
        ("plain text", "plain text".to_string()),
        ("a < b & c > d", "a &lt; b &amp; c &gt; d".to_string()),
        ("one\ntwo\r\nthree", "one<br>\ntwo<br>\nthree".to_string()),
        (
            "see https://example.com/x?a=1&b=2.",
            format!("see {}.", link("https://example.com/x?a=1&amp;b=2")),
        ),
        (
            "(at https://example.com/a)",
            format!("(at {})", link("https://example.com/a")),
        ),
        (
            "https://example.com/wiki/A_(b)",
            link("https://example.com/wiki/A_(b)"),
        ),
        ("HTTP://EXAMPLE.COM/", link("HTTP://EXAMPLE.COM/")),
        // The link ends where it could break out of the attribute or the tag.
        (
            r#"https://x.example/"onmouseover="alert(1)"#,
            format!(
                "{}&quot;onmouseover=&quot;alert(1)",
                link("https://x.example/")
            ),
        ),
        (
            "https://x.example/'><script>alert(1)</script>",
            format!(
                "{}&#x27;&gt;&lt;script&gt;alert(1)&lt;/script&gt;",
                link("https://x.example/")
            ),
        ),
        // Other schemes are text.
        (
            "javascript:alert(1) data:text/html,x ftp://x.example",
            "javascript:alert(1) data:text/html,x ftp://x.example".to_string(),
        ),
        ("https:// alone", "https:// alone".to_string()),
        (
            "two https://a.example and http://b.example",
            format!(
                "two {} and {}",
                link("https://a.example"),
                link("http://b.example")
            ),
        ),
    ] {
        assert_eq!(paragraphs(text), expected, "{text:?}");
    }
}

/// An override directory with `files` (relative paths and contents).
fn theme(files: &[(&str, &[u8])]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (path, bytes) in files {
        let path = dir.path().join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }
    dir
}

#[test]
fn an_override_replaces_and_adds_but_never_js() {
    let dir = theme(&[
        (
            "templates/error.html",
            b"{% extends \"base.html\" %}{% block main %}<p class=\"mine\">{{ error.title }}</p>{% endblock %}",
        ),
        ("templates/extra.html", b"<p>{{ page.title }}</p>"),
        ("assets/style.css", b"body { color: red; }"),
        ("assets/logo.svg", b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>"),
    ]);
    let r = Renderer::new(Some(dir.path())).unwrap();
    let default = Renderer::new(None).unwrap();
    assert_ne!(
        r.version(),
        default.version(),
        "the version covers overrides"
    );
    let page = String::from_utf8(r.render_error(404).to_vec()).unwrap();
    assert!(page.contains(r#"<p class="mine">Not found</p>"#), "{page}");
    let css = r.asset(r.version(), "style.css").unwrap();
    assert_eq!(&css.bytes[..], b"body { color: red; }");
    assert_eq!(css.content_type, "text/css; charset=utf-8");
    let logo = r.asset(r.version(), "logo.svg").unwrap();
    assert_eq!(logo.content_type, "image/svg+xml");
    assert!(r.asset_names().contains(&"logo.svg".to_string()));
    assert!(r.asset(r.version(), "mark.svg").is_some(), "the rest stays");
    assert!(
        r.asset(default.version(), "style.css").is_none(),
        "only the current version"
    );
    assert!(r.asset(r.version(), "../style.css").is_none());
    // The page template sees the asset list.
    let dir = theme(&[(
        "templates/page.html",
        b"{% extends \"base.html\" %}{% block main %}{% if \"logo.svg\" in theme.assets %}LOGO{% else %}NONE{% endif %}{% endblock %}",
    ), ("assets/logo.svg", b"<svg/>")]);
    let r = Renderer::new(Some(dir.path())).unwrap();
    assert!(render(&r, &fixture_summary(), "/a").contains("LOGO"));

    // A theme serves no JavaScript, under any name.
    for name in [
        "assets/live.js",
        "assets/app.js",
        "assets/x.mjs",
        "assets/X.JS",
        "templates/x.js",
    ] {
        let dir = theme(&[(name, b"alert(1)")]);
        let e = Renderer::new(Some(dir.path())).unwrap_err().to_string();
        assert!(e.contains("JavaScript"), "{name}: {e}");
        assert!(
            e.contains(Path::new(name).file_name().unwrap().to_str().unwrap()),
            "{e}"
        );
    }
}

#[test]
fn override_validation_names_the_file() {
    let error = |files: &[(&str, &[u8])]| {
        let dir = theme(files);
        (
            Renderer::new(Some(dir.path())).unwrap_err().to_string(),
            dir,
        )
    };
    // A syntax error: the file and the line.
    let (e, _d) = error(&[(
        "templates/page.html",
        b"{% extends \"base.html\" %}\n{% block main %}\n{% if %}\n{% endblock %}",
    )]);
    assert!(e.contains("templates/page.html"), "{e}");
    assert!(
        e.contains("syntax error") && e.contains("page.html:3"),
        "{e}"
    );
    // An undefined variable is an error when the fixture renders.
    let (e, _d) = error(&[(
        "templates/page.html",
        b"{% extends \"base.html\" %}\n{% block main %}\n{{ page.nonexistent }}\n{% endblock %}",
    )]);
    assert!(e.contains("templates/page.html"), "{e}");
    assert!(e.contains("undefined") && e.contains("page.html:3"), "{e}");
    let (e, _d) = error(&[("templates/error.html", b"{{ nope }}")]);
    assert!(
        e.contains("templates/error.html") && e.contains("undefined"),
        "{e}"
    );
    // Extensions, sizes, symlinks, dotfiles and anything that is not templates/ or assets/.
    let (e, _d) = error(&[("assets/page.exe", b"x")]);
    assert!(
        e.contains("assets/page.exe") && e.contains("extensions"),
        "{e}"
    );
    let (e, _d) = error(&[("templates/page.txt", b"x")]);
    assert!(
        e.contains("templates/page.txt") && e.contains("extensions"),
        "{e}"
    );
    let big = vec![b'a'; MAX_THEME_FILE_BYTES as usize + 1];
    let (e, _d) = error(&[("assets/big.txt", &big)]);
    assert!(e.contains("assets/big.txt") && e.contains("at most"), "{e}");
    let (e, _d) = error(&[("assets/.hidden.css", b"x")]);
    assert!(e.contains(".hidden.css") && e.contains("dotfiles"), "{e}");
    let (e, _d) = error(&[(".git/config", b"x")]);
    assert!(e.contains(".git") && e.contains("dotfiles"), "{e}");
    let (e, _d) = error(&[("README.md", b"x")]);
    assert!(
        e.contains("README.md") && e.contains("templates/ and assets/"),
        "{e}"
    );
    let (e, _d) = error(&[("assets/fonts/a.woff2", b"x")]);
    assert!(
        e.contains("assets/fonts") && e.contains("subdirectories"),
        "{e}"
    );
    let (e, _d) = error(&[("assets/bad name.css", b"x")]);
    assert!(e.contains("bad name.css"), "{e}");
    #[cfg(unix)]
    {
        let dir = theme(&[("assets/real.css", b"x")]);
        std::os::unix::fs::symlink("/etc/hosts", dir.path().join("assets/link.css")).unwrap();
        let e = Renderer::new(Some(dir.path())).unwrap_err().to_string();
        assert!(
            e.contains("assets/link.css") && e.contains("symlinks"),
            "{e}"
        );
    }
    let files: Vec<(String, Vec<u8>)> = (0..201)
        .map(|n| (format!("assets/f{n:03}.txt"), b"x".to_vec()))
        .collect();
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_slice()))
        .collect();
    let (e, _d) = error(&refs);
    assert!(e.contains("at most 200 files"), "{e}");
    let half = vec![b'a'; 2 * 1024 * 1024];
    let files: Vec<(String, Vec<u8>)> = (0..6)
        .map(|n| (format!("assets/f{n}.txt"), half.clone()))
        .collect();
    let refs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(p, b)| (p.as_str(), b.as_slice()))
        .collect();
    let (e, _d) = error(&refs);
    assert!(e.contains("in all"), "{e}");
    let missing = Path::new("/nonexistent/meshuptime-theme");
    let e = Renderer::new(Some(missing)).unwrap_err().to_string();
    assert!(e.contains("/nonexistent/meshuptime-theme"), "{e}");
}

#[test]
fn fuel_bounds_a_runaway_template() {
    let dir = theme(&[(
        "templates/page.html",
        b"{% extends \"base.html\" %}\n{% block main %}{% for a in range(1000) %}{% for b in range(1000) %}x{% endfor %}{% endfor %}{% endblock %}",
    )]);
    let e = Renderer::new(Some(dir.path())).unwrap_err().to_string();
    assert!(e.contains("templates/page.html"), "{e}");
    assert!(e.contains("fuel"), "{e}");
}

#[cfg(unix)]
#[test]
fn configmap_generation_is_read_but_the_live_script_cannot_be_replaced() {
    use std::os::unix::fs::symlink;
    let dir = theme(&[("..2026_12_08/assets/style.css", b"/* projected theme */")]);
    symlink("..2026_12_08", dir.path().join("..data")).unwrap();
    symlink("..data/assets", dir.path().join("assets")).unwrap();
    let r = Renderer::new(Some(dir.path())).unwrap();
    assert_eq!(
        r.asset(r.version(), "style.css").unwrap().bytes.as_ref(),
        b"/* projected theme */"
    );
    std::fs::write(dir.path().join("assets/live.js"), "// replacement").unwrap();
    assert!(
        Renderer::new(Some(dir.path()))
            .unwrap_err()
            .to_string()
            .contains("scripts are not allowed")
    );
}

/// Fix round 1: the largest page the summary's bounds allow (50 components with 90 days of
/// bars; 50 active and 25 recent incidents and 20 + 20 maintenance windows, each with 20
/// updates of 1500 characters of link-dense text; 10 announcements of 2000 characters) renders
/// within the fuel, with room to spare.
#[test]
fn the_bounds_fixture_renders_within_its_fuel() {
    let s = bounds_summary();
    let components: usize = s.sections.iter().map(|s| s.components.len()).sum();
    assert_eq!(components, 50);
    assert!(
        s.sections.iter().flat_map(|s| &s.components).all(|c| c
            .uptime
            .as_ref()
            .unwrap()
            .days
            .len()
            == 90)
    );
    assert_eq!(
        (s.incidents.active.len(), s.incidents.recent.len()),
        (50, 25)
    );
    assert_eq!(
        (s.maintenance.active.len(), s.maintenance.upcoming.len()),
        (20, 20)
    );
    assert!(s.incidents.active.iter().all(|i| i.updates.len() == 20));
    assert_eq!(s.announcements.len(), 10);
    assert_eq!(bounds_text(1500).chars().count(), 1500);
    let r = Renderer::new(None).unwrap();
    let base = Base::public("/bounds", r.version());
    let used = r.page_fuel(&s, &base).unwrap();
    assert!(
        used <= FUEL / 4 * 3,
        "{used} of {FUEL} fuel: under a quarter to spare"
    );
    let html = render(&r, &s, "/bounds");
    assert!(html.contains(r#"<a href="http://a" rel="nofollow ugc noopener">http://a</a>"#));
    assert!(html.contains("&lt;b&gt;&amp;&quot;&#x27;é漢<br>"));
}

/// Startup validation renders the bounds fixture too, so an override that cannot render a page
/// within the bounds stops startup, naming its file.
#[test]
fn the_bounds_fixture_validates_overrides() {
    // Fine on a small page: each update's message linked and written ten times.
    let ten = "{{ u.message|paragraphs }}".repeat(10);
    let source = format!(
        "{{% extends \"base.html\" %}}{{% block main %}}{{% for i in summary.incidents.active + summary.incidents.recent %}}{{% for u in i.updates %}}{{% if u.message %}}{ten}{{% endif %}}{{% endfor %}}{{% endfor %}}{{% endblock %}}"
    );
    let dir = theme(&[("templates/page.html", source.as_bytes())]);
    let small = Renderer::new(None).unwrap();
    assert!(
        small
            .page_fuel(&fixture_summary(), &Base::public("/a", small.version()))
            .is_ok()
    );
    let e = Renderer::new(Some(dir.path())).unwrap_err().to_string();
    assert!(e.contains("templates/page.html"), "{e}");
    assert!(e.contains("fuel") && e.contains("bounds"), "{e}");
}

/// Every label the default page maps a state to exists: under strict undefined a missing one is
/// an error, so each value of each enum is rendered.
#[test]
fn every_label_renders_under_strict_undefined() {
    use meshuptime_domain::status::{OverallState, PublicIncidentStatus, PublicUpdateStatus};
    let r = Renderer::new(None).unwrap();
    // The bounds fixture holds every component state, day level, update and incident status,
    // impact and severity.
    let html = render(&r, &bounds_summary(), "/bounds");
    for label in [
        // Component and section states.
        ">Operational</span>",
        ">Degraded</span>",
        ">Outage</span>",
        ">Maintenance</span>",
        ">Unknown</span>",
        // Day levels.
        ": No data\"",
        ": Major outage,",
        ": Partial outage,",
        ": Degraded,",
        ": Maintenance,",
        ": Operational,",
        // Update and incident statuses.
        ">Investigating</span>",
        ">Identified</span>",
        ">Monitoring</span>",
        ">Resolved</span>",
        ">Reopened</span>",
        ">Scheduled</span>",
        ">Cancelled</span>",
        // Impacts and severities.
        "Minor impact",
        "Major impact",
        "Critical impact",
        ">Notice</span>",
        ">Warning</span>",
        ">Critical</span>",
        // Phases.
        ">In progress</span>",
        "Upcoming maintenance",
    ] {
        assert!(html.contains(label), "missing {label:?}");
    }
    let _ = (
        PublicIncidentStatus::Investigating,
        PublicUpdateStatus::Investigating,
    );
    // One page per overall state.
    for (overall, label) in [
        (OverallState::Operational, "All systems operational"),
        (OverallState::Degraded, "Degraded performance"),
        (OverallState::PartialOutage, "Partial outage"),
        (OverallState::MajorOutage, "Major outage"),
        (OverallState::Maintenance, "Under maintenance"),
        (OverallState::Unknown, "Status unknown"),
    ] {
        let mut s = fixture_summary();
        s.overall = overall;
        if overall == OverallState::Operational {
            for c in &mut s.sections[0].components {
                c.state = ComponentState::Operational;
            }
        }
        let html = render(&r, &s, "/a");
        assert!(html.contains(&format!("<h1>{label}</h1>")), "{overall:?}");
    }
}

/// Fix round 1 (M1): autolinking is linear in the text, however many links it holds.
#[test]
fn paragraphs_is_linear_in_its_input() {
    let text = "http://a ".repeat(25_000);
    let started = std::time::Instant::now();
    let html = paragraphs(&text);
    assert_eq!(html.matches("<a href=").count(), 25_000);
    let without_https = format!("{}https://b", "http://a ".repeat(25_000));
    let html = paragraphs(&without_https);
    assert_eq!(html.matches("<a href=").count(), 25_001);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(2),
        "{:?} for 450 kB",
        started.elapsed()
    );
    // Case-insensitive schemes and look-alikes, after many links.
    let html = paragraphs("http://a HTTPS://B httpx://c http:/d hTtP://e");
    assert_eq!(html.matches("<a href=").count(), 3, "{html}");
    assert!(html.contains("httpx://c http:/d"));
}

/// Fix round 1 (M3): only regular files are read; a FIFO, which would block startup, is refused.
#[cfg(unix)]
#[test]
fn override_validation_refuses_special_files() {
    let dir = theme(&[("assets/real.css", b"x")]);
    let fifo = dir.path().join("assets/pipe.css");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .unwrap();
    assert!(made.success());
    let path = dir.path().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(
            Renderer::new(Some(&path))
                .map(|_| ())
                .map_err(|e| e.to_string()),
        );
    });
    let e = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("the loader blocked on a FIFO")
        .unwrap_err();
    assert!(
        e.contains("assets/pipe.css") && e.contains("regular file"),
        "{e}"
    );
}
