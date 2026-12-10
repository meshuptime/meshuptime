//! HTTP and HTTPS checks.
//!
//! Connections go through the [`GuardedResolver`]; IP-literal hosts (which reqwest never
//! resolves) are checked against the policy before the first request and on every redirect
//! hop. No proxies. The body is read only for `body_contains`, and never past 1 MiB.

use crate::resolve::{Failure, GuardedResolver};
use crate::{ProbeReport, policy::TargetPolicy};
use meshuptime_domain::monitor::{HttpCheck, HttpMethod, ProbeFailure, TargetFailure};
use std::error::Error as _;
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::{Host, Url};

pub const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_REDIRECTS: usize = 10;

pub struct HttpProbe {
    follow: reqwest::Client,
    stay: reqwest::Client,
    policy: TargetPolicy,
    resolver: GuardedResolver,
}

impl HttpProbe {
    /// `extra_roots`: certificate authorities to trust besides the system's (internal CAs).
    pub fn new(
        resolver: GuardedResolver,
        extra_roots: Vec<reqwest::Certificate>,
    ) -> Result<HttpProbe, Failure> {
        let client = |follow: bool| {
            let redirect = if follow {
                let policy = resolver.policy().clone();
                reqwest::redirect::Policy::custom(move |attempt| {
                    if attempt.previous().len() >= MAX_REDIRECTS {
                        let failure = Failure::target(
                            TargetFailure::ConnectionFailed,
                            format!("more than {MAX_REDIRECTS} redirects"),
                        );
                        return attempt.error(failure);
                    }
                    match literal_refusal(attempt.url(), &policy) {
                        Some(failure) => attempt.error(failure),
                        None => attempt.follow(),
                    }
                })
            } else {
                reqwest::redirect::Policy::none()
            };
            let mut builder = reqwest::Client::builder()
                .dns_resolver(Arc::new(resolver.clone()))
                .no_proxy()
                .redirect(redirect)
                .user_agent(concat!("meshuptime/", env!("CARGO_PKG_VERSION")))
                .pool_idle_timeout(Duration::from_secs(30))
                .pool_max_idle_per_host(2);
            for root in &extra_roots {
                builder = builder.add_root_certificate(root.clone());
            }
            builder.build().map_err(|e| {
                Failure::probe(
                    ProbeFailure::Internal,
                    format!("building the HTTP client: {e}"),
                )
            })
        };
        Ok(HttpProbe {
            follow: client(true)?,
            stay: client(false)?,
            policy: resolver.policy().clone(),
            resolver: resolver.clone(),
        })
    }

    pub async fn check(&self, check: &HttpCheck, deadline: Duration) -> ProbeReport {
        let started = Instant::now();
        match tokio::time::timeout(deadline, self.run(check, started, deadline)).await {
            Ok(Ok((status, latency))) => ProbeReport::up(latency, Some(status)),
            Ok(Err((failure, status, latency))) => ProbeReport::failed(failure, latency, status),
            Err(_) => ProbeReport::failed(
                Failure::target(
                    TargetFailure::Timeout,
                    format!("no complete answer within {} ms", deadline.as_millis()),
                ),
                None,
                None,
            ),
        }
    }

    #[allow(clippy::type_complexity)]
    async fn run(
        &self,
        check: &HttpCheck,
        started: Instant,
        deadline: Duration,
    ) -> Result<(u16, Duration), (Failure, Option<u16>, Option<Duration>)> {
        let url = Url::parse(&check.url).map_err(|e| {
            (
                Failure::probe(ProbeFailure::Internal, format!("invalid URL: {e}")),
                None,
                None,
            )
        })?;
        if let Some(failure) = literal_refusal(&url, &self.policy) {
            return Err((failure, None, None));
        }
        // A resolver that does not answer is this node's problem: resolve within half the
        // deadline first (the client's own lookup then hits the cache).
        if let Some(Host::Domain(host)) = url.host() {
            self.resolver
                .resolve_within(host, deadline / 2)
                .await
                .map_err(|f| (f, None, None))?;
        }
        let method = match check.method {
            HttpMethod::Get => reqwest::Method::GET,
            HttpMethod::Head => reqwest::Method::HEAD,
            HttpMethod::Post => reqwest::Method::POST,
        };
        let mut response = if check.follow_redirects && !check.headers.is_empty() {
            // reqwest strips only its own credential headers on a cross-origin hop: follow
            // redirects here and send the monitor's headers to the original origin only.
            self.follow_by_hand(check, url, method, deadline).await?
        } else {
            let client = if check.follow_redirects {
                &self.follow
            } else {
                &self.stay
            };
            let mut request = client.request(method, url);
            for (name, value) in &check.headers {
                request = request.header(name.as_str(), value.as_str());
            }
            request
                .send()
                .await
                .map_err(|e| (classify(&e), None, None))?
        };
        let latency = started.elapsed();
        let status = response.status().as_u16();
        let fail = |failure: TargetFailure, message: String| {
            (
                Failure::target(failure, message),
                Some(status),
                Some(latency),
            )
        };
        let accepted = if check.expected_status.is_empty() {
            (200..=399).contains(&status)
        } else {
            check.expected_status.contains(&status)
        };
        if !accepted {
            return Err(fail(TargetFailure::HttpStatus, format!("status {status}")));
        }
        for (name, expected) in &check.expect_headers {
            match response.headers().get(name.as_str()) {
                None => {
                    return Err(fail(TargetFailure::HttpHeader, format!("no {name} header")));
                }
                Some(value) => {
                    let text = value.to_str().unwrap_or_default();
                    if !text.contains(expected.as_str()) {
                        return Err(fail(
                            TargetFailure::HttpHeader,
                            format!("{name} does not contain {expected:?}"),
                        ));
                    }
                }
            }
        }
        if let Some(needle) = &check.body_contains {
            let needle = needle.as_bytes();
            let mut body: Vec<u8> = Vec::new();
            let mut found = false;
            while let Some(chunk) = response
                .chunk()
                .await
                .map_err(|e| (classify(&e), Some(status), Some(latency)))?
            {
                let searched_from = body.len().saturating_sub(needle.len().saturating_sub(1));
                let room = MAX_BODY_BYTES - body.len();
                body.extend_from_slice(&chunk[..chunk.len().min(room)]);
                if contains(&body[searched_from..], needle) {
                    found = true;
                    break;
                }
                if body.len() >= MAX_BODY_BYTES {
                    break;
                }
            }
            if !found {
                let message = if body.len() >= MAX_BODY_BYTES {
                    "the expected text is not in the first 1 MiB of the body".to_string()
                } else {
                    "the body does not contain the expected text".to_string()
                };
                return Err(fail(TargetFailure::HttpBody, message));
            }
        }
        Ok((status, latency))
    }
}

impl HttpProbe {
    #[allow(clippy::type_complexity)]
    async fn follow_by_hand(
        &self,
        check: &HttpCheck,
        original: Url,
        mut method: reqwest::Method,
        deadline: Duration,
    ) -> Result<reqwest::Response, (Failure, Option<u16>, Option<Duration>)> {
        let same_origin = |u: &Url| {
            u.scheme() == original.scheme()
                && u.host_str() == original.host_str()
                && u.port_or_known_default() == original.port_or_known_default()
        };
        let mut current = original.clone();
        let mut hops = 0;
        loop {
            let mut request = self.stay.request(method.clone(), current.clone());
            if same_origin(&current) {
                for (name, value) in &check.headers {
                    request = request.header(name.as_str(), value.as_str());
                }
            }
            let response = request
                .send()
                .await
                .map_err(|e| (classify(&e), None, None))?;
            let status = response.status();
            let next = status
                .is_redirection()
                .then(|| response.headers().get(reqwest::header::LOCATION))
                .flatten()
                .and_then(|v| v.to_str().ok())
                .and_then(|location| current.join(location).ok())
                .filter(|u| matches!(u.scheme(), "http" | "https"));
            let Some(next) = next else {
                return Ok(response);
            };
            hops += 1;
            if hops > MAX_REDIRECTS {
                return Err((
                    Failure::target(
                        TargetFailure::ConnectionFailed,
                        format!("more than {MAX_REDIRECTS} redirects"),
                    ),
                    Some(status.as_u16()),
                    None,
                ));
            }
            if let Some(failure) = literal_refusal(&next, &self.policy) {
                return Err((failure, Some(status.as_u16()), None));
            }
            if let Some(Host::Domain(host)) = next.host() {
                self.resolver
                    .resolve_within(host, deadline / 2)
                    .await
                    .map_err(|f| (f, Some(status.as_u16()), None))?;
            }
            // As browsers do: 303 becomes GET; 301/302 turn POST into GET; 307/308 keep it.
            if status == reqwest::StatusCode::SEE_OTHER && method != reqwest::Method::HEAD
                || (status == reqwest::StatusCode::MOVED_PERMANENTLY
                    || status == reqwest::StatusCode::FOUND)
                    && method == reqwest::Method::POST
            {
                method = reqwest::Method::GET;
            }
            current = next;
        }
    }
}

/// IP-literal hosts never reach the resolver, so the policy is applied to them here.
/// The failure for a URL whose host is an IP literal the policy refuses (reqwest never
/// resolves literals, so the resolver cannot see them); `None` for names and permitted literals.
pub fn literal_refusal(url: &Url, policy: &TargetPolicy) -> Option<Failure> {
    let ip = match url.host()? {
        Host::Ipv4(ip) => std::net::IpAddr::V4(ip),
        Host::Ipv6(ip) => std::net::IpAddr::V6(ip),
        Host::Domain(_) => return None,
    };
    (!policy.permits(ip)).then(|| {
        Failure::probe(
            ProbeFailure::TargetRefused,
            format!(
                "{ip} is not an address the target policy permits (see monitoring.allow_targets)"
            ),
        )
    })
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || haystack.windows(needle.len()).any(|w| w == needle)
}

/// Our own failures (policy refusals, DNS) travel inside reqwest's error chain.
fn classify(e: &reqwest::Error) -> Failure {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(s) = source {
        if let Some(failure) = s.downcast_ref::<Failure>() {
            return failure.clone();
        }
        if let Some(io) = s.downcast_ref::<std::io::Error>()
            && io.kind() == std::io::ErrorKind::ConnectionRefused
        {
            return Failure::target(TargetFailure::ConnectionRefused, "connection refused");
        }
        if let Some(tls) = s.downcast_ref::<rustls::Error>() {
            return Failure::target(TargetFailure::Tls, format!("TLS: {tls}"));
        }
        source = s.source();
    }
    if e.is_timeout() {
        return Failure::target(TargetFailure::Timeout, "timed out");
    }
    let detail = e
        .source()
        .map_or_else(|| e.to_string(), |s| format!("{e}: {s}"));
    Failure::target(TargetFailure::ConnectionFailed, detail)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::loopback_resolver;
    use axum::Router;
    use axum::http::{HeaderMap, StatusCode, header};
    use axum::response::IntoResponse;
    use axum::routing::{get, post};
    use meshuptime_domain::monitor::{
        HttpCheck, HttpMethod, ProbeFailure, ProbeOutcome, TargetFailure,
    };
    use std::collections::BTreeMap;
    use std::time::{Duration, Instant};

    async fn serve(router: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        format!("http://{addr}")
    }

    fn app() -> Router {
        Router::new()
            .route("/ok", get(|| async { ([("x-app", "v1")], "hello world") }))
            .route("/created", post(|| async { (StatusCode::CREATED, "made") }))
            .route(
                "/auth",
                get(|headers: HeaderMap| async move {
                    if headers
                        .get(header::AUTHORIZATION)
                        .is_some_and(|v| v == "Bearer t")
                    {
                        StatusCode::OK
                    } else {
                        StatusCode::UNAUTHORIZED
                    }
                }),
            )
            .route(
                "/to-metadata",
                get(|| async {
                    (
                        StatusCode::FOUND,
                        [(header::LOCATION, "http://169.254.169.254/latest/meta-data")],
                    )
                }),
            )
            .route(
                "/to-internal",
                get(|| async {
                    (
                        StatusCode::FOUND,
                        [(header::LOCATION, "http://internal.test/")],
                    )
                }),
            )
            .route(
                "/to-ok",
                get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/ok")]) }),
            )
            .route(
                "/big",
                get(|| async {
                    let mut body = vec![b'a'; 3 * 1024 * 1024];
                    body.extend_from_slice(b"needle");
                    body.into_response()
                }),
            )
    }

    fn check(url: String) -> HttpCheck {
        HttpCheck {
            url,
            method: HttpMethod::Get,
            expected_status: vec![],
            headers: BTreeMap::new(),
            expect_headers: BTreeMap::new(),
            body_contains: None,
            follow_redirects: true,
        }
    }

    fn probe() -> HttpProbe {
        HttpProbe::new(loopback_resolver(), Vec::new()).unwrap()
    }

    const DEADLINE: Duration = Duration::from_secs(5);

    #[tokio::test]
    async fn status_header_and_body_assertions() {
        let base = serve(app()).await;
        let p = probe();
        let mut c = check(format!("{base}/ok"));
        c.body_contains = Some("world".into());
        c.expect_headers.insert("X-App".into(), "v1".into());
        let report = p.check(&c, DEADLINE).await;
        assert_eq!(report.outcome, ProbeOutcome::Up, "{}", report.message);
        assert_eq!(report.status, Some(200));
        assert!(report.latency_ms.is_some());

        let mut c2 = c.clone();
        c2.expected_status = vec![201];
        assert_eq!(
            p.check(&c2, DEADLINE).await.outcome,
            ProbeOutcome::Down(TargetFailure::HttpStatus)
        );
        let mut c3 = c.clone();
        c3.body_contains = Some("nope".into());
        assert_eq!(
            p.check(&c3, DEADLINE).await.outcome,
            ProbeOutcome::Down(TargetFailure::HttpBody)
        );
        let mut c4 = c.clone();
        c4.expect_headers.insert("x-app".into(), "v2".into());
        c4.expect_headers.remove("X-App");
        assert_eq!(
            p.check(&c4, DEADLINE).await.outcome,
            ProbeOutcome::Down(TargetFailure::HttpHeader)
        );
        let mut c5 = c.clone();
        c5.expect_headers = [("x-missing".to_string(), String::new())]
            .into_iter()
            .collect();
        assert_eq!(
            p.check(&c5, DEADLINE).await.outcome,
            ProbeOutcome::Down(TargetFailure::HttpHeader)
        );

        // Request headers are sent, and other methods work.
        let mut auth = check(format!("{base}/auth"));
        assert_eq!(
            p.check(&auth, DEADLINE).await.outcome,
            ProbeOutcome::Down(TargetFailure::HttpStatus)
        );
        auth.headers
            .insert("authorization".into(), "Bearer t".into());
        assert_eq!(p.check(&auth, DEADLINE).await.outcome, ProbeOutcome::Up);
        let mut created = check(format!("{base}/created"));
        created.method = HttpMethod::Post;
        assert_eq!(p.check(&created, DEADLINE).await.outcome, ProbeOutcome::Up);
    }

    #[tokio::test]
    async fn redirects_are_checked_per_hop_against_the_policy() {
        let base = serve(app()).await;
        let p = probe();
        let refused = ProbeOutcome::ProbeError(ProbeFailure::TargetRefused);
        assert_eq!(
            p.check(&check(format!("{base}/to-metadata")), DEADLINE)
                .await
                .outcome,
            refused
        );
        assert_eq!(
            p.check(&check(format!("{base}/to-internal")), DEADLINE)
                .await
                .outcome,
            refused
        );
        assert_eq!(
            p.check(&check(format!("{base}/to-ok")), DEADLINE)
                .await
                .outcome,
            ProbeOutcome::Up
        );
        // Not following: the redirect itself is the answer (3xx is within 200-399).
        let mut stay = check(format!("{base}/to-metadata"));
        stay.follow_redirects = false;
        let report = p.check(&stay, DEADLINE).await;
        assert_eq!(
            (report.outcome, report.status),
            (ProbeOutcome::Up, Some(302))
        );
        // A target that is itself refused never gets a connection.
        assert_eq!(
            p.check(&check("http://10.1.2.3/".into()), DEADLINE)
                .await
                .outcome,
            refused
        );
    }

    #[tokio::test]
    async fn custom_headers_never_follow_a_redirect_to_another_origin() {
        use std::sync::{Arc, Mutex};
        let seen: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
        let record = |name: &'static str, seen: Arc<Mutex<Vec<(String, bool)>>>| {
            get(move |headers: HeaderMap| {
                let seen = seen.clone();
                async move {
                    seen.lock()
                        .unwrap()
                        .push((name.to_string(), headers.contains_key("x-api-key")));
                    StatusCode::OK
                }
            })
        };
        let other = serve(Router::new().route("/landing", record("other", seen.clone()))).await;
        let to_other = format!("{other}/landing");
        let origin = serve(
            Router::new()
                .route(
                    "/to-other",
                    get(move || {
                        let to = to_other.clone();
                        async move { (StatusCode::FOUND, [(header::LOCATION, to)]) }
                    }),
                )
                .route(
                    "/to-self",
                    get(|| async { (StatusCode::FOUND, [(header::LOCATION, "/landing")]) }),
                )
                .route("/landing", record("origin", seen.clone())),
        )
        .await;
        let p = probe();
        let mut c = check(format!("{origin}/to-other"));
        c.headers.insert("x-api-key".into(), "secret".into());
        assert_eq!(p.check(&c, DEADLINE).await.outcome, ProbeOutcome::Up);
        let mut same = c.clone();
        same.url = format!("{origin}/to-self");
        assert_eq!(p.check(&same, DEADLINE).await.outcome, ProbeOutcome::Up);
        let seen = seen.lock().unwrap().clone();
        assert_eq!(
            seen,
            vec![("other".to_string(), false), ("origin".to_string(), true)],
            "the key went to another origin, or not to the same one"
        );
    }

    #[tokio::test]
    async fn body_reads_stop_at_the_cap() {
        let base = serve(app()).await;
        let mut c = check(format!("{base}/big"));
        c.body_contains = Some("needle".into());
        let report = probe().check(&c, DEADLINE).await;
        assert_eq!(report.outcome, ProbeOutcome::Down(TargetFailure::HttpBody));
        assert!(report.message.contains("1 MiB"), "{}", report.message);
    }

    #[tokio::test]
    async fn a_silent_target_ends_at_the_deadline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        // Accepts, never answers.
        tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                if let Ok((stream, _)) = listener.accept().await {
                    held.push(stream);
                }
            }
        });
        let started = Instant::now();
        let report = probe()
            .check(
                &check(format!("http://{addr}/")),
                Duration::from_millis(300),
            )
            .await;
        assert_eq!(report.outcome, ProbeOutcome::Down(TargetFailure::Timeout));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn connection_refused_is_a_target_failure() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let report = probe()
            .check(&check(format!("http://{addr}/")), DEADLINE)
            .await;
        assert_eq!(
            report.outcome,
            ProbeOutcome::Down(TargetFailure::ConnectionRefused)
        );
    }

    #[tokio::test]
    async fn a_resolver_that_does_not_answer_is_a_probe_error_not_a_target_timeout() {
        let started = Instant::now();
        let report = probe()
            .check(&check("http://hang.test/".into()), Duration::from_secs(1))
            .await;
        assert_eq!(
            report.outcome,
            ProbeOutcome::ProbeError(ProbeFailure::ResolverUnavailable),
            "{}",
            report.message
        );
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn names_resolve_through_the_guarded_resolver() {
        let base = serve(app()).await;
        let port = base.rsplit(':').next().unwrap().to_string();
        let report = probe()
            .check(&check(format!("http://local.test:{port}/ok")), DEADLINE)
            .await;
        assert_eq!(report.outcome, ProbeOutcome::Up, "{}", report.message);
    }
}
