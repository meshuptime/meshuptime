//! The public listener's limits (design D19):
//!
//! - a token bucket per client address (an IPv4 address or an IPv6 /64, at most
//!   [`MAX_KEYS`] tracked), the client being the socket peer unless it is one of
//!   `status_pages.trusted_proxies`, then the right-most untrusted `X-Forwarded-For` hop;
//!   beyond it, 429 `rate-limited` with `Retry-After`;
//! - at most `max_concurrency` requests in flight, the rest shed with 503 `overloaded` and
//!   `Retry-After: 5`;
//! - `request_timeout_ms`, then 503 `timeout`.

use crate::routes::{Public, Refusal, route_of};
use axum::Router;
use axum::error_handling::HandleErrorLayer;
use axum::extract::{ConnectInfo, Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use ipnet::IpNet;
use meshuptime_auth::client::{rate_key, resolve_client_ip};
use meshuptime_observability::names::PUBLIC_RATE_LIMITED_TOTAL;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tower::limit::GlobalConcurrencyLimitLayer;
use tower::{BoxError, ServiceBuilder};

/// Client addresses each limiter tracks at most (memory stays bounded under address floods).
pub const MAX_KEYS: usize = 10_000;

/// The client address of a request: its socket peer (`0.0.0.0` without connection info),
/// unless that is a trusted proxy (see the module doc).
pub fn client_address<B>(req: &axum::http::Request<B>, trusted: &[IpNet]) -> IpAddr {
    let peer = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |c| c.0.ip());
    let xff: Vec<&str> = req
        .headers()
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    resolve_client_ip(peer, &xff, trusted)
}

/// Pages, `summary.json` and assets: one bucket per client address.
pub(crate) async fn rate_limit(
    State(state): State<Arc<Public>>,
    req: Request,
    next: Next,
) -> Response {
    let client = client_address(&req, &state.settings.trusted_proxies);
    let limiter = if req.uri().path() == crate::routes::DOMAIN_CHECK {
        &state.domain_limiter
    } else {
        &state.pages_limiter
    };
    match limiter.check(&rate_key(client), Instant::now()) {
        Ok(()) => next.run(req).await,
        Err(wait) => {
            metrics::counter!(PUBLIC_RATE_LIMITED_TOTAL, "route" => route_of(req.uri().path()))
                .increment(1);
            Refusal::RateLimited {
                retry_after_secs: wait.as_secs_f64().ceil().max(1.0) as u64,
            }
            .into_response()
        }
    }
}

fn limit_refusal(err: &BoxError) -> Refusal {
    if err.is::<tower::timeout::error::Elapsed>() {
        Refusal::Timeout
    } else if err.is::<tower::load_shed::error::Overloaded>() {
        Refusal::Overloaded
    } else {
        tracing::error!(error = %err, "unexpected error in the public listener's limits");
        Refusal::Internal
    }
}

/// Sheds what is beyond `max_concurrency` requests in flight (503 `overloaded`) and ends any
/// that takes longer than `timeout` (503 `timeout`), over every route of `router`.
pub(crate) fn shed_and_time_out(
    router: Router,
    max_concurrency: usize,
    timeout: Duration,
) -> Router {
    router.layer(
        ServiceBuilder::new()
            .layer(HandleErrorLayer::new(|err: BoxError| async move {
                limit_refusal(&err).into_response()
            }))
            .load_shed()
            .layer(GlobalConcurrencyLimitLayer::new(max_concurrency.max(1)))
            .timeout(timeout),
    )
}

#[cfg(test)]
mod tests {
    use crate::routes::{Public, assemble};
    use crate::{PublicSettings, Renderer, problem_body};
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use http_body_util::BodyExt;
    use meshuptime_application::{
        HealthSnapshot, IncidentProjection, MonitorService, ReadinessProvider, StatusBoard,
        StatusCatalog, SystemClock, UuidV7Ids,
    };
    use meshuptime_domain::mesh::{ReadinessSnapshot, WarmupState};
    use meshuptime_storage::memory::MemoryStore;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::sync::{Notify, watch};
    use tower::ServiceExt;

    struct Ready;

    impl ReadinessProvider for Ready {
        fn readiness(&self) -> ReadinessSnapshot {
            ReadinessSnapshot {
                ready: true,
                local_read_ok: true,
                local_write_ok: true,
                schema_ok: true,
                warmup: WarmupState::NotRequired,
                shutting_down: false,
            }
        }
    }

    /// The real stack around `work`, over an empty board.
    fn stack(settings: PublicSettings, work: Router<Arc<Public>>) -> (Router, Arc<Renderer>) {
        let store = Arc::new(MemoryStore::new());
        let clock = Arc::new(SystemClock);
        let monitors = Arc::new(MonitorService::new(
            store.clone(),
            store.clone(),
            clock.clone(),
            Arc::new(UuidV7Ids),
        ));
        let (_, health) = watch::channel(Arc::new(HealthSnapshot::default()));
        let board = Arc::new(StatusBoard::new(
            Arc::new(StatusCatalog::new(store.clone(), clock.clone())),
            health,
            Arc::new(IncidentProjection::new(store, clock.clone())),
            monitors,
            clock,
        ));
        let renderer = Arc::new(Renderer::new(None).unwrap());
        let router = assemble(
            settings,
            board,
            renderer.clone(),
            Arc::new(Ready),
            work,
            tokio_util::sync::CancellationToken::new(),
        );
        (router, renderer)
    }

    async fn get(
        router: &Router,
        path: &str,
    ) -> (StatusCode, Option<String>, Option<String>, Vec<u8>) {
        let req = Request::get(path).body(Body::empty()).unwrap();
        let (parts, body) = router.clone().oneshot(req).await.unwrap().into_parts();
        let header = |n: &str| {
            parts
                .headers
                .get(n)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string)
        };
        let (retry, cache) = (header("retry-after"), header("cache-control"));
        let status = parts.status;
        let body = body.collect().await.unwrap().to_bytes().to_vec();
        (status, retry, cache, body)
    }

    #[tokio::test]
    async fn the_concurrency_cap_sheds_with_503() {
        let release = Arc::new(Notify::new());
        let entered = Arc::new(Notify::new());
        let work = {
            let (release, entered) = (release.clone(), entered.clone());
            Router::new().fallback(move || {
                let (release, entered) = (release.clone(), entered.clone());
                async move {
                    entered.notify_one();
                    release.notified().await;
                    "done"
                }
            })
        };
        let (router, renderer) = stack(
            PublicSettings {
                max_concurrency: 1,
                ..PublicSettings::default()
            },
            work,
        );
        let first = {
            let router = router.clone();
            tokio::spawn(async move { get(&router, "/acme").await })
        };
        entered.notified().await;
        // One request is in flight: the next is shed, with the fixed body of its route.
        let (status, retry, cache, body) = get(&router, "/acme").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(retry.as_deref(), Some("5"));
        assert_eq!(cache.as_deref(), Some("no-store"));
        assert_eq!(body, renderer.render_error(503).to_vec());
        let (status, _, _, body) = get(&router, "/acme/summary.json").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body, problem_body("overloaded").as_bytes());
        // Readiness is outside the cap: a proxy's health check still gets its own answer (not
        // ready: this board never computed).
        let (_, _, _, body) = get(&router, "/_readyz").await;
        assert_eq!(body, br#"{"status":"not_ready"}"#);
        release.notify_one();
        assert_eq!(first.await.unwrap().0, StatusCode::OK);
        // The slot is free again.
        let next = {
            let router = router.clone();
            tokio::spawn(async move { get(&router, "/acme").await })
        };
        entered.notified().await;
        release.notify_one();
        assert_eq!(next.await.unwrap().0, StatusCode::OK);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_request_times_out_with_503() {
        let work = Router::new().fallback(|| async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            "late"
        });
        let (router, _) = stack(
            PublicSettings {
                request_timeout: Duration::from_secs(10),
                ..PublicSettings::default()
            },
            work,
        );
        let (status, retry, cache, body) = get(&router, "/acme/summary.json").await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(body, problem_body("timeout").as_bytes());
        assert_eq!(cache.as_deref(), Some("no-store"));
        assert_eq!(retry, None);
    }
}
