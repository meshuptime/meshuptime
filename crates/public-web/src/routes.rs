//! The public router (design D15–D19, D25).
//!
//! The stack, outermost first:
//!
//! 1. a request id (a valid client one is kept; otherwise one is made);
//! 2. trace;
//! 3. the response's final form ([`finish`]): `HEAD` is served as `GET` without the body;
//!    refusals get their fixed bodies and headers; every response gets the security headers
//!    and `Vary: Accept-Encoding`; metrics;
//! 4. `/_readyz`, unlimited; everything else then passes
//! 5. the per-address rate limit,
//! 6. the global concurrency limit with load shedding, and the timeout (F8: a live stream,
//!    Task 7, joins between 5 and 6, outside the work limits and compression),
//! 7. compression,
//! 8. `GET` and `HEAD` only (405);
//!
//! and is dispatched by host ([`crate::hosts`]).
//!
//! Public requests read the board's snapshots and the render cache; never storage. No response
//! carries `X-Meshuptime-Node` or anything else about the node. Errors are fixed: a 404 is the
//! same response whatever was not found (status, body and headers, apart from `Date` and
//! `X-Request-Id`).

use crate::PublicSettings;
use crate::cache::{CacheKey, CachedRender, RenderCache, Rendered};
use crate::headers::{
    self, ALLOW, ASSET_CACHE_CONTROL, HTML, JSON, NO_STORE, NOT_FOUND_CACHE_CONTROL, PROBLEM_JSON,
    if_none_match, problem_body, weak_etag,
};
use crate::hosts::{PageRoute, Target, request_host, resolve};
use crate::limits::{rate_limit, shed_and_time_out};
use crate::render::{Base, Renderer};
use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use bytes::Bytes;
use meshuptime_application::{PageSnapshot, ReadinessProvider, StatusBoard};
use meshuptime_auth::ratelimit::RateLimiter;
use meshuptime_domain::status::{Hostname, normalize_host};
use meshuptime_observability::names::{
    PUBLIC_HTTP_REQUEST_DURATION_SECONDS, PUBLIC_HTTP_REQUESTS_TOTAL,
};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;
use tower_http::compression::CompressionLayer;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;

const X_REQUEST_ID: &str = "x-request-id";
pub(crate) const DOMAIN_CHECK: &str = "/api/v1/public/domains/check";
const MAX_REQUEST_ID_LEN: usize = 128;
/// `Retry-After` of 503s: overload, and a board not ready yet.
const RETRY_AFTER_SECS: u64 = 5;

/// What the router shares.
pub(crate) struct Public {
    pub(crate) settings: PublicSettings,
    board: Arc<StatusBoard>,
    renderer: Arc<Renderer>,
    readiness: Arc<dyn ReadinessProvider>,
    cache: Arc<RenderCache>,
    pub(crate) pages_limiter: RateLimiter,
    pub(crate) domain_limiter: RateLimiter,
    pub(crate) live: crate::live::Streams,
    page_cache_control: HeaderValue,
    feed_cache_control: HeaderValue,
}

/// Why a request is refused. The response carries only this; [`finish`] gives every refusal
/// its fixed body and headers in one place, so equal refusals are equal responses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Refusal {
    NotFound,
    InvalidRequest,
    TooManyStreams,
    MethodNotAllowed,
    RateLimited { retry_after_secs: u64 },
    Overloaded,
    Timeout,
    NotReady,
    Internal,
}

impl Refusal {
    fn status(self) -> StatusCode {
        match self {
            Refusal::NotFound => StatusCode::NOT_FOUND,
            Refusal::InvalidRequest => StatusCode::BAD_REQUEST,
            Refusal::MethodNotAllowed => StatusCode::METHOD_NOT_ALLOWED,
            Refusal::RateLimited { .. } | Refusal::TooManyStreams => StatusCode::TOO_MANY_REQUESTS,
            Refusal::Overloaded | Refusal::Timeout | Refusal::NotReady => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Refusal::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    fn code(self) -> &'static str {
        match self {
            Refusal::NotFound => "not-found",
            Refusal::InvalidRequest => "invalid-request",
            Refusal::TooManyStreams => "too-many-streams",
            Refusal::MethodNotAllowed => "method-not-allowed",
            Refusal::RateLimited { .. } => "rate-limited",
            Refusal::Overloaded => "overloaded",
            Refusal::Timeout => "timeout",
            Refusal::NotReady => "not-ready",
            Refusal::Internal => "internal",
        }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let mut resp = self.status().into_response();
        resp.extensions_mut().insert(self);
        resp
    }
}

/// The metrics label of a path: its route's shape, never a slug, host or the path itself.
pub(crate) fn route_of(path: &str) -> &'static str {
    if path == "/_readyz" {
        "/_readyz"
    } else if path.starts_with("/_assets/") {
        "/_assets/{version}/{file}"
    } else if path.ends_with("/summary.json") {
        "{base}/summary.json"
    } else if path == DOMAIN_CHECK {
        DOMAIN_CHECK
    } else if path.ends_with("/feed.rss") {
        "{base}/feed.rss"
    } else if path.ends_with("/feed.atom") {
        "{base}/feed.atom"
    } else if path.ends_with("/events") {
        "{base}/events"
    } else if path.contains("/incidents/") {
        "{base}/incidents/{id}"
    } else {
        "{base}"
    }
}

/// Errors on JSON routes are problem documents; on any other route, the theme's error page.
/// Decided by the path's shape alone, never by what exists.
fn json_route(path: &str) -> bool {
    path.ends_with("/summary.json")
        || path.ends_with("/events")
        || path == "/_readyz"
        || path == DOMAIN_CHECK
}

fn set(headers: &mut HeaderMap, name: HeaderName, value: &'static str) {
    headers.insert(name, HeaderValue::from_static(value));
}

/// The full response of a refusal on `path`.
fn refusal_response(renderer: &Renderer, refusal: Refusal, path: &str) -> Response {
    let status = refusal.status();
    let (body, content_type) = if json_route(path) {
        (
            Bytes::from_static(problem_body(refusal.code()).as_bytes()),
            PROBLEM_JSON,
        )
    } else {
        (renderer.render_error(status.as_u16()), HTML)
    };
    let mut resp = (status, body).into_response();
    let h = resp.headers_mut();
    set(h, header::CONTENT_TYPE, content_type);
    match refusal {
        Refusal::NotFound if path != DOMAIN_CHECK => {
            set(h, header::CACHE_CONTROL, NOT_FOUND_CACHE_CONTROL)
        }
        _ => set(h, header::CACHE_CONTROL, NO_STORE),
    }
    match refusal {
        Refusal::MethodNotAllowed => set(h, header::ALLOW, ALLOW),
        Refusal::TooManyStreams => set(h, header::RETRY_AFTER, "30"),
        Refusal::RateLimited { retry_after_secs } => {
            h.insert(header::RETRY_AFTER, HeaderValue::from(retry_after_secs));
        }
        Refusal::Overloaded | Refusal::NotReady => {
            h.insert(header::RETRY_AFTER, HeaderValue::from(RETRY_AFTER_SECS));
        }
        _ => {}
    }
    resp
}

/// The response's final form (see the module doc).
async fn finish(State(state): State<Arc<Public>>, mut req: Request, next: Next) -> Response {
    let started = Instant::now();
    let path = req.uri().path().to_string();
    let route = route_of(&path);
    let head = req.method() == Method::HEAD;
    if head {
        *req.method_mut() = Method::GET;
    }
    let mut resp = next.run(req).await;
    if let Some(refusal) = resp.extensions().get::<Refusal>().copied() {
        resp = refusal_response(&state.renderer, refusal, &path);
    }
    headers::secure(resp.headers_mut());
    if state.settings.live.enabled {
        set(
            resp.headers_mut(),
            header::CONTENT_SECURITY_POLICY,
            headers::LIVE_CSP,
        );
    }
    if head {
        let (mut parts, body) = resp.into_parts();
        // The length `GET` would have sent.
        if let Some(len) = axum::body::HttpBody::size_hint(&body).exact() {
            parts
                .headers
                .insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        }
        resp = Response::from_parts(parts, Body::empty());
    }
    let status_class = format!("{}xx", resp.status().as_u16() / 100);
    metrics::counter!(PUBLIC_HTTP_REQUESTS_TOTAL, "route" => route, "status_class" => status_class)
        .increment(1);
    metrics::histogram!(PUBLIC_HTTP_REQUEST_DURATION_SECONDS, "route" => route)
        .record(started.elapsed().as_secs_f64());
    resp
}

/// `GET` and `HEAD` only (`HEAD` arrives here as `GET`).
async fn methods(req: Request, next: Next) -> Response {
    if req.method() == Method::GET {
        next.run(req).await
    } else {
        Refusal::MethodNotAllowed.into_response()
    }
}

/// Drops a client request id that is too long or not visible ASCII, so a fresh one is made.
async fn sanitize_request_id(mut req: Request, next: Next) -> Response {
    let invalid = req.headers().get(X_REQUEST_ID).is_some_and(|v| {
        let b = v.as_bytes();
        b.is_empty() || b.len() > MAX_REQUEST_ID_LEN || !b.iter().all(u8::is_ascii_graphic)
    });
    if invalid {
        req.headers_mut().remove(X_REQUEST_ID);
    }
    next.run(req).await
}

/// `/_readyz`: ready when this node is and its board has computed every page once.
async fn readyz(State(state): State<Arc<Public>>, req: Request) -> Response {
    if req.method() != Method::GET {
        return Refusal::MethodNotAllowed.into_response();
    }
    let ready = state.readiness.readiness().ready && state.board.is_ready();
    let (status, body) = if ready {
        (StatusCode::OK, r#"{"status":"ready"}"#)
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, r#"{"status":"not_ready"}"#)
    };
    let mut resp = (status, body).into_response();
    set(resp.headers_mut(), header::CONTENT_TYPE, JSON);
    set(resp.headers_mut(), header::CACHE_CONTROL, NO_STORE);
    resp
}

/// 200 with `etag`, or 304 when the request already has it.
fn validated(
    req_headers: &HeaderMap,
    body: Bytes,
    etag: &str,
    content_type: &'static str,
    cache_control: &HeaderValue,
    cors: bool,
) -> Response {
    let not_modified = if_none_match(req_headers, etag);
    let mut resp = if not_modified {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        let mut resp = (StatusCode::OK, body).into_response();
        set(resp.headers_mut(), header::CONTENT_TYPE, content_type);
        resp
    };
    let h = resp.headers_mut();
    if let Ok(tag) = HeaderValue::from_str(etag) {
        h.insert(header::ETAG, tag);
    }
    h.insert(header::CACHE_CONTROL, cache_control.clone());
    if cors {
        set(h, header::ACCESS_CONTROL_ALLOW_ORIGIN, "*");
    }
    resp
}

impl Public {
    /// The page's HTML below `prefix`, from the cache or rendered now.
    fn html(&self, snapshot: &PageSnapshot, prefix: &str) -> Result<Arc<Rendered>, Refusal> {
        let key = CacheKey {
            page: snapshot.page_id,
            base: prefix.to_string(),
            summary_etag: snapshot.etag.clone(),
            theme: self.renderer.version().to_string(),
        };
        self.cached(key, || {
            self.renderer.render_public(
                snapshot,
                &Base::public(prefix, self.renderer.version()),
                self.settings.live.enabled,
            )
        })
    }

    fn cached(
        &self,
        key: CacheKey,
        render: impl FnOnce() -> Result<Bytes, meshuptime_application::RenderFailed>,
    ) -> Result<Arc<Rendered>, Refusal> {
        let hit = |entry| match entry {
            CachedRender::Page(hit) => Ok(hit),
            CachedRender::Failed => Err(Refusal::Internal),
        };
        if let Some(entry) = self.cache.get(&key) {
            return hit(entry);
        }
        let _rendering = self.cache.rendering(&key);
        match self.cache.get(&key) {
            Some(CachedRender::Page(hit)) => return Ok(hit),
            // Rendered once and failed (logged and counted then): not again for this snapshot.
            Some(CachedRender::Failed) => return Err(Refusal::Internal),
            None => {}
        }
        let Ok(body) = render() else {
            self.cache.insert_failure(key);
            return Err(Refusal::Internal);
        };
        let rendered = Arc::new(Rendered {
            etag: weak_etag(&body),
            body,
        });
        self.cache.insert(key, rendered.clone());
        Ok(rendered)
    }
}

fn domain_check(state: &Public, req: &Request) -> Response {
    let mut params = url::form_urlencoded::parse(req.uri().query().unwrap_or_default().as_bytes())
        .filter(|(k, _)| k == "domain");
    let Some(domain) = params.next().and_then(|(_, v)| Hostname::parse(&v).ok()) else {
        return Refusal::InvalidRequest.into_response();
    };
    if params.next().is_some() {
        return Refusal::InvalidRequest.into_response();
    }
    if !state.settings.hosts.iter().any(|h| h == domain.as_str())
        && state.board.published_by_domain(&domain).is_none()
    {
        return Refusal::NotFound.into_response();
    }
    // A validated domain contains only ASCII labels, dots and hyphens.
    let mut resp = format!(r#"{{"domain":"{domain}","allowed":true}}"#).into_response();
    set(resp.headers_mut(), header::CONTENT_TYPE, JSON);
    set(resp.headers_mut(), header::CACHE_CONTROL, NO_STORE);
    resp
}

fn feed_origin(state: &Public, req: &Request, custom_domain: bool) -> Option<String> {
    if !custom_domain && let Some(origin) = &state.settings.public_origin {
        return Some(origin.clone());
    }
    let trusted = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .is_some_and(|peer| {
            state
                .settings
                .trusted_proxies
                .iter()
                .any(|net| net.contains(&peer.0.ip()))
        });
    let scheme = if trusted
        && req
            .headers()
            .get("x-forwarded-proto")
            .is_some_and(|v| v.as_bytes().eq_ignore_ascii_case(b"https"))
    {
        "https"
    } else {
        "http"
    };
    let host = request_host(req)?;
    if custom_domain {
        return Some(format!("{scheme}://{}", normalize_host(&host)));
    }
    let authority = host.parse::<axum::http::uri::Authority>().ok()?;
    if host.contains('@') || authority.host().is_empty() {
        return None;
    }
    let url = url::Url::parse(&format!("{scheme}://{authority}")).ok()?;
    Some(url.origin().ascii_serialization())
}

/// `/_assets/{version}/{file}`, on any host.
fn asset(state: &Public, rest: &str) -> Response {
    let Some((version, file)) = rest.split_once('/') else {
        return Refusal::NotFound.into_response();
    };
    match state.renderer.asset(version, file) {
        Some(asset) => {
            let mut resp = (StatusCode::OK, asset.bytes).into_response();
            let h = resp.headers_mut();
            set(h, header::CONTENT_TYPE, asset.content_type);
            set(h, header::CACHE_CONTROL, ASSET_CACHE_CONTROL);
            resp
        }
        None => Refusal::NotFound.into_response(),
    }
}

/// Every request past the limits: assets, then the board's pages by host.
async fn dispatch(State(state): State<Arc<Public>>, req: Request) -> Response {
    let path = req.uri().path();
    if let Some(rest) = path.strip_prefix("/_assets/") {
        return asset(&state, rest);
    }
    if !state.board.is_ready() {
        return Refusal::NotReady.into_response();
    }
    if path == DOMAIN_CHECK {
        return domain_check(&state, &req);
    }
    let host = request_host(&req);
    let target = resolve(
        &state.board,
        &state.settings.hosts,
        state.settings.default_page.as_deref(),
        host.as_deref(),
        path,
    );
    match target {
        Target::NotFound => Refusal::NotFound.into_response(),
        Target::Redirect(to) => {
            let mut resp = StatusCode::PERMANENT_REDIRECT.into_response();
            let h = resp.headers_mut();
            if let Ok(location) = HeaderValue::from_str(&to) {
                h.insert(header::LOCATION, location);
            }
            h.insert(header::CACHE_CONTROL, state.page_cache_control.clone());
            resp
        }
        Target::Page {
            snapshot,
            prefix: _,
            route: PageRoute::SummaryJson,
        } => validated(
            req.headers(),
            snapshot.json.clone(),
            &snapshot.etag,
            JSON,
            &state.page_cache_control,
            true,
        ),
        Target::Page {
            snapshot,
            prefix,
            route: PageRoute::Html,
        } => match state.html(&snapshot, &prefix) {
            Ok(rendered) => validated(
                req.headers(),
                rendered.body.clone(),
                &rendered.etag,
                HTML,
                &state.page_cache_control,
                false,
            ),
            Err(refusal) => refusal.into_response(),
        },
        Target::Page {
            snapshot,
            prefix,
            route: PageRoute::Feed { atom },
        } => {
            let Some(origin) = feed_origin(&state, &req, prefix.is_empty()) else {
                return Refusal::InvalidRequest.into_response();
            };
            let suffix = if atom { "feed.atom" } else { "feed.rss" };
            let media = if atom {
                "application/atom+xml; charset=utf-8"
            } else {
                "application/rss+xml; charset=utf-8"
            };
            let base = Base::public(&prefix, state.renderer.version());
            let key = CacheKey {
                page: snapshot.page_id,
                base: format!("{origin}{prefix}/{suffix}"),
                summary_etag: snapshot.generation.to_string(),
                theme: state.renderer.version().into(),
            };
            match state.cached(key, || state.renderer.feed(&snapshot, &base, &origin, atom)) {
                Ok(r) => validated(
                    req.headers(),
                    r.body.clone(),
                    &r.etag,
                    media,
                    &state.feed_cache_control,
                    true,
                ),
                Err(e) => e.into_response(),
            }
        }
        Target::Page {
            snapshot,
            prefix,
            route: PageRoute::Incident(id),
        } => {
            let Some(detail) = snapshot.details.get(&id) else {
                return Refusal::NotFound.into_response();
            };
            let key = CacheKey {
                page: snapshot.page_id,
                base: format!("{prefix}/incidents/{id}"),
                summary_etag: snapshot.generation.to_string(),
                theme: state.renderer.version().into(),
            };
            let base = Base::public(&prefix, state.renderer.version());
            match state.cached(key, || state.renderer.incident(&snapshot, &base, detail)) {
                Ok(r) => validated(
                    req.headers(),
                    r.body.clone(),
                    &r.etag,
                    HTML,
                    &state.page_cache_control,
                    false,
                ),
                Err(e) => e.into_response(),
            }
        }
    }
}

/// Between the per-address request limit and the bounded work layer. Resolve using the
/// same published route as a page; `{slug}/events` never shadows a custom-domain route.
async fn live_or_work(State(state): State<Arc<Public>>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    if !path.ends_with("/events") {
        return next.run(req).await;
    }
    if req.method() != Method::GET {
        return Refusal::MethodNotAllowed.into_response();
    }
    if !state.settings.live.enabled {
        return Refusal::NotFound.into_response();
    }
    if !state.board.is_ready() {
        return Refusal::NotReady.into_response();
    }
    let Some(base) = path.strip_suffix("/events") else {
        return Refusal::NotFound.into_response();
    };
    let host = request_host(&req);
    let target = resolve(
        &state.board,
        &state.settings.hosts,
        None,
        host.as_deref(),
        if base.is_empty() { "/" } else { base },
    );
    let Target::Page {
        snapshot,
        prefix,
        route: PageRoute::Html,
    } = target
    else {
        return Refusal::NotFound.into_response();
    };
    if base != prefix {
        return Refusal::NotFound.into_response();
    }
    let route = if prefix.is_empty() {
        normalize_host(host.as_deref().unwrap_or_default())
    } else {
        prefix
    };
    let Some(watch) = state.board.status_at(snapshot.page_id, &route) else {
        return Refusal::NotFound.into_response();
    };
    let client = crate::client_address(&req, &state.settings.trusted_proxies);
    state
        .live
        .serve(watch, meshuptime_auth::client::rate_key(client))
}

/// The public listener's router.
pub struct PublicWeb;

impl PublicWeb {
    /// Serves the board's published pages, `summary.json`, the theme's assets and `/_readyz`
    /// (see the module doc).
    pub fn router(
        settings: PublicSettings,
        board: Arc<StatusBoard>,
        renderer: Arc<Renderer>,
        readiness: Arc<dyn ReadinessProvider>,
    ) -> Router {
        Self::router_with_shutdown(
            settings,
            board,
            renderer,
            readiness,
            tokio_util::sync::CancellationToken::new(),
        )
    }

    pub fn router_with_shutdown(
        settings: PublicSettings,
        board: Arc<StatusBoard>,
        renderer: Arc<Renderer>,
        readiness: Arc<dyn ReadinessProvider>,
        shutdown: tokio_util::sync::CancellationToken,
    ) -> Router {
        assemble(
            settings,
            board,
            renderer,
            readiness,
            Router::new().fallback(dispatch),
            shutdown,
        )
    }
}

/// The stack around `work` (the innermost routes; [`dispatch`] in production).
pub(crate) fn assemble(
    settings: PublicSettings,
    board: Arc<StatusBoard>,
    renderer: Arc<Renderer>,
    readiness: Arc<dyn ReadinessProvider>,
    work: Router<Arc<Public>>,
    shutdown: tokio_util::sync::CancellationToken,
) -> Router {
    let page_cache_control = HeaderValue::from_str(&headers::page_cache_control(
        settings.max_age_secs,
        settings.stale_while_revalidate_secs,
        settings.stale_if_error_secs,
    ))
    .unwrap_or_else(|_| HeaderValue::from_static(NO_STORE));
    let state = Arc::new(Public {
        live: crate::live::Streams::new(settings.live.clone(), shutdown),
        pages_limiter: RateLimiter::new(settings.rate_limit, crate::limits::MAX_KEYS),
        domain_limiter: RateLimiter::new(settings.domain_check, crate::limits::MAX_KEYS),
        feed_cache_control: HeaderValue::from_str(&headers::page_cache_control(
            settings.feed_max_age_secs,
            settings.stale_while_revalidate_secs,
            settings.stale_if_error_secs,
        ))
        .unwrap_or_else(|_| HeaderValue::from_static(NO_STORE)),
        cache: Arc::new(RenderCache::new(settings.render_cache_bytes)),
        page_cache_control,
        settings,
        board,
        renderer,
        readiness,
    });
    let (max_concurrency, timeout) = (
        state.settings.max_concurrency,
        state.settings.request_timeout,
    );
    let work = work
        .with_state(state.clone())
        .layer(middleware::from_fn(methods))
        .layer(CompressionLayer::new())
        .layer(middleware::from_fn_with_state(
            state.cache.clone(),
            crate::cache::encoded,
        ));
    let work = shed_and_time_out(work, max_concurrency, timeout);
    let limited = Router::new()
        .fallback_service(work)
        .layer(middleware::from_fn_with_state(state.clone(), live_or_work))
        .layer(middleware::from_fn_with_state(state.clone(), rate_limit));
    let request_id = HeaderName::from_static(X_REQUEST_ID);
    Router::new()
        .route("/_readyz", any(readyz))
        .with_state(state.clone())
        .fallback_service(limited)
        .layer(middleware::from_fn_with_state(state, finish))
        .layer(PropagateRequestIdLayer::new(request_id.clone()))
        .layer(TraceLayer::new_for_http())
        .layer(SetRequestIdLayer::new(request_id, MakeRequestUuid))
        .layer(middleware::from_fn(sanitize_request_id))
}
