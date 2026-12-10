//! The announcement service (design D5): announcements are config documents of type
//! `announcement` over the generic core, with every state, filter, count and label the console
//! shows computed here. Pages are read, never written, through their own type.
//!
//! `notified_at` (design D6) is derived from a document's events, never from delivery: the
//! clock of its publication ([`publication`]). A read pays for it with the events of what it
//! returns: one read of one document's events for `get` and for a write's answer, and one
//! batched read of every listed document's events per page of a list (at most `limit`
//! documents, each with its whole history, so a page of often-edited announcements reads
//! more). A write's answer is computed from the events this node held just before it plus
//! the event it wrote: a concurrent write it did not see yet shows on the next read.

use crate::config_docs::{ConfigDocs, DocSpec, LiveDoc};
use crate::errors::read_error;
use crate::ports::{Clock, IdGenerator};
use crate::status_pages::catalog::StatusCatalog;
use crate::{AppError, RequestContext};
use meshuptime_domain::config_doc::{ConfigDocEvent, ConfigDocIdentity, DocChange, DocType};
use meshuptime_domain::ids::{ConfigDocEventId, ConfigDocId};
use meshuptime_domain::monitor::{Author, SpecViolations, Violation};
use meshuptime_domain::notify::publication;
use meshuptime_domain::status::{
    AnnouncementSpec, AnnouncementState, MAX_ANNOUNCEMENTS, PageSelector, StatusPageSpec,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::AlertingState;
use std::collections::HashMap;
use std::sync::Arc;

/// How often an expiry without `If-Match` reads again after losing a race.
const EXPIRE_RETRIES: usize = 3;
const NOT_LIVE: &str = "announcement-not-live";
const OTHER_ORDER: &str = "the cursor belongs to another order; restart the listing";
const UNKNOWN_PAGE: &str = "unknown status page";
const PAGE_MISSING_MESSAGE: &str =
    "this status page was deleted or is unknown on this node; the announcement shows nowhere on it";

impl DocSpec for AnnouncementSpec {
    const DOC_TYPE: DocType = DocType::Announcement;

    fn canonical_json(&self) -> Result<String, SpecViolations> {
        AnnouncementSpec::canonical_json(self)
    }

    fn parse_canonical(json: &str) -> Result<Self, String> {
        AnnouncementSpec::parse_canonical(json)
    }
}

/// What is wrong with an announcement that does not stop it being served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnouncementProblemCode {
    /// A listed page is deleted, or unknown on this node.
    PageMissing,
}

impl AnnouncementProblemCode {
    pub const fn as_str(&self) -> &'static str {
        match self {
            AnnouncementProblemCode::PageMissing => "page-missing",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnouncementProblem {
    pub code: AnnouncementProblemCode,
    /// `pages.N`.
    pub path: String,
    pub message: &'static str,
}

/// A listed page as the console labels it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageLabel {
    pub id: ConfigDocId,
    pub slug: String,
    pub title: String,
}

/// An announcement as the admin API shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnouncementView {
    pub id: ConfigDocId,
    pub spec: AnnouncementSpec,
    /// The id of the event that set this version.
    pub etag: ConfigDocEventId,
    /// At the time of the read, on this node.
    pub state: AnnouncementState,
    pub created_at: TimestampMs,
    pub updated_at: TimestampMs,
    pub problems: Vec<AnnouncementProblem>,
    /// The listed pages that exist, in the listed order; empty for `all`. `None` when the
    /// caller may not read status pages (a label shows no more than the caller can read).
    pub page_labels: Option<Vec<PageLabel>>,
    /// The clock of the publication that notified channels, `None` when no `set` has (yet):
    /// derived from the events, the same on every node holding them.
    pub notified_at: Option<TimestampMs>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnouncementCreated {
    pub view: AnnouncementView,
    /// False for a keyed replay.
    pub created: bool,
}

/// Which announcements a listing returns; every field narrows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AnnouncementFilter {
    /// Any of these states; empty for every state.
    pub states: Vec<AnnouncementState>,
    /// Shown on this page: scoped to `all` or listing it.
    pub page: Option<ConfigDocId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnnouncementOrder {
    /// Latest created first.
    Newest,
    Oldest,
}

/// Where a listing continues: the creation time and id of the last announcement returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnnouncementPosition {
    pub created_at: TimestampMs,
    pub id: ConfigDocId,
    pub order: AnnouncementOrder,
}

/// Counts over the live announcements this node sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnnouncementsSummary {
    pub total: usize,
    pub draft: usize,
    pub scheduled: usize,
    pub active: usize,
    pub expired: usize,
    /// Live announcements an install may have.
    pub max: usize,
}

/// Live pages by id: their slug and title.
type Pages = HashMap<ConfigDocId, (String, String)>;

pub struct AnnouncementService {
    docs: ConfigDocs<AnnouncementSpec>,
    pages: ConfigDocs<StatusPageSpec>,
    /// For the events `notified_at` is derived from, read in one batch.
    store: Arc<dyn AlertingState>,
    /// Poked after every write, so status pages show the change at once.
    catalog: Arc<StatusCatalog>,
    clock: Arc<dyn Clock>,
}

/// When `events` notified: the clock of the document's publication.
fn notified_at(identity: &ConfigDocIdentity, events: &[ConfigDocEvent]) -> Option<TimestampMs> {
    publication(identity, events).map(|e| TimestampMs(e.clock.0))
}

/// The `set` event a write of `doc` (as the core returned it) just stored.
fn written(
    ctx: &RequestContext,
    doc: &LiveDoc<AnnouncementSpec>,
) -> Result<ConfigDocEvent, AppError> {
    let json = doc
        .spec
        .canonical_json()
        .map_err(|e| AppError::Internal(format!("a written announcement: {e:?}")))?;
    Ok(ConfigDocEvent {
        event_id: doc.etag,
        doc_id: doc.identity.doc_id,
        clock: doc.clock,
        change: DocChange::Set(json),
        author: Author {
            node_id: ctx.node_id,
            principal: ctx.principal.clone(),
        },
        created_at: doc.updated_at,
    })
}

fn unknown_pages(selector: &PageSelector, pages: &Pages) -> Vec<Violation> {
    match selector {
        PageSelector::All => Vec::new(),
        PageSelector::Only(ids) => ids
            .iter()
            .enumerate()
            .filter(|(_, id)| !pages.contains_key(id))
            .map(|(i, _)| Violation {
                path: format!("pages.{i}"),
                message: UNKNOWN_PAGE.into(),
            })
            .collect(),
    }
}

/// The spec with every violation at once: its own, then unknown pages. Unknown pages of a
/// valid spec are returned with it, for the caller to enforce: a create leaves them to its
/// `check`, which a keyed replay skips.
fn checked(
    spec: AnnouncementSpec,
    pages: &Pages,
) -> Result<(AnnouncementSpec, Vec<Violation>), AppError> {
    let unknown = unknown_pages(&spec.pages, pages);
    match spec.validate() {
        Ok(()) => Ok((spec, unknown)),
        Err(mut v) => {
            v.0.extend(unknown);
            Err(AppError::Validation(v))
        }
    }
}

fn view(
    doc: &LiveDoc<AnnouncementSpec>,
    now: TimestampMs,
    pages: &Pages,
    labels: bool,
    notified_at: Option<TimestampMs>,
) -> AnnouncementView {
    let listed: &[ConfigDocId] = match &doc.spec.pages {
        PageSelector::All => &[],
        PageSelector::Only(ids) => ids,
    };
    let problems = listed
        .iter()
        .enumerate()
        .filter(|(_, id)| !pages.contains_key(id))
        .map(|(i, _)| AnnouncementProblem {
            code: AnnouncementProblemCode::PageMissing,
            path: format!("pages.{i}"),
            message: PAGE_MISSING_MESSAGE,
        })
        .collect();
    let page_labels = labels.then(|| {
        listed
            .iter()
            .filter_map(|id| {
                pages.get(id).map(|(slug, title)| PageLabel {
                    id: *id,
                    slug: slug.clone(),
                    title: title.clone(),
                })
            })
            .collect()
    });
    AnnouncementView {
        id: doc.identity.doc_id,
        etag: doc.etag,
        state: doc.spec.state(now),
        created_at: doc.identity.created_at,
        updated_at: doc.updated_at,
        problems,
        page_labels,
        notified_at,
        spec: doc.spec.clone(),
    }
}

impl AnnouncementFilter {
    fn matches(&self, spec: &AnnouncementSpec, now: TimestampMs) -> bool {
        (self.states.is_empty() || self.states.contains(&spec.state(now)))
            && self.page.is_none_or(|p| spec.pages.covers(p))
    }
}

impl AnnouncementService {
    pub fn new(
        store: Arc<dyn AlertingState>,
        catalog: Arc<StatusCatalog>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> AnnouncementService {
        AnnouncementService {
            docs: ConfigDocs::new(store.clone(), clock.clone(), ids.clone()),
            pages: ConfigDocs::new(store.clone(), clock.clone(), ids),
            store,
            catalog,
            clock,
        }
    }

    /// The events of these documents (read through their type by the caller), by document:
    /// one read, whatever their number.
    async fn events_of(
        &self,
        ids: &[ConfigDocId],
    ) -> Result<HashMap<ConfigDocId, Vec<ConfigDocEvent>>, AppError> {
        let mut by_doc: HashMap<ConfigDocId, Vec<ConfigDocEvent>> = HashMap::new();
        if ids.is_empty() {
            return Ok(by_doc);
        }
        for event in self
            .store
            .config_doc_events(ids)
            .await
            .map_err(read_error)?
            .into_iter()
            .filter_map(Result::ok)
        {
            by_doc.entry(event.doc_id).or_default().push(event);
        }
        Ok(by_doc)
    }

    /// `notified_at` of one live document, from its events.
    async fn notified_at_of(
        &self,
        doc: &LiveDoc<AnnouncementSpec>,
    ) -> Result<Option<TimestampMs>, AppError> {
        let id = doc.identity.doc_id;
        let events = self.events_of(&[id]).await?.remove(&id).unwrap_or_default();
        Ok(notified_at(&doc.identity, &events))
    }

    /// Writes with `write` and answers `notified_at` from the events this node held before
    /// plus the one written, so a completed write is never reported as a failed read.
    async fn write_then_notified_at<F>(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        write: F,
    ) -> Result<(LiveDoc<AnnouncementSpec>, Option<TimestampMs>), AppError>
    where
        F: std::future::Future<Output = Result<LiveDoc<AnnouncementSpec>, AppError>>,
    {
        let mut events = self.events_of(&[id]).await?.remove(&id).unwrap_or_default();
        let doc = write.await?;
        self.catalog.poke();
        events.push(written(ctx, &doc)?);
        let at = notified_at(&doc.identity, &events);
        Ok((doc, at))
    }

    /// Every live status page, read once.
    async fn pages(&self) -> Result<Pages, AppError> {
        Ok(self
            .pages
            .live()
            .await?
            .into_iter()
            .map(|d| {
                (
                    d.identity.doc_id,
                    (d.spec.slug.to_string(), d.spec.title.clone()),
                )
            })
            .collect())
    }

    /// Creates an announcement (`Idempotency-Key` makes a retry return the one it created).
    /// `labels`: the caller may read status pages.
    pub async fn create(
        &self,
        ctx: &RequestContext,
        spec: AnnouncementSpec,
        labels: bool,
    ) -> Result<AnnouncementCreated, AppError> {
        let pages = self.pages().await?;
        let (spec, unknown) = checked(spec, &pages)?;
        let created = self
            .docs
            .create(ctx, &spec, |id, live| {
                if !unknown.is_empty() {
                    return Err(AppError::Validation(SpecViolations(unknown)));
                }
                if live.iter().filter(|d| d.identity.doc_id != id).count() >= MAX_ANNOUNCEMENTS {
                    return Err(AppError::LimitReached {
                        what: "announcements",
                        limit: MAX_ANNOUNCEMENTS,
                    });
                }
                Ok(())
            })
            .await?;
        self.catalog.poke();
        // A created document's history is the event just written (a later edit that reached
        // this node before a keyed document's first `set` shows on the next read); a replay
        // wrote nothing, so its events are read.
        let at = if created.created {
            notified_at(&created.doc.identity, &[written(ctx, &created.doc)?])
        } else {
            self.notified_at_of(&created.doc).await?
        };
        Ok(AnnouncementCreated {
            view: view(&created.doc, self.clock.now(), &pages, labels, at),
            created: created.created,
        })
    }

    pub async fn get(&self, id: ConfigDocId, labels: bool) -> Result<AnnouncementView, AppError> {
        let doc = self.docs.get(id).await?;
        let at = self.notified_at_of(&doc).await?;
        Ok(view(
            &doc,
            self.clock.now(),
            &self.pages().await?,
            labels,
            at,
        ))
    }

    /// Live announcements that match `filter`, by creation time and id in `order`, strictly
    /// after `after`. The second value is where the next page starts, `None` on the last. A
    /// position of the other order is refused.
    pub async fn list(
        &self,
        filter: &AnnouncementFilter,
        order: AnnouncementOrder,
        after: Option<AnnouncementPosition>,
        limit: usize,
        labels: bool,
    ) -> Result<(Vec<AnnouncementView>, Option<AnnouncementPosition>), AppError> {
        if after.as_ref().is_some_and(|a| a.order != order) {
            return Err(AppError::InvalidRequest(OTHER_ORDER.into()));
        }
        let now = self.clock.now();
        let pages = self.pages().await?;
        let mut rows: Vec<LiveDoc<AnnouncementSpec>> = self
            .docs
            .live()
            .await?
            .into_iter()
            .filter(|d| filter.matches(&d.spec, now))
            .collect();
        let key = |d: &LiveDoc<AnnouncementSpec>| (d.identity.created_at, d.identity.doc_id);
        rows.sort_by_key(key);
        if order == AnnouncementOrder::Newest {
            rows.reverse();
        }
        if let Some(a) = &after {
            let from = (a.created_at, a.id);
            rows.retain(|d| match order {
                AnnouncementOrder::Newest => key(d) < from,
                AnnouncementOrder::Oldest => key(d) > from,
            });
        }
        let more = rows.len() > limit;
        rows.truncate(limit);
        let next = if more {
            rows.last().map(|d| AnnouncementPosition {
                created_at: d.identity.created_at,
                id: d.identity.doc_id,
                order,
            })
        } else {
            None
        };
        // One read of the page's events, never one per row.
        let ids: Vec<ConfigDocId> = rows.iter().map(|d| d.identity.doc_id).collect();
        let events = self.events_of(&ids).await?;
        let views = rows
            .iter()
            .map(|d| {
                let of = events
                    .get(&d.identity.doc_id)
                    .map_or(&[][..], Vec::as_slice);
                view(d, now, &pages, labels, notified_at(&d.identity, of))
            })
            .collect();
        Ok((views, next))
    }

    /// Counts by state over the live announcements, or over those shown on `page`.
    pub async fn summary(
        &self,
        page: Option<ConfigDocId>,
    ) -> Result<AnnouncementsSummary, AppError> {
        let now = self.clock.now();
        let mut summary = AnnouncementsSummary {
            total: 0,
            draft: 0,
            scheduled: 0,
            active: 0,
            expired: 0,
            max: MAX_ANNOUNCEMENTS,
        };
        for doc in self.docs.live().await? {
            if page.is_some_and(|p| !doc.spec.pages.covers(p)) {
                continue;
            }
            summary.total += 1;
            match doc.spec.state(now) {
                AnnouncementState::Draft => summary.draft += 1,
                AnnouncementState::Scheduled => summary.scheduled += 1,
                AnnouncementState::Active => summary.active += 1,
                AnnouncementState::Expired => summary.expired += 1,
            }
        }
        Ok(summary)
    }

    /// Replaces the announcement; `if_match` is the ETag the caller last saw. The request's
    /// own violations (unknown pages among them) come before the target is looked at.
    pub async fn replace(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        spec: AnnouncementSpec,
        if_match: Option<ConfigDocEventId>,
        labels: bool,
    ) -> Result<AnnouncementView, AppError> {
        let pages = self.pages().await?;
        let (spec, unknown) = checked(spec, &pages)?;
        if !unknown.is_empty() {
            return Err(AppError::Validation(SpecViolations(unknown)));
        }
        let (doc, at) = self
            .write_then_notified_at(ctx, id, self.docs.replace_one(ctx, id, &spec, if_match))
            .await?;
        Ok(view(&doc, self.clock.now(), &pages, labels, at))
    }

    /// Ends a scheduled or active announcement now, by this node's clock (409
    /// `announcement-not-live` otherwise). It changes only the window, so pages deleted since
    /// do not stop it. With `if_match`, a version that is not the current one is the caller's
    /// 412. Without it, the caller asked for no version: a write that lands between the read
    /// and the write is read again, the state checked again, up to [`EXPIRE_RETRIES`] times;
    /// writers that keep winning after that make it [`AppError::Busy`], not a precondition failure.
    pub async fn expire(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        if_match: Option<ConfigDocEventId>,
        labels: bool,
    ) -> Result<AnnouncementView, AppError> {
        // Respect the target's 404/412 before reading unrelated rows. Still load its labels
        // before writing so an applied expiry never looks like a failed read.
        let mut pages = None;
        let mut retries = 0;
        loop {
            let doc = self.docs.get(id).await?;
            if let Some(expected) = if_match
                && expected != doc.etag
            {
                return Err(AppError::EtagMismatch {
                    current: doc.etag.to_string(),
                });
            }
            let now = self.clock.now();
            if !matches!(
                doc.spec.state(now),
                AnnouncementState::Scheduled | AnnouncementState::Active
            ) {
                return Err(AppError::Conflict { code: NOT_LIVE });
            }
            let ended = doc.spec.expired_at(now);
            let pages = match pages.as_ref() {
                Some(labels) => labels,
                None => pages.insert(self.pages().await?),
            };
            // Against the version just read: a write that got in between is not lost.
            match self
                .write_then_notified_at(
                    ctx,
                    id,
                    self.docs.replace_one(ctx, id, &ended, Some(doc.etag)),
                )
                .await
            {
                Ok((doc, at)) => return Ok(view(&doc, now, pages, labels, at)),
                Err(AppError::EtagMismatch { .. }) if if_match.is_none() => {
                    // No version was sent, so a lost race is never the caller's 412.
                    if retries >= EXPIRE_RETRIES {
                        return Err(AppError::Busy);
                    }
                    retries += 1;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Deletes the announcement for good (its id is never reused).
    pub async fn delete(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        if_match: Option<ConfigDocEventId>,
    ) -> Result<(), AppError> {
        self.docs.delete(ctx, id, if_match).await?;
        self.catalog.poke();
        Ok(())
    }
}
