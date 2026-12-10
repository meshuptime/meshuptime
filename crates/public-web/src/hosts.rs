//! Host routing (design D15): which page a request is for.
//!
//! 1. Global routes (`/_assets/…`, `/_readyz`) on any host are answered before this.
//! 2. A custom domain owned by a **published** page serves that page at `/`.
//! 3. A default host (any host when `status_pages.hosts` is empty, else one it lists) serves
//!    `/{slug}` and below, and `/` for `status_pages.default_page`.
//! 4. Anything else is the uniform 404.
//!
//! The host comes from the request target's authority (HTTP/2, or an absolute-form request),
//! else `Host`; `X-Forwarded-Host` is never read. It is normalized like every host
//! ([`normalize_host`]). A host that is no valid domain (an address, `localhost`, garbage) is
//! no page's domain and routes as any other host, so an invalid `Host` is no oracle. A domain
//! claimed only by a draft or a conflict loser is routed exactly like an unknown host.

use axum::http::{Request, header};
use meshuptime_application::{PageSnapshot, StatusBoard};
use meshuptime_domain::status::{Hostname, normalize_host};
use std::sync::Arc;

/// What a page route returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageRoute {
    Html,
    SummaryJson,
    Feed { atom: bool },
    Incident(meshuptime_domain::ids::IncidentId),
}

/// Where a request goes.
pub(crate) enum Target {
    /// A published page, below `prefix` (`""` on its domain, `/{slug}` on a default host).
    Page {
        snapshot: Arc<PageSnapshot>,
        prefix: String,
        route: PageRoute,
    },
    /// `{base}/` → `{base}` (308).
    Redirect(String),
    NotFound,
}

/// The request's host as sent (the target's authority, else `Host`), not yet normalized.
pub(crate) fn request_host<B>(req: &Request<B>) -> Option<String> {
    if let Some(authority) = req.uri().authority() {
        return Some(authority.as_str().to_string());
    }
    req.headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_string)
}

/// The page route below a page's base: `""` is the page, `/summary.json` its JSON.
fn page_route(rest: &str) -> Option<PageRoute> {
    match rest {
        "" => Some(PageRoute::Html),
        "/summary.json" => Some(PageRoute::SummaryJson),
        "/feed.rss" => Some(PageRoute::Feed { atom: false }),
        "/feed.atom" => Some(PageRoute::Feed { atom: true }),
        _ => rest
            .strip_prefix("/incidents/")?
            .parse()
            .ok()
            .map(PageRoute::Incident),
    }
}

/// Resolves `path` on `host` against the board's published pages.
pub(crate) fn resolve(
    board: &StatusBoard,
    hosts: &[String],
    default_page: Option<&str>,
    host: Option<&str>,
    path: &str,
) -> Target {
    let host = host.map(normalize_host);
    // The host must already be a domain as stored: `Hostname::parse` normalizes too, and a
    // second pass would remove a second trailing dot.
    let owner = host
        .as_deref()
        .and_then(|h| Hostname::parse(h).ok().filter(|name| name.as_str() == h))
        .and_then(|h| board.published_by_domain(&h));
    if let Some(snapshot) = owner {
        // The page's own domain: the page at `/`.
        let rest = if path == "/" { "" } else { path };
        return match page_route(rest) {
            Some(route) => Target::Page {
                snapshot,
                prefix: String::new(),
                route,
            },
            None => Target::NotFound,
        };
    }
    let default_host = hosts.is_empty()
        || host
            .as_deref()
            .is_some_and(|h| hosts.iter().any(|x| x == h));
    if !default_host {
        return Target::NotFound;
    }
    if path == "/" {
        return match default_page.and_then(|slug| Some((slug, board.published_by_slug(slug)?))) {
            Some((slug, snapshot)) => Target::Page {
                snapshot,
                prefix: format!("/{slug}"),
                route: PageRoute::Html,
            },
            None => Target::NotFound,
        };
    }
    let Some(rest) = path.strip_prefix('/') else {
        return Target::NotFound;
    };
    let (slug, below) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let Some(snapshot) = board.published_by_slug(slug) else {
        return Target::NotFound;
    };
    if below == "/" {
        return Target::Redirect(format!("/{slug}"));
    }
    match page_route(below) {
        Some(route) => Target::Page {
            snapshot,
            prefix: format!("/{slug}"),
            route,
        },
        None => Target::NotFound,
    }
}
