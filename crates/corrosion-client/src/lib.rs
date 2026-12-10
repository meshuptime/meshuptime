//! A typed client for the Corrosion v1.0.0 HTTP API (see docs/architecture/corrosion-assessment.md).

mod client;
mod error;
mod guard;
pub mod metrics;
mod ndjson;
mod retry;
mod row;
mod statement;
mod subscription;
mod value;
pub mod wire;

pub use client::{
    ClientConfig, CorrosionClient, ExecResult, HealthReport, Idempotency, QueryResult, TxOutcome,
};
pub use error::{
    Error, Op, Phase, UnavailableReason, WriteDisposition, classify_response,
    classify_sqlite_message,
};
pub use guard::{GuardError, StatementKind, classify};
pub use ndjson::NdjsonDecoder;
pub use retry::RetryPolicy;
pub use row::{DecodeError, FromRow, FromSql, Row};
pub use statement::Statement;
pub use subscription::{SubscribeOptions, Subscription, SubscriptionEvent};
pub use value::SqlValue;
