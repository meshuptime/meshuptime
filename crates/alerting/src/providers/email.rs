//! The email provider: plain-text mail over SMTP (lettre, async, rustls).
//!
//! The SMTP server is operator configuration, so unlike webhooks it is not subject to the
//! target policy. Production settings offer STARTTLS or implicit TLS only; a plaintext
//! transport exists for tests alone.

use crate::dispatch::{Provider, SendOutcome};
use async_trait::async_trait;
use lettre::message::{Mailbox, header::ContentType};
use lettre::transport::smtp::authentication::Credentials;
use lettre::{AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor};
use meshuptime_domain::notify::{ChannelSpec, ChannelTarget, Notification};
use secrecy::{ExposeSecret, SecretString};
use std::time::Duration;

/// Each SMTP command, and the whole send, must finish within these.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const SEND_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmtpSecurity {
    /// Connect in the clear and upgrade with STARTTLS (usually port 587); required, no downgrade.
    StartTls,
    /// TLS from the first byte (usually port 465).
    Tls,
}

#[derive(Clone, Debug)]
pub struct SmtpSettings {
    pub host: String,
    pub port: u16,
    pub security: SmtpSecurity,
    pub username: Option<String>,
    pub password: Option<SecretString>,
    /// The sender: `alerts@example.com` or `Name <alerts@example.com>`.
    pub from: String,
}

#[derive(Debug, thiserror::Error)]
pub enum EmailError {
    #[error("the SMTP sender address is not valid")]
    InvalidFrom,
    #[error("the SMTP transport could not be set up")]
    Transport,
}

pub struct EmailProvider {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
}

impl EmailProvider {
    pub fn new(settings: SmtpSettings) -> Result<EmailProvider, EmailError> {
        let from = settings
            .from
            .parse::<Mailbox>()
            .map_err(|_| EmailError::InvalidFrom)?;
        let builder = match settings.security {
            SmtpSecurity::StartTls => {
                AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(&settings.host)
            }
            SmtpSecurity::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(&settings.host),
        }
        .map_err(|_| EmailError::Transport)?
        .port(settings.port)
        .timeout(Some(COMMAND_TIMEOUT));
        let builder = match (settings.username, settings.password) {
            (Some(user), Some(password)) => {
                builder.credentials(Credentials::new(user, password.expose_secret().to_string()))
            }
            _ => builder,
        };
        Ok(EmailProvider {
            transport: builder.build(),
            from,
        })
    }

    /// A transport without TLS, for the in-test SMTP server. Production settings cannot
    /// ask for this.
    #[cfg(test)]
    pub(crate) fn plaintext(host: &str, port: u16, from: &str) -> EmailProvider {
        EmailProvider {
            transport: AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(host)
                .port(port)
                .timeout(Some(COMMAND_TIMEOUT))
                .build(),
            from: from.parse().expect("test sender address"),
        }
    }
}

fn message(from: &Mailbox, to: &[String], n: &Notification) -> Option<Message> {
    let mut builder = Message::builder()
        .from(from.clone())
        .subject(n.payload.title.clone())
        .message_id(Some(format!("<{}@meshuptime>", n.notification_id.as_str())))
        .header(ContentType::TEXT_PLAIN);
    for address in to {
        builder = builder.to(address.parse().ok()?);
    }
    builder.body(n.payload.text.clone()).ok()
}

/// 4xx replies, timeouts and connection failures are retried; 5xx replies are final. Only
/// the reply code is reported, never the server's text.
fn classify(e: &lettre::transport::smtp::Error) -> SendOutcome {
    if e.is_permanent() {
        let code = e.status().map(|c| format!(" {c}")).unwrap_or_default();
        return SendOutcome::Failed {
            detail: format!("the SMTP server refused the message (reply{code})"),
        };
    }
    let detail = if e.is_transient() {
        let code = e.status().map(|c| format!(" {c}")).unwrap_or_default();
        format!("the SMTP server deferred the message (reply{code})")
    } else if e.is_timeout() {
        "the SMTP server timed out".to_string()
    } else if e.is_tls() {
        "TLS to the SMTP server failed".to_string()
    } else {
        "could not talk to the SMTP server".to_string()
    };
    SendOutcome::Retry {
        detail,
        retry_after_ms: None,
    }
}

#[async_trait]
impl Provider for EmailProvider {
    fn can_deliver(&self, channel: &ChannelSpec) -> bool {
        matches!(channel.target, ChannelTarget::Email { .. })
    }

    async fn send(&self, n: &Notification, channel: &ChannelSpec) -> SendOutcome {
        let ChannelTarget::Email { to } = &channel.target else {
            return SendOutcome::Failed {
                detail: "not an email channel".into(),
            };
        };
        let Some(message) = message(&self.from, to, n) else {
            return SendOutcome::Failed {
                detail: "a recipient address or the message is not valid".into(),
            };
        };
        match tokio::time::timeout(SEND_TIMEOUT, self.transport.send(message)).await {
            Ok(Ok(_)) => SendOutcome::Delivered {
                detail: "accepted by the SMTP server".into(),
            },
            Ok(Err(e)) => classify(&e),
            Err(_) => SendOutcome::Retry {
                detail: "the SMTP server timed out".into(),
                retry_after_ms: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]
    use super::*;
    use crate::providers::testkit::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    /// A minimal SMTP server: records the envelope and the message, answers `rcpt` and
    /// `data_end` with the given replies.
    struct SmtpServer {
        port: u16,
        lines: Arc<Mutex<Vec<String>>>,
        data: Arc<Mutex<Vec<String>>>,
    }

    async fn smtp_server(rcpt: &'static str, data_end: &'static str) -> SmtpServer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let lines = Arc::new(Mutex::new(Vec::new()));
        let data = Arc::new(Mutex::new(Vec::new()));
        let (l, d) = (lines.clone(), data.clone());
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let (l, d) = (l.clone(), d.clone());
                tokio::spawn(async move {
                    let (r, mut w) = stream.into_split();
                    let mut r = BufReader::new(r);
                    w.write_all(b"220 test ESMTP\r\n").await.unwrap();
                    let mut in_data = false;
                    let mut message = String::new();
                    let mut line = String::new();
                    loop {
                        line.clear();
                        if r.read_line(&mut line).await.unwrap_or(0) == 0 {
                            return;
                        }
                        if in_data {
                            if line == ".\r\n" {
                                in_data = false;
                                d.lock().unwrap().push(std::mem::take(&mut message));
                                w.write_all(format!("{data_end}\r\n").as_bytes())
                                    .await
                                    .unwrap();
                            } else {
                                message.push_str(&line);
                            }
                            continue;
                        }
                        l.lock().unwrap().push(line.trim_end().to_string());
                        let upper = line.to_ascii_uppercase();
                        let reply = if upper.starts_with("EHLO") || upper.starts_with("HELO") {
                            "250 test\r\n".to_string()
                        } else if upper.starts_with("RCPT") {
                            format!("{rcpt}\r\n")
                        } else if upper.starts_with("DATA") {
                            in_data = true;
                            "354 go ahead\r\n".to_string()
                        } else if upper.starts_with("QUIT") {
                            w.write_all(b"221 bye\r\n").await.ok();
                            return;
                        } else {
                            "250 ok\r\n".to_string()
                        };
                        w.write_all(reply.as_bytes()).await.unwrap();
                    }
                });
            }
        });
        SmtpServer { port, lines, data }
    }

    fn email_channel(to: &[&str]) -> ChannelSpec {
        channel(ChannelTarget::Email {
            to: to.iter().map(|s| s.to_string()).collect(),
        })
    }

    #[tokio::test]
    async fn email_speaks_smtp() {
        let server = smtp_server("250 ok", "250 queued").await;
        let p =
            EmailProvider::plaintext("127.0.0.1", server.port, "Mesh Uptime <alerts@mesh.test>");
        let n = notification("web is down", "2 checks failed");
        let out = p
            .send(&n, &email_channel(&["a@ops.test", "b@ops.test"]))
            .await;
        assert!(matches!(out, SendOutcome::Delivered { .. }), "{out:?}");

        let lines = server.lines.lock().unwrap().join("\n");
        assert!(lines.contains("MAIL FROM:<alerts@mesh.test>"), "{lines}");
        assert!(lines.contains("RCPT TO:<a@ops.test>"), "{lines}");
        assert!(lines.contains("RCPT TO:<b@ops.test>"), "{lines}");
        let data = server.data.lock().unwrap()[0].clone();
        assert!(
            data.contains(&format!(
                "Message-ID: <{}@meshuptime>",
                n.notification_id.as_str()
            )),
            "{data}"
        );
        assert!(data.contains("Subject: web is down"), "{data}");
        assert!(data.contains("To: a@ops.test, b@ops.test"), "{data}");
        assert!(
            data.contains("From: \"Mesh Uptime\" <alerts@mesh.test>"),
            "{data}"
        );
        assert!(data.contains("2 checks failed"), "{data}");
    }

    #[tokio::test]
    async fn an_announcement_mails_its_title_severity_and_body() {
        let server = smtp_server("250 ok", "250 queued").await;
        let p = EmailProvider::plaintext("127.0.0.1", server.port, "alerts@mesh.test");
        let n = announcement_notification();
        let out = p.send(&n, &email_channel(&["a@ops.test"])).await;
        assert!(matches!(out, SendOutcome::Delivered { .. }), "{out:?}");
        let data = server.data.lock().unwrap()[0].clone();
        assert!(
            data.contains("Subject: Announcement: Planned database upgrade"),
            "{data}"
        );
        assert!(data.contains("Expect brief errors."), "{data}");
        assert!(data.contains("Severity: warning."), "{data}");
        assert!(!data.contains("00000000-0000-0000-0000"), "{data}");
    }

    #[tokio::test]
    async fn a_title_cannot_inject_headers() {
        let server = smtp_server("250 ok", "250 queued").await;
        let p = EmailProvider::plaintext("127.0.0.1", server.port, "alerts@mesh.test");
        let n = notification("down\r\nBcc: evil@x.test", "x");
        let out = p.send(&n, &email_channel(&["a@ops.test"])).await;
        assert!(matches!(out, SendOutcome::Delivered { .. }), "{out:?}");
        let data = server.data.lock().unwrap()[0].clone();
        assert!(
            !data
                .lines()
                .any(|l| l.to_ascii_lowercase().starts_with("bcc:")),
            "{data}"
        );
    }

    #[tokio::test]
    async fn smtp_4xx_retries_and_5xx_fails() {
        let temp = smtp_server("451 try later", "250 queued").await;
        let perm = smtp_server("550 no such user", "250 queued").await;
        let data_temp = smtp_server("250 ok", "452 mailbox full").await;
        let n = notification("t", "x");
        let c = email_channel(&["a@ops.test"]);
        let out = EmailProvider::plaintext("127.0.0.1", temp.port, "a@mesh.test")
            .send(&n, &c)
            .await;
        assert!(
            matches!(&out, SendOutcome::Retry { detail, .. } if detail.contains("451")),
            "{out:?}"
        );
        let out = EmailProvider::plaintext("127.0.0.1", perm.port, "a@mesh.test")
            .send(&n, &c)
            .await;
        match &out {
            SendOutcome::Failed { detail } => {
                assert!(detail.contains("550"), "{detail}");
                assert!(
                    !detail.contains("no such user"),
                    "server text is not echoed"
                );
            }
            other => panic!("{other:?}"),
        }
        let out = EmailProvider::plaintext("127.0.0.1", data_temp.port, "a@mesh.test")
            .send(&n, &c)
            .await;
        assert!(matches!(&out, SendOutcome::Retry { .. }), "{out:?}");
    }

    #[tokio::test]
    async fn a_refused_connection_is_retried() {
        let gone = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let p = EmailProvider::plaintext("127.0.0.1", gone, "a@mesh.test");
        let out = p
            .send(&notification("t", "x"), &email_channel(&["a@ops.test"]))
            .await;
        assert!(matches!(out, SendOutcome::Retry { .. }), "{out:?}");
    }

    #[tokio::test]
    async fn an_unusable_recipient_is_failed_without_sending() {
        let server = smtp_server("250 ok", "250 queued").await;
        let p = EmailProvider::plaintext("127.0.0.1", server.port, "a@mesh.test");
        let out = p
            .send(&notification("t", "x"), &email_channel(&["not an address"]))
            .await;
        assert!(matches!(out, SendOutcome::Failed { .. }), "{out:?}");
        assert!(server.lines.lock().unwrap().is_empty());
    }

    #[test]
    fn settings_validate_the_sender_and_hide_the_password() {
        let settings = |from: &str| SmtpSettings {
            host: "smtp.example.com".into(),
            port: 587,
            security: SmtpSecurity::StartTls,
            username: Some("u".into()),
            password: Some(SecretString::from("pw-SECRET-1".to_string())),
            from: from.into(),
        };
        assert!(EmailProvider::new(settings("alerts@example.com")).is_ok());
        assert!(EmailProvider::new(settings("Mesh <alerts@example.com>")).is_ok());
        assert!(matches!(
            EmailProvider::new(settings("nope")),
            Err(EmailError::InvalidFrom)
        ));
        assert!(!format!("{:?}", settings("a@b.test")).contains("pw-SECRET-1"));
    }

    #[test]
    fn can_deliver_is_email_channels_only() {
        let p = EmailProvider::plaintext("127.0.0.1", 1, "a@mesh.test");
        assert!(p.can_deliver(&email_channel(&["a@ops.test"])));
        assert!(!p.can_deliver(&channel(ChannelTarget::Slack {
            url_ref: "s".into()
        })));
    }
}
