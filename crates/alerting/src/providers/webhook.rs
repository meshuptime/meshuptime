//! The webhook provider: a signed JSON POST.
//!
//! # Request
//!
//! `POST <url>` with `Content-Type: application/json`, `User-Agent: meshuptime/<version>`
//! and an `Idempotency-Key` holding the notification id: a notification can be delivered
//! more than once (at-least-once delivery), always with the same key, so a receiver that
//! remembers keys can drop repeats. The body:
//!
//! ```json
//! {"id": "<notification id>", "event": "incident.opened", "occurred_at": "2027-01-15T08:00:00.000Z",
//!  "incident_id": "<uuid, when there is one>", "monitor_ids": ["<uuid>"],
//!  "title": "...", "text": "..."}
//! ```
//!
//! `event` is `incident.` plus `opened`, `resolved`, `reopened`, `acknowledged`, `updated`,
//! `maintenance` or `test`, or `announcement.published` for an announcement's first
//! publication. An announcement's body carries `announcement_id` instead of `incident_id`, and
//! `monitor_ids` is empty; its `text` is the announcement's body, its severity and its window:
//!
//! ```json
//! {"id": "<notification id>", "event": "announcement.published",
//!  "occurred_at": "2027-01-15T08:00:00.000Z", "announcement_id": "<uuid>", "monitor_ids": [],
//!  "title": "Announcement: ...", "text": "...\n\nSeverity: warning.\nFrom ... until ...."}
//! ```
//!
//! # Verifying the signature
//!
//! When the channel names a `secret_ref`, the request carries
//! `X-Meshuptime-Signature: t=<unix seconds>,v1=<hex>`, where `<hex>` is the lowercase hex
//! HMAC-SHA256, keyed with the secret, of the ASCII string `"<t>.<raw request body>"`.
//! The key is the secret file's content with leading and trailing ASCII whitespace
//! (space, tab, CR, LF, form feed) removed, as UTF-8 bytes; a file holding `key\n` signs
//! with `key`. A receiver should:
//!
//! 1. split the header on `,` and read `t` and `v1`;
//! 2. compute `HMAC-SHA256(secret, t + "." + raw_body)` over the bytes it received, before
//!    any JSON parsing;
//! 3. compare it with `v1` in constant time;
//! 4. reject the request if `t` is more than a few minutes from its own clock (replays).
//!
//! # Responses
//!
//! 2xx is delivery. 408, 425, 429 and 5xx are retried (honouring `Retry-After`, up to one
//! hour); other statuses, including redirects (never followed), are final.

use super::{HttpSender, NotifierSecrets};
use crate::dispatch::{Provider, SendOutcome};
use async_trait::async_trait;
use hmac::{Hmac, KeyInit, Mac};
use meshuptime_domain::notify::{ChannelSpec, ChannelTarget, Notification, NotificationSource};
use secrecy::ExposeSecret;
use serde_json::json;
use sha2::Sha256;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

pub struct WebhookProvider {
    http: Arc<HttpSender>,
    secrets: Arc<NotifierSecrets>,
}

impl WebhookProvider {
    pub fn new(http: Arc<HttpSender>, secrets: Arc<NotifierSecrets>) -> WebhookProvider {
        WebhookProvider { http, secrets }
    }
}

fn body(n: &Notification) -> Vec<u8> {
    let p = &n.payload;
    let event = match n.source {
        NotificationSource::Announcement { .. } => "announcement.published".to_string(),
        NotificationSource::Incident { .. } | NotificationSource::Test { .. } => {
            format!("incident.{}", n.on.as_str())
        }
    };
    let mut doc = json!({
        "id": n.notification_id.as_str(),
        "event": event,
        "occurred_at": p.occurred_at.to_rfc3339(),
        "monitor_ids": n.monitor_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "title": p.title,
        "text": p.text,
    });
    if let Some(id) = p.incident_id {
        doc["incident_id"] = json!(id.to_string());
    }
    if let NotificationSource::Announcement {
        announcement_id, ..
    } = n.source
    {
        doc["announcement_id"] = json!(announcement_id.to_string());
    }
    doc.to_string().into_bytes()
}

/// `t=<unix seconds>,v1=<hex HMAC-SHA256(secret, "<t>.<body>")>`.
fn signature(secret: &str, unix_secs: u64, body: &[u8]) -> Option<String> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).ok()?;
    mac.update(unix_secs.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    Some(format!(
        "t={unix_secs},v1={}",
        hex::encode(mac.finalize().into_bytes())
    ))
}

#[async_trait]
impl Provider for WebhookProvider {
    fn can_deliver(&self, channel: &ChannelSpec) -> bool {
        match &channel.target {
            ChannelTarget::Webhook { secret_ref, .. } => secret_ref
                .as_deref()
                .is_none_or(|name| self.secrets.contains(name)),
            _ => false,
        }
    }

    async fn send(&self, n: &Notification, channel: &ChannelSpec) -> SendOutcome {
        let ChannelTarget::Webhook { url, secret_ref } = &channel.target else {
            return SendOutcome::Failed {
                detail: "not a webhook channel".into(),
            };
        };
        let body = body(n);
        let mut headers = vec![("idempotency-key", n.notification_id.as_str().to_string())];
        if let Some(name) = secret_ref {
            let Some(secret) = self.secrets.get(name) else {
                return SendOutcome::Retry {
                    detail: "the signing secret is not held by this node".into(),
                    retry_after_ms: None,
                };
            };
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            let Some(sig) = signature(secret.expose_secret(), now, &body) else {
                return SendOutcome::Failed {
                    detail: "the signing secret cannot be used".into(),
                };
            };
            headers.push(("x-meshuptime-signature", sig));
        }
        self.http.post_json(url, headers, body).await
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::providers::testkit::*;
    use hmac::{Hmac, KeyInit, Mac};
    use meshuptime_domain::notify::ChannelTarget;
    use meshuptime_probe::TargetPolicy;
    use sha2::Sha256;

    const SECRET: &str = "whsec-test-0123456789";

    fn hook(url: String, secret_ref: Option<&str>) -> ChannelSpec {
        channel(ChannelTarget::Webhook {
            url,
            secret_ref: secret_ref.map(str::to_string),
        })
    }

    fn provider(policy: TargetPolicy) -> WebhookProvider {
        WebhookProvider::new(sender(policy), secrets(&[("hookkey", SECRET)]))
    }

    /// The receiver's side of the documented recipe.
    fn verify(header: &str, body: &[u8], secret: &str) -> bool {
        let mut t = None;
        let mut v1 = None;
        for part in header.split(',') {
            match part.split_once('=') {
                Some(("t", v)) => t = Some(v),
                Some(("v1", v)) => v1 = Some(v),
                _ => {}
            }
        }
        let (Some(t), Some(v1)) = (t, v1) else {
            return false;
        };
        let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();
        mac.update(t.as_bytes());
        mac.update(b".");
        mac.update(body);
        hex::encode(mac.finalize().into_bytes()) == v1
    }

    #[tokio::test]
    async fn webhook_signs_and_sends_an_idempotency_key() {
        let rx = Receiver::start(vec![]).await;
        let p = provider(loopback_policy());
        let n = notification("web is down", "2 checks failed");
        let c = hook(rx.url("/hook/TOKEN123"), Some("hookkey"));
        let out = p.send(&n, &c).await;
        assert!(matches!(out, SendOutcome::Delivered { .. }), "{out:?}");

        let (headers, body) = rx.request(0);
        assert_eq!(headers["content-type"], "application/json");
        assert_eq!(headers["idempotency-key"], n.notification_id.as_str());
        assert!(
            headers["user-agent"]
                .to_str()
                .unwrap()
                .starts_with("meshuptime/")
        );
        let sig = headers["x-meshuptime-signature"].to_str().unwrap();
        assert!(sig.starts_with("t="), "{sig}");
        assert!(verify(sig, &body, SECRET), "signature verifies: {sig}");
        assert!(!verify(sig, &body, "another-secret"));
        let mut tampered = body.clone();
        tampered.push(b' ');
        assert!(!verify(sig, &tampered, SECRET));

        let json = rx.json(0);
        assert_eq!(json["id"], n.notification_id.as_str());
        assert_eq!(json["event"], "incident.opened");
        assert_eq!(json["title"], "web is down");
        assert_eq!(json["text"], "2 checks failed");
        assert_eq!(json["occurred_at"], "2027-01-15T08:00:00.000Z");
        assert_eq!(
            json["monitor_ids"][0],
            "00000000-0000-0000-0000-000000000003"
        );
        assert!(json.get("incident_id").is_none());
    }

    #[tokio::test]
    async fn the_hmac_key_is_the_secret_file_trimmed() {
        for raw in ["key\n\n", "  key  ", "key"] {
            let rx = Receiver::start(vec![]).await;
            let p = WebhookProvider::new(sender(loopback_policy()), secrets(&[("hookkey", raw)]));
            let c = hook(rx.url("/"), Some("hookkey"));
            p.send(&notification("t", "x"), &c).await;
            let (headers, body) = rx.request(0);
            let sig = headers["x-meshuptime-signature"].to_str().unwrap();
            assert!(verify(sig, &body, "key"), "{raw:?}: {sig}");
        }
    }

    #[tokio::test]
    async fn without_a_secret_ref_the_body_is_unsigned() {
        let rx = Receiver::start(vec![]).await;
        let p = provider(loopback_policy());
        let out = p
            .send(&notification("t", "x"), &hook(rx.url("/"), None))
            .await;
        assert!(matches!(out, SendOutcome::Delivered { .. }), "{out:?}");
        assert!(rx.request(0).0.get("x-meshuptime-signature").is_none());
    }

    #[tokio::test]
    async fn status_codes_classify() {
        let rx = Receiver::start(vec![
            Reply::status(204),
            Reply::status(429).with_header("retry-after", "7"),
            Reply::status(429).with_header("retry-after", "999999"),
            Reply::status(503),
            Reply::status(408),
            Reply::status(400).with_body("secret detail in the body"),
            Reply::status(404),
            Reply::status(302).with_header("location", "http://127.0.0.1:1/elsewhere"),
        ])
        .await;
        let p = provider(loopback_policy());
        let c = hook(rx.url("/hook/TOKEN123"), None);
        let n = notification("t", "x");
        let mut outs = Vec::new();
        for _ in 0..8 {
            outs.push(p.send(&n, &c).await);
        }
        assert!(matches!(outs[0], SendOutcome::Delivered { .. }), "{outs:?}");
        assert!(
            matches!(
                &outs[1],
                SendOutcome::Retry {
                    retry_after_ms: Some(7000),
                    ..
                }
            ),
            "{outs:?}"
        );
        assert!(
            matches!(
                &outs[2],
                SendOutcome::Retry {
                    retry_after_ms: Some(3_600_000),
                    ..
                }
            ),
            "capped at one hour: {outs:?}"
        );
        assert!(
            matches!(
                &outs[3],
                SendOutcome::Retry {
                    retry_after_ms: None,
                    ..
                }
            ),
            "{outs:?}"
        );
        assert!(matches!(&outs[4], SendOutcome::Retry { .. }), "{outs:?}");
        assert!(matches!(&outs[5], SendOutcome::Failed { .. }), "{outs:?}");
        assert!(matches!(&outs[6], SendOutcome::Failed { .. }), "{outs:?}");
        assert!(matches!(&outs[7], SendOutcome::Failed { .. }), "{outs:?}");
        assert_eq!(rx.requests(), 8, "the redirect was not followed");
        for out in &outs {
            let d = match out {
                SendOutcome::Delivered { detail }
                | SendOutcome::Retry { detail, .. }
                | SendOutcome::Failed { detail } => detail,
            };
            assert!(d.contains("status"), "{d}");
            assert!(!d.contains("TOKEN123") && !d.contains("127.0.0.1"), "{d}");
            assert!(!d.contains("secret detail"), "{d}");
        }
    }

    #[tokio::test]
    async fn a_connection_error_is_retried_without_naming_the_url() {
        let gone = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap()
        };
        let p = provider(loopback_policy());
        let c = hook(format!("http://{gone}/hook/TOKEN123"), None);
        match p.send(&notification("t", "x"), &c).await {
            SendOutcome::Retry { detail, .. } => {
                assert!(
                    !detail.contains("TOKEN123") && !detail.contains("127.0.0.1"),
                    "{detail}"
                )
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn internal_targets_are_refused_by_policy() {
        let rx = Receiver::start(vec![]).await;
        let p = provider(TargetPolicy::default_deny());
        let n = notification("t", "x");
        // An IP literal, and a name that resolves into loopback.
        let by_name = format!("http://internal.test:{}/x", rx.addr.port());
        for url in [rx.url("/hook/TOKEN123"), by_name] {
            match p.send(&n, &hook(url, None)).await {
                SendOutcome::Failed { detail } => {
                    assert_eq!(detail, "target not permitted by this node's policy")
                }
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(rx.requests(), 0, "nothing was sent");
    }

    #[test]
    fn can_deliver_needs_the_secret_ref_to_be_held() {
        let p = provider(loopback_policy());
        assert!(p.can_deliver(&hook("http://x.test/".into(), None)));
        assert!(p.can_deliver(&hook("http://x.test/".into(), Some("hookkey"))));
        assert!(!p.can_deliver(&hook("http://x.test/".into(), Some("missing"))));
        let other = channel(ChannelTarget::Email {
            to: vec!["a@b.test".into()],
        });
        assert!(!p.can_deliver(&other));
    }

    #[tokio::test]
    async fn an_announcement_is_announcement_published_with_its_id() {
        let rx = Receiver::start(vec![]).await;
        let p = provider(loopback_policy());
        let n = announcement_notification();
        let out = p.send(&n, &hook(rx.url("/hook"), Some("hookkey"))).await;
        assert!(matches!(out, SendOutcome::Delivered { .. }), "{out:?}");
        let (headers, body) = rx.request(0);
        assert_eq!(headers["idempotency-key"], n.notification_id.as_str());
        let sig = headers["x-meshuptime-signature"].to_str().unwrap();
        assert!(verify(sig, &body, SECRET));
        let json = rx.json(0);
        assert_eq!(json["event"], "announcement.published");
        assert_eq!(
            json["announcement_id"],
            "00000000-0000-0000-0000-000000000005"
        );
        assert!(json.get("incident_id").is_none());
        assert_eq!(json["monitor_ids"], serde_json::json!([]));
        assert_eq!(json["id"], n.notification_id.as_str());
        assert_eq!(json["title"], "Announcement: Planned database upgrade");
        assert_eq!(
            json["text"],
            "Expect brief errors.\nWe post updates here.\n\nSeverity: warning.\nFrom 2027-01-15T08:01:00.000Z until 2027-01-15T09:00:00.000Z."
        );
        assert_eq!(json["occurred_at"], "2027-01-15T08:00:00.000Z");
    }
}
