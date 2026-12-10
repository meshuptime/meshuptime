//! Corrosion v1.0.0 wire types (corro-api-types `TypedQueryEvent`, `ExecResponse`,
//! `HealthResponse`), verified against the tag's source.

use crate::{Error, SqlValue};
use serde::Deserialize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Insert,
    Update,
    Delete,
}

/// One NDJSON event from `/v1/queries` or `/v1/subscriptions`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueryEvent {
    Columns(Vec<String>),
    /// `[row number or subscription rowid, cells]`
    Row(u64, Vec<SqlValue>),
    #[serde(rename = "eoq")]
    Eoq {
        #[serde(default)]
        time: f64,
        #[serde(default)]
        change_id: Option<u64>,
    },
    /// `[kind, rowid, cells (all columns, even on delete), change_id]`
    Change(ChangeKind, u64, Vec<SqlValue>, u64),
    Error(String),
}

pub fn parse_event(line: &[u8]) -> Result<QueryEvent, Error> {
    serde_json::from_slice(line).map_err(|e| {
        Error::Serialization(format!(
            "unexpected event {:?}: {e}",
            String::from_utf8_lossy(&line[..line.len().min(200)])
        ))
    })
}

#[derive(Debug, Deserialize)]
pub struct ExecResponse {
    pub results: Vec<ExecResultWire>,
    #[serde(default)]
    pub time: f64,
    #[serde(default)]
    pub version: Option<u64>,
    #[serde(default)]
    pub actor_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum ExecResultWire {
    Execute {
        rows_affected: u64,
        #[serde(default)]
        time: f64,
    },
    Error {
        error: String,
    },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HealthWire {
    Response(HealthResponseWire),
    Error(String),
}

#[derive(Debug, Deserialize)]
pub struct HealthResponseWire {
    pub gaps: i64,
    pub members: i64,
    pub p99_lag: f64,
    pub queue_size: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SqlValue;

    #[test]
    fn query_events_parse() {
        let ev = |s: &str| parse_event(s.as_bytes()).unwrap();
        assert_eq!(
            ev(r#"{"columns":["a"]}"#),
            QueryEvent::Columns(vec!["a".into()])
        );
        assert_eq!(
            ev(r#"{"row":[1,["x",2]]}"#),
            QueryEvent::Row(1, vec![SqlValue::Text("x".into()), SqlValue::Integer(2)])
        );
        assert_eq!(
            ev(r#"{"eoq":{"time":0.0}}"#),
            QueryEvent::Eoq {
                time: 0.0,
                change_id: None
            }
        );
        assert_eq!(
            ev(r#"{"eoq":{"time":1e-8,"change_id":4}}"#),
            QueryEvent::Eoq {
                time: 1e-8,
                change_id: Some(4)
            }
        );
        assert_eq!(ev(r#"{"error":"boom"}"#), QueryEvent::Error("boom".into()));
        assert_eq!(
            ev(r#"{"change":["update",2,["x"],7]}"#),
            QueryEvent::Change(ChangeKind::Update, 2, vec![SqlValue::Text("x".into())], 7)
        );
        assert!(parse_event(b"{\"mystery\":1}").is_err());
        assert!(parse_event(b"not json").is_err());
    }

    #[test]
    fn exec_response_parses_success_and_error() {
        let ok: ExecResponse = serde_json::from_str(r#"{"results":[{"rows_affected":1,"time":0.1}],"time":0.2,"version":42,"actor_id":"d5f143e7ba65421c938c850ce78fc9f2"}"#).unwrap();
        assert_eq!(ok.version, Some(42));
        assert!(matches!(
            ok.results[0],
            ExecResultWire::Execute {
                rows_affected: 1,
                ..
            }
        ));
        let err: ExecResponse = serde_json::from_str(
            r#"{"results":[{"error":"rusqlite: x"}],"time":0.0,"version":null}"#,
        )
        .unwrap();
        assert!(
            matches!(&err.results[0], ExecResultWire::Error { error } if error == "rusqlite: x")
        );
    }

    #[test]
    fn health_parses_both_shapes() {
        let r: HealthWire = serde_json::from_str(
            r#"{"response":{"gaps":0,"members":3,"p99_lag":0.12,"queue_size":0}}"#,
        )
        .unwrap();
        assert!(matches!(
            r,
            HealthWire::Response(HealthResponseWire { members: 3, .. })
        ));
        let e: HealthWire =
            serde_json::from_str(r#"{"error":"no p99 lag information available"}"#).unwrap();
        assert!(matches!(e, HealthWire::Error(ref m) if m.contains("p99")));
    }
}
