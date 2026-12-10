//! Notification providers (design Part A §A4–A5): webhook, Slack, Discord and email.
//!
//! The HTTP providers share [`HttpSender`]: one client whose every connection goes through
//! the probe crate's guarded resolver (so notifications obey the same target policy as
//! checks), IP-literal hosts checked before sending, no redirects, no proxy, a 10 s total
//! deadline. No detail or error produced here contains a URL, a secret or a response body.

use std::sync::Arc;

pub mod chat;
pub mod email;
pub mod secrets;
#[cfg(test)]
mod testkit;
pub mod webhook;

pub use chat::ChatProvider;
pub use email::{EmailProvider, SmtpSecurity, SmtpSettings};
pub use secrets::{NotifierSecrets, SecretsError};
pub use webhook::WebhookProvider;

use crate::dispatch::SendOutcome;
use meshuptime_domain::notify::MAX_DETAIL_CHARS;
use meshuptime_probe::{Failure, GuardedResolver, TargetPolicy, literal_refusal};
use std::time::Duration;
use url::Url;

/// The longest a receiver can ask us to wait.
pub const MAX_RETRY_AFTER: Duration = Duration::from_secs(3600);
/// Total time one HTTP delivery may take, connection to last byte.
pub const HTTP_DEADLINE: Duration = Duration::from_secs(10);
/// How much of a 429 body is read, to find a `retry_after` (Discord).
const MAX_RATE_LIMIT_BODY: usize = 4096;

pub(crate) const REFUSED_BY_POLICY: &str = "target not permitted by this node's policy";

/// POSTs for the HTTP providers; see the module docs.
pub struct HttpSender {
    client: reqwest::Client,
    policy: TargetPolicy,
}

impl HttpSender {
    pub fn new(resolver: GuardedResolver) -> Result<HttpSender, reqwest::Error> {
        let policy = resolver.policy().clone();
        let client = reqwest::Client::builder()
            .dns_resolver(Arc::new(resolver))
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("meshuptime/", env!("CARGO_PKG_VERSION")))
            .timeout(HTTP_DEADLINE)
            .pool_idle_timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(2)
            .build()?;
        Ok(HttpSender { client, policy })
    }

    /// Sends `body` as JSON. The outcome's detail names a status or an error class only.
    pub(crate) async fn post_json(
        &self,
        url: &str,
        headers: Vec<(&'static str, String)>,
        body: Vec<u8>,
    ) -> SendOutcome {
        let Ok(url) = Url::parse(url) else {
            return failed("the target URL is not valid");
        };
        if !matches!(url.scheme(), "http" | "https") {
            return failed("the target URL is not http or https");
        }
        // reqwest never resolves IP literals, so the resolver cannot see them.
        if literal_refusal(&url, &self.policy).is_some() {
            return failed(REFUSED_BY_POLICY);
        }
        let mut request = self
            .client
            .post(url)
            .header("content-type", "application/json")
            .body(body);
        for (name, value) in headers {
            request = request.header(name, value);
        }
        let response = match request.send().await {
            Ok(r) => r,
            Err(e) => return classify_error(&e),
        };
        let status = response.status().as_u16();
        let header_wait = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_retry_after);
        let wait = if status == 429 && header_wait.is_none() {
            body_retry_after(response).await
        } else {
            header_wait
        };
        classify_status(status, wait)
    }
}

fn failed(detail: &str) -> SendOutcome {
    SendOutcome::Failed {
        detail: detail.to_string(),
    }
}

/// What an HTTP status means for delivery. 2xx delivered; 408, 425, 429 and 5xx retried;
/// everything else (other 4xx, and redirects, which are never followed) is final.
pub(crate) fn classify_status(status: u16, wait: Option<Duration>) -> SendOutcome {
    let detail = format!("status {status}");
    match status {
        200..=299 => SendOutcome::Delivered { detail },
        408 | 425 | 429 | 500..=599 => SendOutcome::Retry {
            detail,
            retry_after_ms: wait
                .map(|w| i64::try_from(w.min(MAX_RETRY_AFTER).as_millis()).unwrap_or(i64::MAX)),
        },
        300..=399 => SendOutcome::Failed {
            detail: format!("status {status} (redirects are not followed)"),
        },
        _ => SendOutcome::Failed { detail },
    }
}

/// Transport errors are retried, except a refusal by the target policy (which travels in
/// the error chain from the guarded resolver). `reqwest::Error`'s own text carries the URL,
/// so only its class is reported.
fn classify_error(e: &reqwest::Error) -> SendOutcome {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(s) = source {
        if let Some(f) = s.downcast_ref::<Failure>() {
            use meshuptime_domain::monitor::{ProbeFailure, ProbeOutcome};
            if f.outcome == ProbeOutcome::ProbeError(ProbeFailure::TargetRefused) {
                return failed(REFUSED_BY_POLICY);
            }
        }
        source = s.source();
    }
    let class = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "connection failed"
    } else if e.is_redirect() {
        "redirect"
    } else {
        "transport error"
    };
    let mut detail = class.to_string();
    meshuptime_probe::truncate_chars(&mut detail, MAX_DETAIL_CHARS);
    SendOutcome::Retry {
        detail,
        retry_after_ms: None,
    }
}

/// `Retry-After`: whole seconds, or an HTTP date.
pub(crate) fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if let Ok(secs) = value.parse::<u64>() {
        return Some(Duration::from_secs(secs));
    }
    let when = jiff::fmt::rfc2822::parse(value).ok()?.timestamp();
    let ms = when.as_millisecond() - jiff::Timestamp::now().as_millisecond();
    Some(Duration::from_millis(u64::try_from(ms).unwrap_or(0)))
}

/// Discord answers 429 with `{"retry_after": 1.5}` (seconds) in the body.
async fn body_retry_after(mut response: reqwest::Response) -> Option<Duration> {
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_RATE_LIMIT_BODY {
            return None;
        }
    }
    let secs = serde_json::from_slice::<serde_json::Value>(&body)
        .ok()?
        .get("retry_after")?
        .as_f64()?;
    (secs.is_finite() && secs >= 0.0).then(|| Duration::from_secs_f64(secs.min(3600.0)))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;

    #[test]
    fn retry_after_reads_seconds_and_http_dates() {
        assert_eq!(parse_retry_after("7"), Some(Duration::from_secs(7)));
        assert_eq!(parse_retry_after(" 0 "), Some(Duration::ZERO));
        assert_eq!(parse_retry_after("soon"), None);
        // A date in the past is "now".
        assert_eq!(
            parse_retry_after("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(Duration::ZERO)
        );
        let soon = jiff::Timestamp::now() + jiff::SignedDuration::from_secs(60);
        let header = jiff::fmt::rfc2822::to_string(&soon.in_tz("UTC").unwrap())
            .unwrap()
            .replace("+0000", "GMT");
        let wait = parse_retry_after(&header).unwrap();
        assert!(
            wait > Duration::from_secs(50) && wait <= Duration::from_secs(60),
            "{wait:?}"
        );
    }

    /// Sends through every HTTP provider, with a secret URL or key, to a server answering
    /// 2xx, 429, 500, 400 and a redirect, and to a refused target: nothing that reaches an
    /// attempt detail may hold the secret value or the secret URL.
    #[tokio::test]
    async fn no_send_outcome_carries_a_secret() {
        use super::testkit::*;
        use crate::dispatch::Provider;
        use meshuptime_domain::notify::ChannelTarget;
        use meshuptime_probe::TargetPolicy;

        const KEY: &str = "whsec-KEYVALUE-98765";
        let script = || {
            vec![
                Reply::status(200),
                Reply::status(429).with_header("retry-after", "2"),
                Reply::status(500).with_body("body mentions SECRETTOKEN and KEYVALUE"),
                Reply::status(400),
                Reply::status(302).with_header("location", "http://127.0.0.1:1/SECRETTOKEN"),
            ]
        };
        let statuses = [200u16, 429, 500, 400, 302];
        for (policy, open) in [
            (loopback_policy(), true),
            (TargetPolicy::default_deny(), false),
        ] {
            let http = sender(policy);
            // Each provider gets its own receiver, so each sees the whole script.
            for kind in ["slack", "discord", "webhook"] {
                let rx = Receiver::start(script()).await;
                let chat_url = rx.url("/services/SECRETTOKEN");
                let secrets = secrets(&[
                    ("slack", &chat_url),
                    ("discord", &chat_url),
                    ("hookkey", KEY),
                ]);
                let chat = ChatProvider::new(http.clone(), secrets.clone());
                let hook = WebhookProvider::new(http.clone(), secrets);
                let n = notification("t", "x");
                let target = match kind {
                    "slack" => channel(ChannelTarget::Slack {
                        url_ref: "slack".into(),
                    }),
                    "discord" => channel(ChannelTarget::Discord {
                        url_ref: "discord".into(),
                    }),
                    _ => channel(ChannelTarget::Webhook {
                        url: rx.url("/hook/SECRETTOKEN"),
                        secret_ref: Some("hookkey".into()),
                    }),
                };
                for status in statuses {
                    let out = if kind == "webhook" {
                        hook.send(&n, &target).await
                    } else {
                        chat.send(&n, &target).await
                    };
                    let shown = format!("{out:?}");
                    for secret in [KEY, "SECRETTOKEN", chat_url.as_str(), "127.0.0.1"] {
                        assert!(
                            !shown.contains(secret),
                            "{kind} after a {status}: {secret} in {shown}"
                        );
                    }
                    if open {
                        let expected = match status {
                            200 => matches!(out, SendOutcome::Delivered { .. }),
                            429 | 500 => matches!(out, SendOutcome::Retry { .. }),
                            _ => matches!(out, SendOutcome::Failed { .. }),
                        };
                        assert!(expected, "{kind} answered {status}: {shown}");
                    } else {
                        assert!(
                            matches!(&out, SendOutcome::Failed { detail } if detail == REFUSED_BY_POLICY),
                            "{kind} refused: {shown}"
                        );
                    }
                }
                // The script was really consumed: every status reached the receiver, or,
                // for a refused target, nothing did.
                assert_eq!(
                    rx.requests(),
                    if open { statuses.len() } else { 0 },
                    "{kind}"
                );
            }
        }
    }
}
