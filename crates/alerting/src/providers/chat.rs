//! Slack and Discord incoming webhooks. The webhook URL is the credential, so it lives in a
//! node-local secret file named by the channel's `url_ref`.
//!
//! Incident text can contain anything a monitor's name or a probe's message contains, so it
//! must not become a mention, a masked link or an embed. Slack text has `&`, `<` and `>`
//! escaped (the only characters Slack treats as markup for `<!channel>`, `<@user>` and
//! `<url|label>`). Discord messages switch mention parsing off (`allowed_mentions.parse =
//! []`), suppress embeds (`flags: 4`, so a URL in the text gets no preview from the sender's
//! site) and backslash-escape Discord markdown in the title and text, so `[label](url)` is
//! shown as typed. A bare URL in the text may still be shown as a plain link, with its real
//! address visible.

use super::{HttpSender, NotifierSecrets};
use crate::dispatch::{Provider, SendOutcome};
use async_trait::async_trait;
use meshuptime_domain::notify::{ChannelSpec, ChannelTarget, Notification};
use secrecy::ExposeSecret;
use serde_json::json;
use std::sync::Arc;

/// Discord rejects messages longer than this many characters.
pub const DISCORD_MAX_CHARS: usize = 2000;

pub struct ChatProvider {
    http: Arc<HttpSender>,
    secrets: Arc<NotifierSecrets>,
}

impl ChatProvider {
    pub fn new(http: Arc<HttpSender>, secrets: Arc<NotifierSecrets>) -> ChatProvider {
        ChatProvider { http, secrets }
    }
}

/// Slack's escaping: `&`, `<` and `>` become entities.
fn slack_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn slack_body(n: &Notification) -> Vec<u8> {
    let p = &n.payload;
    let text = format!("*{}*\n{}", slack_escape(&p.title), slack_escape(&p.text));
    json!({ "text": text }).to_string().into_bytes()
}

/// Characters Discord renders as markdown (or as `<...>` autolinks and mentions).
const DISCORD_MARKDOWN: &str = "\\[]()*_~`|>#<";
/// `SUPPRESS_EMBEDS`.
const DISCORD_SUPPRESS_EMBEDS: u32 = 1 << 2;

/// Appends `s` with markdown escaped, stopping before the character (with its backslash)
/// that would take `content` past `budget` characters.
fn push_discord_escaped(content: &mut String, budget: &mut usize, s: &str) {
    for ch in s.chars() {
        let cost = if DISCORD_MARKDOWN.contains(ch) { 2 } else { 1 };
        if cost > *budget {
            *budget = 0;
            return;
        }
        if cost == 2 {
            content.push('\\');
        }
        content.push(ch);
        *budget -= cost;
    }
}

fn discord_body(n: &Notification) -> Vec<u8> {
    let p = &n.payload;
    let mut content = String::from("**");
    let mut budget = DISCORD_MAX_CHARS - 2;
    push_discord_escaped(&mut content, &mut budget, &p.title);
    if budget >= 3 {
        content.push_str("**\n");
        budget -= 3;
    }
    push_discord_escaped(&mut content, &mut budget, &p.text);
    json!({
        "content": content,
        "allowed_mentions": { "parse": [] },
        "flags": DISCORD_SUPPRESS_EMBEDS,
    })
    .to_string()
    .into_bytes()
}

#[async_trait]
impl Provider for ChatProvider {
    fn can_deliver(&self, channel: &ChannelSpec) -> bool {
        match &channel.target {
            ChannelTarget::Slack { url_ref } | ChannelTarget::Discord { url_ref } => {
                self.secrets.contains(url_ref)
            }
            _ => false,
        }
    }

    async fn send(&self, n: &Notification, channel: &ChannelSpec) -> SendOutcome {
        let (url_ref, body) = match &channel.target {
            ChannelTarget::Slack { url_ref } => (url_ref, slack_body(n)),
            ChannelTarget::Discord { url_ref } => (url_ref, discord_body(n)),
            _ => {
                return SendOutcome::Failed {
                    detail: "not a Slack or Discord channel".into(),
                };
            }
        };
        let Some(url) = self.secrets.get(url_ref) else {
            return SendOutcome::Retry {
                detail: "the webhook URL is not held by this node".into(),
                retry_after_ms: None,
            };
        };
        self.http
            .post_json(url.expose_secret(), Vec::new(), body)
            .await
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::providers::testkit::*;
    use meshuptime_domain::notify::ChannelTarget;
    use meshuptime_probe::TargetPolicy;

    fn slack() -> ChannelSpec {
        channel(ChannelTarget::Slack {
            url_ref: "slack".into(),
        })
    }

    fn discord() -> ChannelSpec {
        channel(ChannelTarget::Discord {
            url_ref: "discord".into(),
        })
    }

    async fn setup(script: Vec<Reply>, policy: TargetPolicy) -> (Receiver, ChatProvider) {
        let rx = Receiver::start(script).await;
        let secrets = secrets(&[
            ("slack", &rx.url("/services/T000/SECRETTOKEN")),
            ("discord", &rx.url("/api/webhooks/1/SECRETTOKEN")),
        ]);
        (rx, ChatProvider::new(sender(policy), secrets))
    }

    #[tokio::test]
    async fn chat_bodies_carry_the_text() {
        let (rx, p) = setup(vec![], loopback_policy()).await;
        let n = notification("web is down", "2 checks failed\nsince 08:00");
        for c in [slack(), discord()] {
            let out = p.send(&n, &c).await;
            assert!(matches!(out, SendOutcome::Delivered { .. }), "{out:?}");
        }
        let slack_body = rx.json(0);
        assert_eq!(
            slack_body["text"],
            "*web is down*\n2 checks failed\nsince 08:00"
        );
        assert_eq!(slack_body.as_object().unwrap().len(), 1);
        let discord_body = rx.json(1);
        assert_eq!(
            discord_body["content"],
            "**web is down**\n2 checks failed\nsince 08:00"
        );
        assert_eq!(
            discord_body["allowed_mentions"]["parse"],
            serde_json::json!([])
        );
        let (headers, _) = rx.request(0);
        assert_eq!(headers["content-type"], "application/json");
        assert!(headers.get("x-meshuptime-signature").is_none());
    }

    #[tokio::test]
    async fn announcements_read_as_title_severity_and_body() {
        let (rx, p) = setup(vec![], loopback_policy()).await;
        let n = announcement_notification();
        for c in [slack(), discord()] {
            let out = p.send(&n, &c).await;
            assert!(matches!(out, SendOutcome::Delivered { .. }), "{out:?}");
        }
        let slack_text = rx.json(0)["text"].as_str().unwrap().to_string();
        let discord_text = rx.json(1)["content"].as_str().unwrap().to_string();
        assert!(
            slack_text.starts_with(
                "*Announcement: Planned database upgrade*\nExpect brief errors.\nWe post updates here.\n\nSeverity: warning.\nFrom "
            ),
            "{slack_text}"
        );
        assert!(
            discord_text
                .starts_with("**Announcement: Planned database upgrade**\nExpect brief errors."),
            "{discord_text}"
        );
        // No internal ids: neither the announcement's nor its event's.
        for text in [&slack_text, &discord_text] {
            assert!(text.contains("Severity: warning."), "{text}");
            assert!(!text.contains("00000000-0000-0000-0000"), "{text}");
        }
    }

    #[tokio::test]
    async fn mentions_and_links_arrive_inert() {
        let (rx, p) = setup(vec![], loopback_policy()).await;
        let n = notification(
            "<!channel> & <@U123>",
            "see <https://evil.test|click> @everyone @here <!here>",
        );
        p.send(&n, &slack()).await;
        p.send(&n, &discord()).await;
        let text = rx.json(0)["text"].as_str().unwrap().to_string();
        assert_eq!(
            text,
            "*&lt;!channel&gt; &amp; &lt;@U123&gt;*\nsee &lt;https://evil.test|click&gt; @everyone @here &lt;!here&gt;"
        );
        assert!(!text.contains('<') && !text.contains('>'));
        // Discord: mention parsing is switched off, so @everyone is plain text.
        let d = rx.json(1);
        assert_eq!(d["allowed_mentions"]["parse"], serde_json::json!([]));
        assert!(d["content"].as_str().unwrap().contains("@everyone"));
        assert_eq!(d["flags"], 4, "embeds are suppressed");
    }

    #[tokio::test]
    async fn discord_markdown_links_arrive_inert() {
        let (rx, p) = setup(vec![], loopback_policy()).await;
        let n = notification(
            "[Acknowledge here](https://phish.example)",
            "*bold* _it_ ~~x~~ `c` ||spoiler|| > quote # head <https://a.test> [a](https://b.test)\\",
        );
        p.send(&n, &discord()).await;
        let content = rx.json(0)["content"].as_str().unwrap().to_string();
        assert!(
            content.contains("\\[Acknowledge here\\]\\(https://phish.example\\)"),
            "{content}"
        );
        // Every markdown character in the incident text is escaped; only our own bold
        // markers and the newline are live.
        let body = content.strip_prefix("**").unwrap();
        let mut escaped = false;
        for ch in body.chars() {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else {
                assert!(!"[]()_~`|>#<".contains(ch), "live {ch:?} in {content}");
            }
        }
        assert!(!escaped, "no dangling backslash: {content}");
    }

    #[tokio::test]
    async fn discord_content_is_at_most_2000_characters() {
        let (rx, p) = setup(vec![], loopback_policy()).await;
        let n = notification("t", &"é".repeat(3000));
        p.send(&n, &discord()).await;
        let content = rx.json(0)["content"].as_str().unwrap().to_string();
        assert_eq!(content.chars().count(), 2000);
        // Escaping doubles these; the cut falls between escape sequences, never inside one.
        for title in ["t", "tt"] {
            let n = notification(title, &"[".repeat(3000));
            p.send(&n, &discord()).await;
        }
        for i in 1..=2 {
            let content = rx.json(i)["content"].as_str().unwrap().to_string();
            assert!(
                content.chars().count() <= 2000,
                "{}",
                content.chars().count()
            );
            assert!(
                content.ends_with("\\["),
                "ends on a whole escape: {}",
                &content[content.len() - 4..]
            );
        }
    }

    #[tokio::test]
    async fn discord_rate_limit_body_is_honored_without_a_header() {
        let (_rx, p) = setup(
            vec![
                Reply::status(429).with_body(r#"{"message":"slow down","retry_after":1.5}"#),
                Reply::status(429)
                    .with_header("retry-after", "3")
                    .with_body(r#"{"retry_after":99}"#),
                Reply::status(429).with_body("not json"),
            ],
            loopback_policy(),
        )
        .await;
        let n = notification("t", "x");
        let outs = [
            p.send(&n, &discord()).await,
            p.send(&n, &discord()).await,
            p.send(&n, &discord()).await,
        ];
        assert!(
            matches!(
                &outs[0],
                SendOutcome::Retry {
                    retry_after_ms: Some(1500),
                    ..
                }
            ),
            "{outs:?}"
        );
        assert!(
            matches!(
                &outs[1],
                SendOutcome::Retry {
                    retry_after_ms: Some(3000),
                    ..
                }
            ),
            "{outs:?}"
        );
        assert!(
            matches!(
                &outs[2],
                SendOutcome::Retry {
                    retry_after_ms: None,
                    ..
                }
            ),
            "{outs:?}"
        );
    }

    #[tokio::test]
    async fn a_redirect_is_failed_and_not_followed() {
        let (rx, p) = setup(
            vec![Reply::status(307).with_header("location", "http://127.0.0.1:1/x")],
            loopback_policy(),
        )
        .await;
        let out = p.send(&notification("t", "x"), &slack()).await;
        assert!(matches!(out, SendOutcome::Failed { .. }), "{out:?}");
        assert_eq!(rx.requests(), 1);
    }

    #[tokio::test]
    async fn the_secret_url_never_reaches_a_detail() {
        let (rx, p) = setup(vec![], TargetPolicy::default_deny()).await;
        let n = notification("t", "x");
        let refused = p.send(&n, &slack()).await;
        assert_eq!(rx.requests(), 0);
        let (_rx2, p2) = setup(vec![Reply::status(500)], loopback_policy()).await;
        let retry = p2.send(&n, &slack()).await;
        for out in [refused, retry] {
            let shown = format!("{out:?}");
            assert!(
                !shown.contains("SECRETTOKEN") && !shown.contains("127.0.0.1"),
                "{shown}"
            );
        }
    }

    #[test]
    fn can_deliver_needs_the_url_ref_to_be_held() {
        let p = ChatProvider::new(
            sender(loopback_policy()),
            secrets(&[("slack", "http://x.test/")]),
        );
        assert!(p.can_deliver(&slack()));
        assert!(!p.can_deliver(&discord()));
        let web = channel(ChannelTarget::Webhook {
            url: "http://x.test/".into(),
            secret_ref: None,
        });
        assert!(!p.can_deliver(&web));
    }
}
