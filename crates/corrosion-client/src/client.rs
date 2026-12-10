//! The Corrosion HTTP client (spec §6).

use crate::metrics::{names, op_label};
use crate::retry::RetryPolicy;
use crate::wire::{ExecResponse, ExecResultWire, HealthWire, QueryEvent, parse_event};
use crate::{
    Error, FromRow, GuardError, NdjsonDecoder, Op, Phase, Row, Statement, StatementKind,
    UnavailableReason, WriteDisposition, classify_response, classify_sqlite_message,
};
use futures::StreamExt;
use secrecy::{ExposeSecret, SecretString};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};
use url::Url;

const ENDPOINT_NAME_HEADER: &str = "x-corrosion-requested-endpoint-name";
const MAX_ERROR_BODY: usize = 64 * 1024;

#[derive(Clone)]
pub struct ClientConfig {
    pub base_url: Url,
    pub bearer_token: Option<SecretString>,
    pub endpoint_name: Option<String>,
    pub connect_timeout: Duration,
    /// Whole-operation budget for reads (all attempts).
    pub query_timeout: Duration,
    /// Whole-operation budget for writes (all attempts). A write still unanswered when it
    /// runs out has an unknown outcome.
    pub write_timeout: Duration,
    pub retry: RetryPolicy,
    pub max_line_bytes: usize,
    pub pool_idle_timeout: Duration,
}

impl ClientConfig {
    pub fn new(base_url: Url) -> Self {
        ClientConfig {
            base_url,
            bearer_token: None,
            endpoint_name: None,
            connect_timeout: Duration::from_secs(2),
            query_timeout: Duration::from_secs(5),
            write_timeout: Duration::from_secs(10),
            retry: RetryPolicy::default(),
            max_line_bytes: 8 * 1024 * 1024,
            pool_idle_timeout: Duration::from_secs(90),
        }
    }
}

impl std::fmt::Debug for ClientConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientConfig")
            .field("base_url", &self.base_url.as_str())
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "<redacted>"),
            )
            .field("endpoint_name", &self.endpoint_name)
            .field("query_timeout", &self.query_timeout)
            .field("write_timeout", &self.write_timeout)
            .finish_non_exhaustive()
    }
}

/// Whether a write may safely be sent twice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Idempotency {
    Idempotent,
    NotIdempotent,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExecResult {
    pub rows_affected: u64,
    pub time_secs: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TxOutcome {
    pub results: Vec<ExecResult>,
    /// This node's db_version for the commit; `None` if nothing replicated changed.
    pub version: Option<u64>,
    /// The local Corrosion actor (32 hex chars).
    pub actor_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HealthReport {
    /// Corrosion's own database check passed.
    pub db_ok: bool,
    pub gaps: Option<i64>,
    pub members: Option<i64>,
    /// `None` when no remote change arrived recently (idle cluster or single node).
    pub p99_lag_secs: Option<f64>,
    pub queue_size: Option<u64>,
}

#[derive(Clone, Debug)]
pub struct CorrosionClient {
    http: reqwest::Client,
    cfg: Arc<ClientConfig>,
}

impl CorrosionClient {
    pub fn new(cfg: ClientConfig) -> Result<Self, Error> {
        let http = reqwest::Client::builder()
            .connect_timeout(cfg.connect_timeout)
            .pool_idle_timeout(cfg.pool_idle_timeout)
            .no_proxy()
            .http1_only()
            .build()
            .map_err(|e| Error::Transport(format!("building HTTP client: {e}")))?;
        Ok(CorrosionClient {
            http,
            cfg: Arc::new(cfg),
        })
    }

    pub fn config(&self) -> &ClientConfig {
        &self.cfg
    }

    pub(crate) fn url(&self, path: &str, params: &[(&str, String)]) -> Result<Url, Error> {
        let mut url = self
            .cfg
            .base_url
            .join(path)
            .map_err(|e| Error::Protocol(format!("bad URL path {path}: {e}")))?;
        if !params.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in params {
                pairs.append_pair(k, v);
            }
        }
        Ok(url)
    }

    pub(crate) fn request(&self, method: reqwest::Method, url: Url) -> reqwest::RequestBuilder {
        let mut rb = self.http.request(method, url);
        if let Some(token) = &self.cfg.bearer_token {
            rb = rb.bearer_auth(token.expose_secret());
        }
        if let Some(name) = &self.cfg.endpoint_name {
            rb = rb.header(ENDPOINT_NAME_HEADER, name);
        }
        rb
    }

    /// Run a read statement and collect all rows.
    pub async fn query(&self, stmt: &Statement) -> Result<QueryResult, Error> {
        match stmt.kind() {
            Ok(StatementKind::Read) => {}
            Ok(StatementKind::Write) => return Err(Error::Guard(GuardError::WriteInQuery)),
            Err(g) => return Err(Error::Guard(g)),
        }
        self.with_retries(
            Op::Query,
            self.cfg.query_timeout,
            Idempotency::Idempotent,
            |budget| self.query_once(stmt, budget),
        )
        .await
    }

    /// Run a read statement and decode every row.
    pub async fn query_as<T: FromRow>(&self, stmt: &Statement) -> Result<Vec<T>, Error> {
        let result = self.query(stmt).await?;
        result
            .rows
            .iter()
            .map(|r| T::from_row(r).map_err(|e| Error::Serialization(e.to_string())))
            .collect()
    }

    /// Execute write statements in one Corrosion transaction (all or nothing).
    pub async fn transaction(
        &self,
        stmts: &[Statement],
        idempotency: Idempotency,
    ) -> Result<TxOutcome, Error> {
        if stmts.is_empty() {
            return Err(Error::Guard(GuardError::Empty));
        }
        for s in stmts {
            match s.kind() {
                Ok(StatementKind::Write) => {}
                Ok(StatementKind::Read) => return Err(Error::Guard(GuardError::ReadInTransaction)),
                Err(g) => return Err(Error::Guard(g)),
            }
        }
        #[allow(clippy::cast_precision_loss)]
        metrics::histogram!(names::TX_STATEMENTS).record(stmts.len() as f64);
        self.with_retries(
            Op::Transaction,
            self.cfg.write_timeout,
            idempotency,
            |budget| self.tx_once(stmts, budget),
        )
        .await
    }

    /// Corrosion's health signal. Called with `failure_status=200`: on an idle cluster
    /// Corrosion reports "no p99 lag information" with its default 503, which is not an
    /// outage (see the assessment, §3.8).
    pub async fn health(&self) -> Result<HealthReport, Error> {
        self.with_retries(
            Op::Health,
            self.cfg.query_timeout,
            Idempotency::Idempotent,
            |_| self.health_once(),
        )
        .await
    }

    async fn with_retries<T, F, Fut>(
        &self,
        op: Op,
        budget: Duration,
        idempotency: Idempotency,
        mut attempt: F,
    ) -> Result<T, Error>
    where
        F: FnMut(Duration) -> Fut,
        Fut: Future<Output = Result<T, Error>>,
    {
        let label = op_label(op);
        let deadline = Instant::now() + budget;
        let mut retries = 0u32;
        // The first attempt whose outcome is unknown: once a write may have been applied, no
        // later failure can make it "not executed".
        let mut unknown_outcome: Option<String> = None;
        loop {
            let started = Instant::now();
            let remaining = deadline.saturating_duration_since(started);
            let (result, timed_out) =
                match tokio::time::timeout(remaining, attempt(remaining)).await {
                    Ok(r) => (r, false),
                    Err(_) => (
                        Err(match op {
                            Op::Transaction => {
                                Error::AmbiguousWrite(format!("no response within {budget:?}"))
                            }
                            _ => Error::Timeout {
                                phase: Phase::Request,
                            },
                        }),
                        true,
                    ),
                };
            metrics::histogram!(names::REQUEST_DURATION_SECONDS, "op" => label)
                .record(started.elapsed().as_secs_f64());
            let err = match result {
                Ok(v) => {
                    metrics::counter!(names::REQUESTS_TOTAL, "op" => label, "outcome" => "ok")
                        .increment(1);
                    return Ok(v);
                }
                Err(e) => e,
            };
            metrics::counter!(names::REQUESTS_TOTAL, "op" => label, "outcome" => "error")
                .increment(1);
            metrics::counter!(names::ERRORS_TOTAL, "op" => label, "class" => err.metric_class())
                .increment(1);
            let safe_to_resend = op != Op::Transaction
                || idempotency == Idempotency::Idempotent
                || matches!(
                    err.write_disposition(),
                    WriteDisposition::NotExecuted | WriteDisposition::RolledBack
                );
            let delay = self.cfg.retry.backoff(retries);
            let out_of_attempts = retries + 1 >= self.cfg.retry.max_attempts;
            let out_of_time = Instant::now() + delay >= deadline;
            if op == Op::Transaction
                && unknown_outcome.is_none()
                && err.write_disposition() == WriteDisposition::Unknown
            {
                unknown_outcome = Some(err.to_string());
            }
            if timed_out || !err.is_transient() || !safe_to_resend || out_of_attempts || out_of_time
            {
                if !timed_out && err.is_transient() {
                    tracing::debug!(op = label, error = %err, "corrosion request failed; not retrying");
                }
                return Err(match unknown_outcome {
                    Some(first) if err.write_disposition() != WriteDisposition::Unknown => {
                        Error::AmbiguousWrite(format!(
                            "an earlier attempt may have been applied ({first}); the last attempt failed: {err}"
                        ))
                    }
                    _ => err,
                });
            }
            metrics::counter!(names::RETRIES_TOTAL, "op" => label).increment(1);
            tokio::time::sleep(delay).await;
            retries += 1;
        }
    }

    fn timeout_param(budget: Duration) -> String {
        budget.as_secs().max(1).to_string()
    }

    fn send_error(e: &reqwest::Error, op: Op) -> Error {
        if e.is_connect() {
            Error::Unavailable(UnavailableReason::Unreachable)
        } else if op == Op::Transaction {
            Error::AmbiguousWrite(format!("connection failed after the request was sent: {e}"))
        } else {
            Error::Transport(e.to_string())
        }
    }

    async fn error_body(resp: reqwest::Response) -> Vec<u8> {
        let mut out = Vec::new();
        let mut stream = resp.bytes_stream();
        while let Some(Ok(chunk)) = stream.next().await {
            let take = chunk.len().min(MAX_ERROR_BODY.saturating_sub(out.len()));
            out.extend_from_slice(&chunk[..take]);
            if out.len() >= MAX_ERROR_BODY {
                break;
            }
        }
        out
    }

    async fn query_once(&self, stmt: &Statement, budget: Duration) -> Result<QueryResult, Error> {
        let url = self.url("v1/queries", &[("timeout", Self::timeout_param(budget))])?;
        let resp = self
            .request(reqwest::Method::POST, url)
            .json(stmt)
            .send()
            .await
            .map_err(|e| Self::send_error(&e, Op::Query))?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(classify_response(
                status,
                &Self::error_body(resp).await,
                Op::Query,
            ));
        }
        let mut decoder = NdjsonDecoder::new(self.cfg.max_line_bytes);
        let mut columns: Option<Arc<[String]>> = None;
        let mut rows = Vec::new();
        let mut stream = resp.bytes_stream();
        let mut handle = |line: &[u8]| -> Result<bool, Error> {
            match parse_event(line)? {
                QueryEvent::Columns(c) => columns = Some(c.into()),
                QueryEvent::Row(_, values) => {
                    let cols = columns
                        .clone()
                        .ok_or_else(|| Error::Protocol("row before columns".into()))?;
                    rows.push(Row::new(cols, values));
                }
                QueryEvent::Eoq { .. } => return Ok(true),
                QueryEvent::Error(message) => return Err(classify_sqlite_message(&message)),
                QueryEvent::Change(..) => {
                    return Err(Error::Protocol("unexpected change event in a query".into()));
                }
            }
            Ok(false)
        };
        let mut done = false;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| Error::Transport(e.to_string()))?;
            for line in decoder.push(&chunk)? {
                if handle(&line)? {
                    done = true;
                    break;
                }
            }
            if done {
                break;
            }
        }
        if !done && let Some(line) = decoder.finish()? {
            done = handle(&line)?;
        }
        if !done {
            return Err(Error::Protocol(
                "query stream ended before end-of-query".into(),
            ));
        }
        let columns = columns.map(|c| c.to_vec()).unwrap_or_default();
        Ok(QueryResult { columns, rows })
    }

    async fn tx_once(&self, stmts: &[Statement], budget: Duration) -> Result<TxOutcome, Error> {
        let url = self.url(
            "v1/transactions",
            &[("timeout", Self::timeout_param(budget))],
        )?;
        let resp = self
            .request(reqwest::Method::POST, url)
            .json(stmts)
            .send()
            .await
            .map_err(|e| Self::send_error(&e, Op::Transaction))?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(classify_response(
                status,
                &Self::error_body(resp).await,
                Op::Transaction,
            ));
        }
        // 200 means committed locally; a lost or garbled body leaves the outcome known to
        // Corrosion but unknown to us.
        let body = resp
            .bytes()
            .await
            .map_err(|e| Error::AmbiguousWrite(format!("reading response: {e}")))?;
        let parsed: ExecResponse = serde_json::from_slice(&body)
            .map_err(|e| Error::AmbiguousWrite(format!("unreadable transaction response: {e}")))?;
        let mut results = Vec::with_capacity(parsed.results.len());
        for r in parsed.results {
            match r {
                ExecResultWire::Execute {
                    rows_affected,
                    time,
                } => results.push(ExecResult {
                    rows_affected,
                    time_secs: time,
                }),
                ExecResultWire::Error { error } => return Err(classify_sqlite_message(&error)),
            }
        }
        Ok(TxOutcome {
            results,
            version: parsed.version,
            actor_id: parsed.actor_id,
        })
    }

    async fn health_once(&self) -> Result<HealthReport, Error> {
        let url = self.url("v1/health", &[("failure_status", "200".to_string())])?;
        let resp = self
            .request(reqwest::Method::GET, url)
            .send()
            .await
            .map_err(|e| Self::send_error(&e, Op::Health))?;
        let status = resp.status().as_u16();
        let down = HealthReport {
            db_ok: false,
            gaps: None,
            members: None,
            p99_lag_secs: None,
            queue_size: None,
        };
        match status {
            200 => {
                let body = resp
                    .bytes()
                    .await
                    .map_err(|e| Error::Transport(e.to_string()))?;
                match serde_json::from_slice::<HealthWire>(&body)
                    .map_err(|e| Error::Serialization(e.to_string()))?
                {
                    HealthWire::Response(r) => Ok(HealthReport {
                        db_ok: true,
                        gaps: Some(r.gaps),
                        members: Some(r.members),
                        p99_lag_secs: Some(r.p99_lag),
                        queue_size: Some(r.queue_size),
                    }),
                    HealthWire::Error(_) => Ok(HealthReport {
                        db_ok: true,
                        ..down
                    }),
                }
            }
            500 => Ok(down),
            _ => Err(classify_response(
                status,
                &Self::error_body(resp).await,
                Op::Health,
            )),
        }
    }
}
