//! The public status page listener (design D14–D19): server-rendered pages and `summary.json`
//! from the status board's snapshots, the theme (an embedded default, branded from `site/`, and
//! an override directory), HTTP caching, and limits per client address and per node.
//!
//! It reaches data only through application services (the board), which use storage traits;
//! public requests never touch storage. It depends on no API, storage or Corrosion crate.

mod cache;
mod headers;
mod hosts;
mod limits;
mod live;
mod render;
mod routes;

pub use cache::{CacheKey, CachedRender, RENDER_CACHE_BYTES, RenderCache, Rendered};
pub use headers::{
    ALLOW, ASSET_CACHE_CONTROL, CSP, LIVE_CSP, NO_STORE, NOT_FOUND_CACHE_CONTROL, if_none_match,
    page_cache_control, problem_body, weak_etag,
};
pub use limits::{MAX_KEYS, client_address};
pub use live::LiveSettings;
pub use render::{
    ASSET_EXTENSIONS, Base, ERROR_STATUSES, FUEL, MAX_THEME_BYTES, MAX_THEME_FILE_BYTES,
    MAX_THEME_FILES, REQUIRED_TEMPLATES, Renderer, TEMPLATE_EXTENSIONS, ThemeError, bounds_summary,
    bounds_text, default_assets, default_templates, error_text, fixture_summary, paragraphs,
};
pub use routes::PublicWeb;

use ipnet::IpNet;
use meshuptime_auth::ratelimit::RateLimit;
use std::time::Duration;

/// What the public listener is configured with (`[status_pages]`, design D24).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicSettings {
    /// Default hosts, normalized; empty: any host that is not a page's domain.
    pub hosts: Vec<String>,
    /// The slug served at `/` on default hosts.
    pub default_page: Option<String>,
    /// Operator-specified origin for feeds on default hosts.
    pub public_origin: Option<String>,
    /// Proxies whose `X-Forwarded-For` names the client.
    pub trusted_proxies: Vec<IpNet>,
    pub max_concurrency: usize,
    pub request_timeout: Duration,
    pub max_age_secs: u32,
    pub feed_max_age_secs: u32,
    pub stale_while_revalidate_secs: u32,
    pub stale_if_error_secs: u32,
    /// Pages, `summary.json` and assets, per client address.
    pub rate_limit: RateLimit,
    pub domain_check: RateLimit,
    pub live: LiveSettings,
    /// The render cache's bound.
    pub render_cache_bytes: usize,
}

impl Default for PublicSettings {
    /// The configuration's defaults.
    fn default() -> Self {
        PublicSettings {
            hosts: Vec::new(),
            default_page: None,
            public_origin: None,
            live: LiveSettings::default(),
            trusted_proxies: Vec::new(),
            max_concurrency: 256,
            request_timeout: Duration::from_secs(10),
            max_age_secs: 30,
            feed_max_age_secs: 60,
            stale_while_revalidate_secs: 60,
            stale_if_error_secs: 600,
            rate_limit: RateLimit {
                per_minute: 600,
                burst: 200,
            },
            render_cache_bytes: RENDER_CACHE_BYTES,
            domain_check: RateLimit {
                per_minute: 120,
                burst: 60,
            },
        }
    }
}
