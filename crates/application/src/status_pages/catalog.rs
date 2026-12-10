//! The status catalog (design D8): this node's parsed live pages, their claims, and the live
//! announcements, held in memory for the board and the public listener.
//!
//! Every [`CATALOG_POLL`] it reads a cheap probe per document type, `config_doc_counts` (the
//! identity and event rows of the type: both tables are insert-only, so any new row moves a
//! count), and reloads the heads of a type only when its counts moved, every
//! [`CATALOG_RELOAD_MS`] regardless, and at once after a local write pokes it. A reload reads
//! the heads (`config_doc_heads`): one row per document however long its history, but the
//! SQL's deletion check scans each document's events (O(events) per document), which is why
//! reloads are kept to count changes, pokes and the five-minute reload rather than every poll.
//! The head is the only way pages and announcements are read, so an unparsable head is
//! skipped, and counted, on every node alike.

use crate::config_docs::{ConfigDocs, LiveDoc};
use crate::errors::{AppError, read_error};
use crate::ports::{Clock, UuidV7Ids};
use meshuptime_domain::config_doc::DocType;
use meshuptime_domain::ids::{ConfigDocEventId, ConfigDocId};
use meshuptime_domain::status::{AnnouncementSpec, Claims, StatusPageSpec};
use meshuptime_observability::names::ALERTING_ERRORS_TOTAL;
use meshuptime_storage::{AlertingState, DocCounts};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;
use tokio::sync::{Mutex, Notify, watch};
use tokio_util::sync::CancellationToken;

/// How often the catalog reads its probe.
pub const CATALOG_POLL: Duration = Duration::from_secs(5);
/// A refresh at least this long after the last full reload reloads both types.
pub const CATALOG_RELOAD_MS: i64 = 5 * 60 * 1000;

/// The live pages and who owns each slug and domain among them.
#[derive(Debug, Default)]
pub struct CatalogPages {
    /// Every live page (drafts included), by id.
    pub live: Vec<LiveDoc<StatusPageSpec>>,
    /// Over every live page.
    pub claims: Claims,
}

impl CatalogPages {
    pub fn get(&self, id: ConfigDocId) -> Option<&LiveDoc<StatusPageSpec>> {
        self.live
            .binary_search_by_key(&id, |d| d.identity.doc_id)
            .ok()
            .map(|i| &self.live[i])
    }
}

#[derive(Default)]
struct Held {
    announcement_counts: Option<DocCounts>,
    pages: Arc<CatalogPages>,
    announcements: Arc<Vec<LiveDoc<AnnouncementSpec>>>,
}

/// What the last good refresh saw.
#[derive(Default)]
struct Probe {
    pages: Option<DocCounts>,
    announcements: Option<DocCounts>,
    last_full_ms: Option<i64>,
}

pub struct StatusCatalog {
    store: Arc<dyn AlertingState>,
    pages: ConfigDocs<StatusPageSpec>,
    announcements: ConfigDocs<AnnouncementSpec>,
    clock: Arc<dyn Clock>,
    held: RwLock<Held>,
    /// One refresh at a time.
    probe: Mutex<Probe>,
    generation: watch::Sender<u64>,
    poked: AtomicBool,
    wake: Notify,
    loaded: AtomicBool,
}

/// The versions a set of documents is at: equal keys, equal documents.
fn versions<S>(docs: &[LiveDoc<S>]) -> Vec<(ConfigDocId, ConfigDocEventId)> {
    docs.iter().map(|d| (d.identity.doc_id, d.etag)).collect()
}

fn by_id<S>(mut docs: Vec<LiveDoc<S>>) -> Vec<LiveDoc<S>> {
    docs.sort_by_key(|d| d.identity.doc_id);
    docs
}

impl StatusCatalog {
    pub fn new(store: Arc<dyn AlertingState>, clock: Arc<dyn Clock>) -> StatusCatalog {
        // The catalog only reads: the id generator is never asked for an id.
        StatusCatalog {
            pages: ConfigDocs::new(store.clone(), clock.clone(), Arc::new(UuidV7Ids)),
            announcements: ConfigDocs::new(store.clone(), clock.clone(), Arc::new(UuidV7Ids)),
            store,
            clock,
            held: RwLock::new(Held::default()),
            probe: Mutex::new(Probe::default()),
            generation: watch::channel(0).0,
            poked: AtomicBool::new(false),
            wake: Notify::new(),
            loaded: AtomicBool::new(false),
        }
    }

    fn held(&self) -> std::sync::RwLockReadGuard<'_, Held> {
        // A poisoned lock still holds whole values: every write replaces them at once.
        self.held.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Every live page, and the claims over them.
    pub fn pages(&self) -> Arc<CatalogPages> {
        self.held().pages.clone()
    }

    /// Every live announcement, by id.
    pub fn announcements(&self) -> Arc<Vec<LiveDoc<AnnouncementSpec>>> {
        self.held().announcements.clone()
    }

    /// Last fully read count probe; shared with the notification materializer.
    pub fn announcement_counts(&self) -> Option<DocCounts> {
        self.held().announcement_counts
    }

    /// A number bumped whenever what the catalog holds changes, and at its first load.
    pub fn generation(&self) -> watch::Receiver<u64> {
        self.generation.subscribe()
    }

    /// True once both types have been read.
    pub fn is_loaded(&self) -> bool {
        self.loaded.load(Ordering::Acquire)
    }

    /// A local write happened: reload both types at once, whatever the probe says.
    pub fn poke(&self) {
        self.poked.store(true, Ordering::Release);
        self.wake.notify_one();
    }

    /// Reads the probe and reloads what it (or the five-minute reload, or a poke) asks for.
    /// True when what the catalog holds changed. On an error everything held stays (a poke
    /// too), and the next refresh tries again.
    pub async fn refresh(&self) -> Result<bool, AppError> {
        let mut probe = self.probe.lock().await;
        let forced = self.poked.swap(false, Ordering::AcqRel);
        let result = self.reload(&mut probe, forced).await;
        if result.is_err() && forced {
            self.poked.store(true, Ordering::Release);
        }
        result
    }

    async fn reload(&self, probe: &mut Probe, forced: bool) -> Result<bool, AppError> {
        let now = self.clock.now().0;
        let full = forced
            || probe
                .last_full_ms
                .is_none_or(|at| now - at >= CATALOG_RELOAD_MS);
        // Counts first: a row landing after them is in the heads read next, or moves the next
        // probe; it is never missed.
        let page_counts = self.counts(DocType::StatusPage).await?;
        let announcement_counts = self.counts(DocType::Announcement).await?;
        let pages = if full || probe.pages != Some(page_counts) {
            Some(by_id(self.pages.live().await?))
        } else {
            None
        };
        let announcements = if full || probe.announcements != Some(announcement_counts) {
            Some(by_id(self.announcements.live().await?))
        } else {
            None
        };
        let mut changed = !self.is_loaded();
        {
            let mut held = self.held.write().unwrap_or_else(|e| e.into_inner());
            held.announcement_counts = Some(announcement_counts);
            if let Some(live) = pages {
                if versions(&live) != versions(&held.pages.live) {
                    let claims = Claims::compute(
                        &live
                            .iter()
                            .map(|d| (d.identity.clone(), d.spec.clone()))
                            .collect::<Vec<_>>(),
                    );
                    held.pages = Arc::new(CatalogPages { live, claims });
                    changed = true;
                }
                probe.pages = Some(page_counts);
            }
            if let Some(live) = announcements {
                if versions(&live) != versions(&held.announcements) {
                    held.announcements = Arc::new(live);
                    changed = true;
                }
                probe.announcements = Some(announcement_counts);
            }
        }
        if full {
            probe.last_full_ms = Some(now);
        }
        self.loaded.store(true, Ordering::Release);
        if changed {
            self.generation.send_modify(|g| *g += 1);
        }
        Ok(changed)
    }

    async fn counts(&self, doc_type: DocType) -> Result<DocCounts, AppError> {
        self.store
            .config_doc_counts(doc_type)
            .await
            .map_err(read_error)
    }

    /// Refreshes every `every`, and at once when poked, until `cancel` fires; failures are
    /// logged and counted, and the previous catalog is served meanwhile.
    pub async fn run(self: Arc<Self>, every: Duration, cancel: CancellationToken) {
        let mut tick = tokio::time::interval(every);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = tick.tick() => {}
                () = self.wake.notified() => {}
            }
            if let Err(e) = self.refresh().await {
                metrics::counter!(ALERTING_ERRORS_TOTAL, "task" => "status_catalog").increment(1);
                tracing::warn!(error = %e, "refreshing the status catalog failed; retrying");
            }
        }
    }
}
