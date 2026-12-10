//! Rendered pages, kept per (page, base, summary ETag, theme version) in an LRU bounded by bytes
//! (design D13: at most 32 MiB). A summary that changes gets a new ETag, so its old renders are
//! never served again and age out. A render that failed is kept too, so a page the theme cannot
//! render costs one render (logged and counted once) until its snapshot changes.

use axum::{
    body::Body,
    extract::Request,
    http::{StatusCode, header},
    middleware::Next,
    response::Response,
};
use bytes::Bytes;
use bytes::BytesMut;
use futures::StreamExt;
use meshuptime_domain::ids::ConfigDocId;
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, RandomState};
use std::sync::{Arc, Mutex};

/// The default bound: 32 MiB.
pub const RENDER_CACHE_BYTES: usize = 32 * 1024 * 1024;
/// What an entry costs beyond its strings and body (the maps' bookkeeping, roughly).
const ENTRY_OVERHEAD: usize = 128;

/// What a render depends on.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CacheKey {
    pub page: ConfigDocId,
    /// The page's base path (`""` on its domain, `/{slug}` on a default host).
    pub base: String,
    /// The summary's weak ETag.
    pub summary_etag: String,
    pub theme: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    Render(CacheKey),
    Encoded { etag: String, encoding: String },
}

/// A rendered page and its weak ETag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendered {
    pub body: Bytes,
    pub etag: String,
}

/// What the cache holds for a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CachedRender {
    Page(Arc<Rendered>),
    /// The theme could not render it (already logged and counted).
    Failed,
}

fn cost(key: &Key, value: &CachedRender) -> usize {
    let value = match value {
        CachedRender::Page(page) => page.body.len() + page.etag.len(),
        CachedRender::Failed => 0,
    };
    let key = match key {
        Key::Render(k) => k.base.len() + k.summary_etag.len() + k.theme.len(),
        Key::Encoded { etag, encoding } => etag.len() + encoding.len(),
    };
    key + value + ENTRY_OVERHEAD
}

#[derive(Default)]
struct Inner {
    entries: HashMap<Key, (CachedRender, u64)>,
    /// Entries by last use, oldest first.
    order: BTreeMap<u64, Key>,
    bytes: usize,
    clock: u64,
}

impl Inner {
    fn touch(&mut self, key: &Key) -> Option<CachedRender> {
        self.clock += 1;
        let clock = self.clock;
        let (value, used) = self.entries.get_mut(key)?;
        let value = value.clone();
        let before = std::mem::replace(used, clock);
        self.order.remove(&before);
        self.order.insert(clock, key.clone());
        Some(value)
    }

    fn remove(&mut self, key: &Key) {
        if let Some((value, used)) = self.entries.remove(key) {
            self.order.remove(&used);
            self.bytes -= cost(key, &value);
        }
    }
}

/// A least-recently-used cache of rendered pages, bounded by bytes.
pub struct RenderCache {
    max_bytes: usize,
    inner: Mutex<Inner>,
    stripes: [Mutex<()>; 64],
    hash: RandomState,
    capture: Arc<tokio::sync::Semaphore>,
}

impl RenderCache {
    pub fn new(max_bytes: usize) -> RenderCache {
        RenderCache {
            max_bytes,
            inner: Mutex::new(Inner::default()),
            stripes: std::array::from_fn(|_| Mutex::new(())),
            hash: RandomState::new(),
            capture: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A poisoned lock still holds consistent entries: each change completes under it.
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The render of `key`, if kept; it becomes the most recently used.
    pub fn get(&self, key: &CacheKey) -> Option<CachedRender> {
        self.lock().touch(&Key::Render(key.clone()))
    }

    /// Coalesce concurrent first renders (including failures) without holding the LRU lock.
    pub(crate) fn rendering(&self, key: &CacheKey) -> std::sync::MutexGuard<'_, ()> {
        self.stripes[(self.hash.hash_one(key) % 64) as usize]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Keeps the page `value` under `key` (see [`RenderCache::keep`]).
    pub fn insert(&self, key: CacheKey, value: Arc<Rendered>) {
        self.keep(Key::Render(key), CachedRender::Page(value));
    }

    /// Keeps the failure to render `key` until the key is evicted (its snapshot changes).
    pub fn insert_failure(&self, key: CacheKey) {
        self.keep(Key::Render(key), CachedRender::Failed);
    }

    /// Keeps `value` under `key`, evicting the least recently used entries until it fits. A
    /// value larger than the whole cache is not kept.
    fn keep(&self, key: Key, value: CachedRender) {
        let size = cost(&key, &value);
        if size > self.max_bytes {
            return;
        }
        let mut inner = self.lock();
        inner.remove(&key);
        while inner.bytes + size > self.max_bytes {
            let Some((_, oldest)) = inner.order.pop_first() else {
                break;
            };
            if let Some((value, _)) = inner.entries.remove(&oldest) {
                inner.bytes -= cost(&oldest, &value);
            }
        }
        inner.clock += 1;
        let clock = inner.clock;
        inner.order.insert(clock, key.clone());
        inner.bytes += size;
        inner.entries.insert(key, (value, clock));
    }

    /// The bytes the cache accounts for (at most its bound).
    pub fn bytes(&self) -> usize {
        self.lock().bytes
    }

    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }
}

/// Runs immediately outside tower's compressor. It negotiates the encoding and sets the
/// headers before the body is polled; a hit therefore performs no compression. Misses
/// stream normally, and only a complete representation may enter the shared byte budget.
pub(crate) async fn encoded(
    axum::extract::State(cache): axum::extract::State<Arc<RenderCache>>,
    req: Request,
    next: Next,
) -> Response {
    let res = next.run(req).await;
    let h = res.headers();
    if res.status() != StatusCode::OK {
        return res;
    }
    let (Some(tag), Some(enc)) = (
        h.get(header::ETAG).and_then(|v| v.to_str().ok()),
        h.get(header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok()),
    ) else {
        return res;
    };
    let key = Key::Encoded {
        etag: tag.into(),
        encoding: enc.into(),
    };
    let (parts, body) = res.into_parts();
    if let Some(CachedRender::Page(hit)) = cache.lock().touch(&key) {
        return Response::from_parts(parts, Body::from(hit.body.clone()));
    }
    // One incomplete cache fill per node. A slow client or simultaneous misses cannot
    // accumulate an extra byte budget per connection; other clients keep streaming.
    let Ok(permit) = cache.capture.clone().try_acquire_owned() else {
        return Response::from_parts(parts, body);
    };
    let mut saved = Some(BytesMut::new());
    let mut body = body.into_data_stream();
    let stream = futures::stream::poll_fn(move |cx| {
        let _held = &permit;
        let polled = body.poll_next_unpin(cx);
        use std::task::Poll::Ready;
        match &polled {
            Ready(Some(Ok(chunk))) => {
                if let Some(buf) = &mut saved {
                    if buf.len().saturating_add(chunk.len()) <= cache.max_bytes {
                        buf.extend_from_slice(chunk);
                    } else {
                        saved = None;
                    }
                }
            }
            Ready(None) => {
                if let Some(buf) = saved.take() {
                    cache.keep(
                        key.clone(),
                        CachedRender::Page(Arc::new(Rendered {
                            body: buf.freeze(),
                            etag: String::new(),
                        })),
                    );
                }
            }
            Ready(Some(Err(_))) => saved = None,
            _ => {}
        }
        polled
    });
    Response::from_parts(parts, Body::from_stream(stream))
}
