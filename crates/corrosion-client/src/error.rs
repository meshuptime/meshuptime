//! Error taxonomy (spec §6) and classification of Corrosion responses.
//!
//! The key property is [`Error::write_disposition`]: whether a write *might* have been
//! applied. Retrying is safe when it was not executed or was rolled back; an unknown
//! outcome is retried only for writes the caller declared idempotent.

use crate::GuardError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    Query,
    Transaction,
    Subscribe,
    Health,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No request reached the server.
    Connect,
    /// The request was sent; the response did not arrive in time.
    Request,
    /// A streaming response stalled.
    Stream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnavailableReason {
    /// Corrosion load-shed the request (503): not executed.
    Overloaded,
    /// Could not connect: not executed.
    Unreachable,
    /// The database itself is busy or failing; transactions were rolled back.
    Db,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteDisposition {
    NotExecuted,
    RolledBack,
    /// The write may or may not have been applied.
    Unknown,
    NotApplicable,
}

#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum Error {
    #[error("transport error: {0}")]
    Transport(String),
    #[error("timed out ({phase:?})")]
    Timeout { phase: Phase },
    #[error("invalid statement: {0}")]
    InvalidStatement(String),
    #[error("schema incompatible: {0}")]
    SchemaIncompatible(String),
    #[error("transaction failed: {message}")]
    TransactionFailed { constraint: bool, message: String },
    #[error("serialization error: {0}")]
    Serialization(String),
    #[error("subscription error: {message}")]
    Subscription {
        resync_required: bool,
        message: String,
    },
    #[error("corrosion unavailable: {0:?}")]
    Unavailable(UnavailableReason),
    #[error("write outcome unknown: {0}")]
    AmbiguousWrite(String),
    #[error("unauthorized (check the Corrosion bearer token)")]
    Unauthorized,
    #[error("request reached a different Corrosion endpoint than configured")]
    Misdirected,
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("statement rejected by guard: {0}")]
    Guard(GuardError),
}

impl Error {
    pub fn write_disposition(&self) -> WriteDisposition {
        match self {
            Error::Unavailable(UnavailableReason::Overloaded | UnavailableReason::Unreachable)
            | Error::Timeout {
                phase: Phase::Connect,
            }
            | Error::Unauthorized
            | Error::Misdirected
            | Error::Guard(_) => WriteDisposition::NotExecuted,
            Error::Unavailable(UnavailableReason::Db)
            | Error::InvalidStatement(_)
            | Error::SchemaIncompatible(_)
            | Error::TransactionFailed { .. } => WriteDisposition::RolledBack,
            Error::AmbiguousWrite(_)
            | Error::Timeout { .. }
            | Error::Transport(_)
            | Error::Protocol(_)
            | Error::Serialization(_) => WriteDisposition::Unknown,
            Error::Subscription { .. } => WriteDisposition::NotApplicable,
        }
    }

    /// Worth retrying (subject to the write disposition rules).
    pub fn is_transient(&self) -> bool {
        matches!(
            self,
            Error::Unavailable(_)
                | Error::Timeout { .. }
                | Error::Transport(_)
                | Error::AmbiguousWrite(_)
        )
    }

    /// Low-cardinality label for metrics.
    pub fn metric_class(&self) -> &'static str {
        match self {
            Error::Transport(_) => "transport",
            Error::Timeout { .. } => "timeout",
            Error::InvalidStatement(_) => "invalid_statement",
            Error::SchemaIncompatible(_) => "schema_incompatible",
            Error::TransactionFailed { .. } => "transaction_failed",
            Error::Serialization(_) => "serialization",
            Error::Subscription { .. } => "subscription",
            Error::Unavailable(_) => "unavailable",
            Error::AmbiguousWrite(_) => "ambiguous_write",
            Error::Unauthorized => "unauthorized",
            Error::Misdirected => "misdirected",
            Error::Protocol(_) => "protocol",
            Error::Guard(_) => "guard",
        }
    }
}

/// The error text Corrosion put in a response body, whichever shape it used.
fn body_message(body: &[u8]) -> String {
    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) {
        if let Some(m) = v.get("error").and_then(|e| e.as_str()) {
            return m.to_string();
        }
        if let Some(m) = v.get("results").and_then(|r| r.as_array()).and_then(|r| {
            r.iter()
                .find_map(|x| x.get("error").and_then(|e| e.as_str()))
        }) {
            return m.to_string();
        }
    }
    String::from_utf8_lossy(&body[..body.len().min(500)])
        .trim()
        .to_string()
}

/// Classify a non-2xx Corrosion response.
pub fn classify_response(status: u16, body: &[u8], op: Op) -> Error {
    let message = body_message(body);
    match status {
        401 => Error::Unauthorized,
        421 => Error::Misdirected,
        400 if message.contains("invalid HTTP header (authorization)") => Error::Unauthorized,
        400 if message.contains("no existing subscription found") => Error::Subscription {
            resync_required: true,
            message,
        },
        404 if op == Op::Subscribe => Error::Subscription {
            resync_required: true,
            message,
        },
        400 | 500 => classify_sqlite_message(&message),
        503 => Error::Unavailable(UnavailableReason::Overloaded),
        _ => Error::Protocol(format!("unexpected HTTP {status}: {message}")),
    }
}

/// Map an SQLite/rusqlite error message to an error kind (verified against the real binary
/// in the integration tests; see docs/architecture/corrosion-assessment.md §11).
pub fn classify_sqlite_message(message: &str) -> Error {
    let m = message.to_ascii_lowercase();
    let has = |needle: &str| m.contains(needle);
    if has("no such table") || has("has no column named") || has("no such column") {
        Error::SchemaIncompatible(message.to_string())
    } else if has("constraint failed") {
        Error::TransactionFailed {
            constraint: true,
            message: message.to_string(),
        }
    } else if has("syntax error")
        || has("incomplete input")
        || has("execute returned results")
        || has("statement is not readonly")
        || has("at least 1 statement is required")
        || has("multiple statements")
    {
        Error::InvalidStatement(message.to_string())
    } else if has("database is locked")
        || has("database table is locked")
        || has("busy")
        || has("interrupted")
        || has("disk i/o error")
        || has("database or disk is full")
        || has("unable to open")
    {
        Error::Unavailable(UnavailableReason::Db)
    } else {
        Error::TransactionFailed {
            constraint: false,
            message: message.to_string(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tx500(msg: &str) -> Error {
        let body =
            serde_json::json!({"results":[{"error": msg}],"time":0.0,"version":null}).to_string();
        classify_response(500, body.as_bytes(), Op::Transaction)
    }

    #[test]
    fn tx_500_maps_kinds() {
        let cases: Vec<(&str, &str)> = vec![
            (
                "rusqlite: no such table: nope (actor_id: Some(x), version: None)",
                "schema_incompatible",
            ),
            (
                "rusqlite: table monitors has no column named zzz (actor_id: ...)",
                "schema_incompatible",
            ),
            ("rusqlite: no such column: zzz", "schema_incompatible"),
            (
                "rusqlite: UNIQUE constraint failed: t.a",
                "transaction_failed",
            ),
            (
                "rusqlite: near \"SELEC\": syntax error",
                "invalid_statement",
            ),
            (
                "rusqlite: Execute returned results - did you mean to call query?",
                "invalid_statement",
            ),
            // Observed from Corrosion v1.0.0 for a truncated statement (live characterization).
            (
                "rusqlite: incomplete input (actor_id: None, version: None)",
                "invalid_statement",
            ),
            ("rusqlite: database is locked", "unavailable"),
            ("rusqlite: something unexpected", "transaction_failed"),
        ];
        for (msg, class) in cases {
            let e = tx500(msg);
            assert_eq!(e.metric_class(), class, "{msg}");
            assert_eq!(
                e.write_disposition(),
                WriteDisposition::RolledBack,
                "a 500 rolled back: {msg}"
            );
        }
        assert!(matches!(
            tx500("x: UNIQUE constraint failed: t.a"),
            Error::TransactionFailed {
                constraint: true,
                ..
            }
        ));
        assert!(matches!(
            tx500("x"),
            Error::TransactionFailed {
                constraint: false,
                ..
            }
        ));
    }

    #[test]
    fn status_mapping() {
        let e = classify_response(503, b"max concurrency limit reached", Op::Transaction);
        assert_eq!(e, Error::Unavailable(UnavailableReason::Overloaded));
        assert_eq!(e.write_disposition(), WriteDisposition::NotExecuted);
        assert!(e.is_transient());
        assert_eq!(classify_response(401, b"", Op::Query), Error::Unauthorized);
        assert_eq!(
            classify_response(400, b"invalid HTTP header (authorization)", Op::Query),
            Error::Unauthorized
        );
        assert_eq!(classify_response(421, b"", Op::Query), Error::Misdirected);
        assert!(matches!(
            classify_response(400, br#"{"error":"statement is not readonly"}"#, Op::Query),
            Error::InvalidStatement(_)
        ));
        assert!(matches!(
            classify_response(400, br#"{"error":"no such table: x"}"#, Op::Query),
            Error::SchemaIncompatible(_)
        ));
        assert!(matches!(
            classify_response(
                404,
                br#"{"error":"could not find subscription with id 1"}"#,
                Op::Subscribe
            ),
            Error::Subscription {
                resync_required: true,
                ..
            }
        ));
        assert!(matches!(
            classify_response(418, b"teapot", Op::Query),
            Error::Protocol(_)
        ));
    }

    #[test]
    fn dispositions_and_transience() {
        let cases: Vec<(Error, WriteDisposition, bool)> = vec![
            (
                Error::Unavailable(UnavailableReason::Unreachable),
                WriteDisposition::NotExecuted,
                true,
            ),
            (
                Error::Unavailable(UnavailableReason::Overloaded),
                WriteDisposition::NotExecuted,
                true,
            ),
            (
                Error::Unavailable(UnavailableReason::Db),
                WriteDisposition::RolledBack,
                true,
            ),
            (
                Error::AmbiguousWrite("t".into()),
                WriteDisposition::Unknown,
                true,
            ),
            (
                Error::Timeout {
                    phase: Phase::Connect,
                },
                WriteDisposition::NotExecuted,
                true,
            ),
            (
                Error::Timeout {
                    phase: Phase::Request,
                },
                WriteDisposition::Unknown,
                true,
            ),
            (
                Error::Transport("reset".into()),
                WriteDisposition::Unknown,
                true,
            ),
            (Error::Unauthorized, WriteDisposition::NotExecuted, false),
            (Error::Misdirected, WriteDisposition::NotExecuted, false),
            (
                Error::Guard(crate::GuardError::Empty),
                WriteDisposition::NotExecuted,
                false,
            ),
            (
                Error::InvalidStatement("x".into()),
                WriteDisposition::RolledBack,
                false,
            ),
            (
                Error::SchemaIncompatible("x".into()),
                WriteDisposition::RolledBack,
                false,
            ),
            (
                Error::TransactionFailed {
                    constraint: false,
                    message: "x".into(),
                },
                WriteDisposition::RolledBack,
                false,
            ),
            (
                Error::Protocol("x".into()),
                WriteDisposition::Unknown,
                false,
            ),
            (
                Error::Serialization("x".into()),
                WriteDisposition::Unknown,
                false,
            ),
        ];
        for (e, disposition, transient) in cases {
            assert_eq!(e.write_disposition(), disposition, "{e:?}");
            assert_eq!(e.is_transient(), transient, "{e:?}");
        }
    }
}
