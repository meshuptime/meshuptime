//! Public, page-scoped SSE. A stream holds a slot only while the response body lives.
use crate::routes::Refusal;
use axum::body::{Body, Bytes};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use futures::stream;
use meshuptime_observability::names::{PUBLIC_LIVE_REFUSED_TOTAL, PUBLIC_LIVE_STREAMS};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveSettings {
    pub enabled: bool,
    pub max_streams: usize,
    pub per_address: usize,
    pub lifetime: Duration,
    pub keepalive: Duration,
}
impl Default for LiveSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            max_streams: 2000,
            per_address: 20,
            lifetime: Duration::from_secs(1800),
            keepalive: Duration::from_secs(25),
        }
    }
}
#[derive(Default)]
struct Held {
    total: usize,
    by_address: HashMap<String, usize>,
}
struct Slot {
    counts: Arc<Mutex<Held>>,
    key: String,
}
impl Drop for Slot {
    fn drop(&mut self) {
        let mut c = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        c.total -= 1;
        if let Some(n) = c.by_address.get_mut(&self.key) {
            *n -= 1;
            if *n == 0 {
                c.by_address.remove(&self.key);
            }
        }
        metrics::gauge!(PUBLIC_LIVE_STREAMS).decrement(1.0);
    }
}
pub(crate) struct Streams {
    settings: LiveSettings,
    counts: Arc<Mutex<Held>>,
    shutdown: CancellationToken,
}
impl Streams {
    pub(crate) fn new(settings: LiveSettings, shutdown: CancellationToken) -> Self {
        Self {
            settings,
            counts: Default::default(),
            shutdown,
        }
    }
    fn acquire(&self, key: String) -> Option<Slot> {
        let mut c = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if c.total >= self.settings.max_streams
            || c.by_address.get(&key).copied().unwrap_or(0) >= self.settings.per_address
        {
            metrics::counter!(PUBLIC_LIVE_REFUSED_TOTAL).increment(1);
            return None;
        }
        c.total += 1;
        *c.by_address.entry(key.clone()).or_default() += 1;
        metrics::gauge!(PUBLIC_LIVE_STREAMS).increment(1.0);
        Some(Slot {
            counts: self.counts.clone(),
            key,
        })
    }
    pub(crate) fn serve(&self, watch: watch::Receiver<String>, key: String) -> Response {
        let Some(slot) = self.acquire(key) else {
            return Refusal::TooManyStreams.into_response();
        };
        let deadline = Instant::now() + self.settings.lifetime;
        let mut heartbeat = tokio::time::interval_at(
            Instant::now() + self.settings.keepalive,
            self.settings.keepalive,
        );
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let shutdown = self.shutdown.clone();
        let frames = stream::unfold(Some((watch, heartbeat, slot, true)), move |state| {
            let shutdown = shutdown.clone();
            async move {
                let (mut watch, mut heartbeat, slot, first) = state?;
                let status = |digest: &str| {
                    format!("event: status\ndata: {{\"status_etag\":\"{digest}\"}}\n\n")
                };
                let frame = if first {
                    let retry = rand::random_range(10_000..=20_000);
                    Bytes::from(format!(
                        "retry: {retry}\n{}",
                        status(&watch.borrow_and_update())
                    ))
                } else {
                    let change = tokio::select! {
                        biased;
                        () = shutdown.cancelled() => None,
                        () = tokio::time::sleep_until(deadline) => None,
                        result = watch.changed() => result.ok().map(|()| Bytes::from(status(&watch.borrow_and_update()))),
                        _ = heartbeat.tick() => Some(Bytes::from_static(b": keep-alive\n\n")),
                    };
                    match change {
                        Some(frame) => frame,
                        None => {
                            return Some((
                                Ok::<_, Infallible>(Bytes::from_static(
                                    b"event: end\ndata: {}\n\n",
                                )),
                                None,
                            ));
                        }
                    }
                };
                Some((Ok(frame), Some((watch, heartbeat, slot, false))))
            }
        });
        let mut resp = Response::new(Body::from_stream(frames));
        let h = resp.headers_mut();
        h.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        h.insert("x-accel-buffering", HeaderValue::from_static("no"));
        resp
    }
}
