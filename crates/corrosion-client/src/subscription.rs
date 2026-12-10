//! Query subscriptions with resume and resynchronization.
//!
//! Corrosion v1.0.0 facts this relies on (docs/architecture/corrosion-assessment.md §3.6):
//! a lagging client's stream simply ends (no error event); `GET …?from=N` resumes after
//! change N; Corrosion keeps only ~500 changes, so an old `from` yields a "min change id"
//! error; a subscription unused for 10 minutes disappears (404). Subscriptions are hints, not
//! a durable log: every (re)snapshot starts with [`SubscriptionEvent::Reset`].

use crate::metrics::names;
use crate::wire::{ChangeKind, QueryEvent, parse_event};
use crate::{
    CorrosionClient, Error, GuardError, NdjsonDecoder, Op, SqlValue, Statement, StatementKind,
    classify_response,
};
use futures::{Stream, StreamExt};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct SubscribeOptions {
    /// Events buffered for the consumer; a full buffer stops reading from Corrosion.
    pub buffer: usize,
    /// Consecutive failed reconnects before giving up with [`SubscriptionEvent::Failed`].
    pub max_reconnect_attempts: u32,
    pub cancel: CancellationToken,
}

impl Default for SubscribeOptions {
    fn default() -> Self {
        SubscribeOptions {
            buffer: 1024,
            max_reconnect_attempts: 10,
            cancel: CancellationToken::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SubscriptionEvent {
    /// A fresh snapshot begins: discard everything received so far.
    Reset { columns: Vec<String> },
    /// One row of the snapshot.
    Row { rowid: u64, values: Vec<SqlValue> },
    /// The snapshot is complete; changes follow.
    Ready { change_id: u64 },
    Change {
        kind: ChangeKind,
        rowid: u64,
        values: Vec<SqlValue>,
        change_id: u64,
    },
    /// The connection dropped; reconnecting (informational).
    Reconnecting { attempt: u32, reason: String },
    /// Terminal: the stream ends after this event.
    Failed(Error),
}

/// A live subscription. Dropping it stops the background task.
pub struct Subscription {
    rx: mpsc::Receiver<SubscriptionEvent>,
    query_id: Arc<Mutex<Option<Uuid>>>,
    cancel: CancellationToken,
}

impl Subscription {
    /// Corrosion's id for the subscription, once known.
    pub fn query_id(&self) -> Option<Uuid> {
        self.query_id.lock().ok().and_then(|g| *g)
    }
}

impl Stream for Subscription {
    type Item = SubscriptionEvent;

    fn poll_next(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<SubscriptionEvent>> {
        self.rx.poll_recv(cx)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl CorrosionClient {
    /// Subscribe to a read query. Must be called within a Tokio runtime. Connection and SQL
    /// errors arrive as [`SubscriptionEvent::Failed`].
    pub fn subscribe(
        &self,
        stmt: Statement,
        opts: SubscribeOptions,
    ) -> Result<Subscription, Error> {
        match stmt.kind() {
            Ok(StatementKind::Read) => {}
            Ok(StatementKind::Write) => return Err(Error::Guard(GuardError::WriteInQuery)),
            Err(g) => return Err(Error::Guard(g)),
        }
        let (tx, rx) = mpsc::channel(opts.buffer.max(1));
        let cancel = opts.cancel.child_token();
        let query_id = Arc::new(Mutex::new(None));
        let task = Task {
            client: self.clone(),
            stmt,
            tx,
            cancel: cancel.clone(),
            shared_query_id: query_id.clone(),
            max_attempts: opts.max_reconnect_attempts,
            query_id: None,
            last: None,
            force_full: false,
            attempt: 0,
        };
        tokio::spawn(task.run());
        Ok(Subscription {
            rx,
            query_id,
            cancel,
        })
    }
}

enum Mode {
    Post,
    Full,
    Resume(u64),
}

enum Outcome {
    /// Reconnect; `resync` forces a full snapshot.
    Reconnect {
        reason: String,
        resync: bool,
    },
    NotFound,
    Fatal(Error),
    Stop,
}

struct Task {
    client: CorrosionClient,
    stmt: Statement,
    tx: mpsc::Sender<SubscriptionEvent>,
    cancel: CancellationToken,
    shared_query_id: Arc<Mutex<Option<Uuid>>>,
    max_attempts: u32,
    query_id: Option<Uuid>,
    last: Option<u64>,
    force_full: bool,
    attempt: u32,
}

impl Task {
    async fn run(mut self) {
        loop {
            let mode = match (self.query_id, self.last, self.force_full) {
                (None, _, _) => Mode::Post,
                (Some(_), Some(last), false) if last > 0 => Mode::Resume(last),
                _ => Mode::Full,
            };
            let (reason, kind) = match self.connect_and_stream(mode).await {
                Outcome::Stop => return,
                Outcome::Fatal(e) => {
                    let _ = self.tx.send(SubscriptionEvent::Failed(e)).await;
                    return;
                }
                Outcome::NotFound => {
                    self.query_id = None;
                    self.last = None;
                    self.force_full = false;
                    (
                        "subscription not found on the server; resubscribing".to_string(),
                        "resync",
                    )
                }
                Outcome::Reconnect { reason, resync } => {
                    if resync {
                        self.force_full = true;
                    }
                    (reason, if resync { "resync" } else { "resume" })
                }
            };
            self.attempt += 1;
            if self.attempt > self.max_attempts {
                let message = format!(
                    "gave up after {} reconnect attempts: {reason}",
                    self.max_attempts
                );
                let _ = self
                    .tx
                    .send(SubscriptionEvent::Failed(Error::Subscription {
                        resync_required: true,
                        message,
                    }))
                    .await;
                return;
            }
            metrics::counter!(names::SUBSCRIPTION_RECONNECTS_TOTAL, "kind" => kind).increment(1);
            if !self
                .emit(SubscriptionEvent::Reconnecting {
                    attempt: self.attempt,
                    reason,
                })
                .await
            {
                return;
            }
            let delay = self.client.config().retry.backoff(self.attempt - 1);
            tokio::select! {
                () = self.cancel.cancelled() => return,
                () = tokio::time::sleep(delay) => {}
            }
        }
    }

    /// Send an event; false when the consumer is gone or the task is cancelled.
    async fn emit(&self, event: SubscriptionEvent) -> bool {
        tokio::select! {
            () = self.cancel.cancelled() => false,
            sent = self.tx.send(event) => sent.is_ok(),
        }
    }

    fn set_query_id(&mut self, id: Uuid) {
        self.query_id = Some(id);
        if let Ok(mut g) = self.shared_query_id.lock() {
            *g = Some(id);
        }
    }

    async fn connect_and_stream(&mut self, mode: Mode) -> Outcome {
        let request = match (&mode, self.query_id) {
            (Mode::Post, _) => self.client.url("v1/subscriptions", &[]).map(|u| {
                self.client
                    .request(reqwest::Method::POST, u)
                    .json(&self.stmt)
            }),
            (Mode::Full, Some(id)) => self
                .client
                .url(&format!("v1/subscriptions/{id}"), &[])
                .map(|u| self.client.request(reqwest::Method::GET, u)),
            (Mode::Resume(from), Some(id)) => self
                .client
                .url(
                    &format!("v1/subscriptions/{id}"),
                    &[("from", from.to_string())],
                )
                .map(|u| self.client.request(reqwest::Method::GET, u)),
            (_, None) => return Outcome::NotFound,
        };
        let request = match request {
            Ok(r) => r,
            Err(e) => return Outcome::Fatal(e),
        };
        let response = tokio::select! {
            () = self.cancel.cancelled() => return Outcome::Stop,
            r = request.send() => r,
        };
        let response = match response {
            Ok(r) => r,
            Err(e) => {
                return Outcome::Reconnect {
                    reason: format!("connect: {e}"),
                    resync: false,
                };
            }
        };
        let status = response.status().as_u16();
        if status != 200 {
            let body = response.bytes().await.unwrap_or_default();
            return match classify_response(status, &body, Op::Subscribe) {
                Error::Subscription {
                    resync_required: true,
                    ..
                } => Outcome::NotFound,
                e if e.is_transient() => Outcome::Reconnect {
                    reason: e.to_string(),
                    resync: false,
                },
                e => Outcome::Fatal(e),
            };
        }
        if matches!(mode, Mode::Post) {
            let id = response
                .headers()
                .get("corro-query-id")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| Uuid::parse_str(v).ok());
            match id {
                Some(id) => self.set_query_id(id),
                None => {
                    return Outcome::Fatal(Error::Protocol(
                        "subscription response without corro-query-id".into(),
                    ));
                }
            }
        }
        let max_line = self.client.config().max_line_bytes;
        let mut decoder = NdjsonDecoder::new(max_line);
        let mut body = response.bytes_stream();
        loop {
            let chunk = tokio::select! {
                () = self.cancel.cancelled() => return Outcome::Stop,
                c = body.next() => c,
            };
            let lines = match chunk {
                None => {
                    // Clean end of stream (Corrosion's signal for a lagging client): flush a
                    // final line without newline, then resume.
                    if let Ok(Some(line)) =
                        std::mem::replace(&mut decoder, NdjsonDecoder::new(max_line)).finish()
                        && let Some(outcome) = self.handle_line(&line).await
                    {
                        return outcome;
                    }
                    return Outcome::Reconnect {
                        reason: "stream ended".into(),
                        resync: false,
                    };
                }
                Some(Err(e)) => {
                    return Outcome::Reconnect {
                        reason: format!("read: {e}"),
                        resync: false,
                    };
                }
                Some(Ok(bytes)) => match decoder.push(&bytes) {
                    Ok(lines) => lines,
                    Err(e) => {
                        return Outcome::Reconnect {
                            reason: e.to_string(),
                            resync: true,
                        };
                    }
                },
            };
            for line in lines {
                if let Some(outcome) = self.handle_line(&line).await {
                    return outcome;
                }
            }
        }
    }

    /// Process one event line; `Some` ends the connection.
    async fn handle_line(&mut self, line: &[u8]) -> Option<Outcome> {
        let event = match parse_event(line) {
            Ok(e) => e,
            Err(e) => {
                return Some(Outcome::Reconnect {
                    reason: e.to_string(),
                    resync: true,
                });
            }
        };
        let out = match event {
            QueryEvent::Columns(columns) => {
                self.force_full = false;
                self.last = None;
                SubscriptionEvent::Reset { columns }
            }
            QueryEvent::Row(rowid, values) => SubscriptionEvent::Row { rowid, values },
            QueryEvent::Eoq { change_id, .. } => {
                let change_id = change_id.unwrap_or(0);
                self.last = Some(change_id);
                self.attempt = 0;
                SubscriptionEvent::Ready { change_id }
            }
            QueryEvent::Change(kind, rowid, values, change_id) => {
                if let Some(last) = self.last
                    && change_id != last + 1
                {
                    return Some(Outcome::Reconnect {
                        reason: format!("change id gap: expected {}, got {change_id}", last + 1),
                        resync: true,
                    });
                }
                self.last = Some(change_id);
                self.attempt = 0;
                SubscriptionEvent::Change {
                    kind,
                    rowid,
                    values,
                    change_id,
                }
            }
            QueryEvent::Error(message) => {
                return Some(Outcome::Reconnect {
                    reason: message,
                    resync: true,
                });
            }
        };
        if self.emit(out).await {
            None
        } else {
            Some(Outcome::Stop)
        }
    }
}
