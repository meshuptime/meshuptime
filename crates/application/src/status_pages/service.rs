//! The status page service: writes checked against the live pages and monitors, and views,
//! lists, filters and counts computed from this node's replica; the live state of each page
//! and previews come from the board.
//!
//! Documents are read from storage, not from the catalog, so a write is seen by the next read
//! on this node; every write pokes the catalog, so the board takes it within about a second.

use crate::config_docs::{ConfigDocs, DocSpec, LiveDoc};
use crate::errors::ConflictItem;
use crate::ports::{Clock, IdGenerator};
use crate::status_pages::board::StatusBoard;
use crate::{AppError, MonitorService, RequestContext};
use meshuptime_domain::config_doc::{DocType, MAX_DOC_BYTES};
use meshuptime_domain::ids::{ConfigDocEventId, ConfigDocId, MonitorId};
use meshuptime_domain::monitor::{SpecViolations, Violation};
use meshuptime_domain::status::{
    ClaimField, Claims, Conflict, MAX_STATUS_PAGES, OverallState, PublicSummary, Section,
    StatusPageInput, StatusPageLive, StatusPageSpec, component_id,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::AlertingState;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

const MONITOR_MISSING_MESSAGE: &str =
    "this monitor was deleted or is unknown on this node; the page shows the component as unknown";
const OTHER_LISTING: &str = "the cursor belongs to another sort or order; restart the listing";

impl DocSpec for StatusPageSpec {
    const DOC_TYPE: DocType = DocType::StatusPage;

    fn canonical_json(&self) -> Result<String, SpecViolations> {
        StatusPageSpec::canonical_json(self)
    }

    fn parse_canonical(json: &str) -> Result<Self, String> {
        StatusPageSpec::parse_canonical(json)
    }
}

/// One component as the admin API shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageComponentView {
    /// The public component id.
    pub id: String,
    pub monitor_id: MonitorId,
    pub name: String,
    /// The monitor's own name; `None` when it is missing, or written by a newer build.
    pub monitor_name: Option<String>,
    /// The monitor is deleted or unknown on this node.
    pub monitor_missing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageSectionView {
    pub name: String,
    pub components: Vec<PageComponentView>,
}

/// What is wrong with a page that does not stop it being served.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageProblemCode {
    /// A component's monitor is deleted or unknown on this node.
    MonitorMissing,
}

impl PageProblemCode {
    pub const fn as_str(&self) -> &'static str {
        match self {
            PageProblemCode::MonitorMissing => "monitor-missing",
        }
    }
}

/// Something the console must show about a page that does not stop it being served.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageProblem {
    pub code: PageProblemCode,
    pub path: String,
    pub message: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageSize {
    /// Bytes of the stored canonical JSON.
    pub bytes: usize,
    pub max_bytes: usize,
}

/// Where the page is served: its path on a default host, and its domains.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageUrls {
    /// `/{slug}`.
    pub path: String,
    /// `https://{domain}/` for each domain, in order.
    pub domains: Vec<String>,
    /// `{public_url}/{slug}`: the page on the default host, when this node's
    /// `status_pages.public_url` names that host's origin; otherwise unknown.
    pub default: Option<String>,
}

/// A page as the admin API shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusPageView {
    pub id: ConfigDocId,
    pub spec: StatusPageSpec,
    /// The id of the event that set this version.
    pub etag: ConfigDocEventId,
    pub created_at: TimestampMs,
    pub updated_at: TimestampMs,
    /// The spec's sections, with each component's public id and monitor.
    pub sections: Vec<PageSectionView>,
    /// Claims this page makes that another live page owns.
    pub conflicts: Vec<Conflict>,
    pub problems: Vec<PageProblem>,
    pub size: PageSize,
    pub urls: PageUrls,
    /// The board's state of this version of the page; `None` until it has computed it.
    pub live: Option<StatusPageLive>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusPageCreated {
    pub view: StatusPageView,
    /// False for a keyed replay.
    pub created: bool,
}

/// Which pages a listing returns; every field narrows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusPageFilter {
    pub public: Option<bool>,
    pub conflicted: Option<bool>,
    /// Pages with (`true`) or without (`false`) problems.
    pub problems: Option<bool>,
    /// A case-insensitive substring of the slug or the title.
    pub q: Option<String>,
    /// Pages the board has computed in this overall state (a page it has not computed yet
    /// matches none).
    pub overall: Option<OverallState>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StatusPageSort {
    #[default]
    Slug,
    /// Case-insensitive.
    Title,
    Updated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortOrder {
    Asc,
    Desc,
}

impl StatusPageSort {
    /// Ascending, except newest first for `updated`.
    pub fn default_order(self) -> SortOrder {
        match self {
            StatusPageSort::Slug | StatusPageSort::Title => SortOrder::Asc,
            StatusPageSort::Updated => SortOrder::Desc,
        }
    }
}

/// A page's key in a sort: what a cursor carries, with the page id to break ties.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum StatusPageKey {
    Slug(String),
    /// The title, lowercased.
    Title(String),
    Updated(TimestampMs),
}

impl StatusPageKey {
    fn of(sort: StatusPageSort, view: &StatusPageView) -> StatusPageKey {
        match sort {
            StatusPageSort::Slug => StatusPageKey::Slug(view.spec.slug.to_string()),
            StatusPageSort::Title => StatusPageKey::Title(view.spec.title.to_lowercase()),
            StatusPageSort::Updated => StatusPageKey::Updated(view.updated_at),
        }
    }

    pub fn sort(&self) -> StatusPageSort {
        match self {
            StatusPageKey::Slug(_) => StatusPageSort::Slug,
            StatusPageKey::Title(_) => StatusPageSort::Title,
            StatusPageKey::Updated(_) => StatusPageSort::Updated,
        }
    }
}

/// Where a listing continues: the key and id of the last page returned, in its order.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusPagePosition {
    pub key: StatusPageKey,
    pub order: SortOrder,
    pub id: ConfigDocId,
}

/// Pages by overall state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OverallCounts {
    pub operational: usize,
    pub degraded: usize,
    pub partial_outage: usize,
    pub major_outage: usize,
    pub maintenance: usize,
    pub unknown: usize,
}

impl OverallCounts {
    fn add(&mut self, overall: OverallState) {
        let n = match overall {
            OverallState::Operational => &mut self.operational,
            OverallState::Degraded => &mut self.degraded,
            OverallState::PartialOutage => &mut self.partial_outage,
            OverallState::MajorOutage => &mut self.major_outage,
            OverallState::Maintenance => &mut self.maintenance,
            OverallState::Unknown => &mut self.unknown,
        };
        *n += 1;
    }
}

/// A claim a preview would clash on: where it is in the request (`slug`, `domains.N`, as in a
/// 409's `conflicts`) and who owns it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewConflict {
    pub path: String,
    pub conflict: Conflict,
}

/// An unsaved page as it would be served now (design D23, F11).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusPagePreview {
    pub summary: PublicSummary,
    /// As a saved page's (unknown monitors are refused, so there are none today).
    pub problems: Vec<PageProblem>,
    pub size: PageSize,
    /// The claims a write would be refused (409) for: another live page owns them. Slug first,
    /// then domains in order.
    pub conflicts: Vec<PreviewConflict>,
}

/// Counts over the live pages this node sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusPagesSummary {
    pub total: usize,
    pub published: usize,
    pub drafts: usize,
    /// Pages that lose at least one claim.
    pub conflicted: usize,
    pub with_problems: usize,
    /// Live pages an install may have.
    pub max: usize,
    /// The pages the board has computed, by overall state.
    pub by_overall: OverallCounts,
}

/// Every live monitor's name (`None` for one written by a newer build), from one read of the
/// monitor listing.
type MonitorNames = HashMap<MonitorId, Option<String>>;

pub struct StatusPageService {
    docs: ConfigDocs<StatusPageSpec>,
    monitors: Arc<MonitorService>,
    board: Arc<StatusBoard>,
    /// The default host's origin (`status_pages.public_url`), for `urls.default`.
    public_origin: Option<String>,
}

fn claims_of(live: &[LiveDoc<StatusPageSpec>]) -> Claims {
    let pages: Vec<_> = live
        .iter()
        .map(|d| (d.identity.clone(), d.spec.clone()))
        .collect();
    Claims::compute(&pages)
}

/// 422 `unknown monitor` for each component whose monitor is not live here.
fn unknown_monitors(sections: &[Section], names: &MonitorNames) -> Vec<Violation> {
    let mut out = Vec::new();
    for (s, section) in sections.iter().enumerate() {
        for (c, component) in section.components.iter().enumerate() {
            if !names.contains_key(&component.monitor_id) {
                out.push(Violation {
                    path: format!("sections.{s}.components.{c}.monitor_id"),
                    message: "unknown monitor".into(),
                });
            }
        }
    }
    out
}

/// The input as a page, with every violation at once: the spec's own, then unknown monitors.
/// An unknown monitor of a valid page is returned with it, for the caller to enforce: a
/// create leaves it to its `check`, which a keyed replay skips.
fn checked_spec(
    input: StatusPageInput,
    names: &MonitorNames,
) -> Result<(StatusPageSpec, Vec<Violation>), AppError> {
    let unknown = unknown_monitors(&input.sections, names);
    match input.into_spec() {
        Ok(spec) => Ok((spec, unknown)),
        Err(mut v) => {
            v.0.extend(unknown);
            Err(AppError::Validation(v))
        }
    }
}

/// The claims of `spec` that another live page owns, with their paths in the request (`slug`,
/// `domains.N`), slug first. A page (`id`) may keep any claim it owns now: an owner after a
/// partition still edits its page.
fn clashes(
    id: Option<ConfigDocId>,
    spec: &StatusPageSpec,
    claims: &Claims,
) -> Vec<(String, Conflict)> {
    let taken = |field: ClaimField, value: &str| {
        claims
            .owner(field, value)
            .filter(|owner| Some(*owner) != id)
            .map(|owner| Conflict {
                field,
                value: value.to_string(),
                owner,
            })
    };
    std::iter::once((
        "slug".to_string(),
        taken(ClaimField::Slug, spec.slug.as_str()),
    ))
    .chain(spec.domains.iter().enumerate().map(|(i, d)| {
        (
            format!("domains.{i}"),
            taken(ClaimField::Domain, d.as_str()),
        )
    }))
    .filter_map(|(path, c)| c.map(|c| (path, c)))
    .collect()
}

/// What a write must pass, under the type's lock, unless it is a keyed replay: its monitors
/// are live, the cap (on create), and its claims. A page may keep any claim it owns now; it may
/// not make one another live page owns, or take one another page holds. A clash is a 409 named
/// after the first clashing claim, listing every one.
fn check_write(
    id: ConfigDocId,
    spec: &StatusPageSpec,
    live: &[LiveDoc<StatusPageSpec>],
    unknown: &[Violation],
    creating: bool,
) -> Result<(), AppError> {
    if !unknown.is_empty() {
        return Err(AppError::Validation(SpecViolations(unknown.to_vec())));
    }
    if creating && live.iter().filter(|d| d.identity.doc_id != id).count() >= MAX_STATUS_PAGES {
        return Err(AppError::LimitReached {
            what: "status pages",
            limit: MAX_STATUS_PAGES,
        });
    }
    let clashes = clashes(Some(id), spec, &claims_of(live));
    let Some((_, first)) = clashes.first() else {
        return Ok(());
    };
    let (code, detail) = match first.field {
        ClaimField::Slug => (
            "slug-taken",
            format!("the slug {:?} is taken by another page", first.value),
        ),
        ClaimField::Domain => (
            "domain-taken",
            format!("the domain {} is taken by another page", first.value),
        ),
    };
    Err(AppError::ConflictDetail {
        code,
        detail,
        conflicts: clashes
            .into_iter()
            .map(|(path, c)| ConflictItem {
                path,
                value: c.value,
            })
            .collect(),
    })
}

/// A page's problems: each component whose monitor is not live here.
fn problems_of(spec: &StatusPageSpec, names: &MonitorNames) -> Vec<PageProblem> {
    spec.components()
        .filter(|(_, _, c)| !names.contains_key(&c.monitor_id))
        .map(|(s, c, _)| PageProblem {
            code: PageProblemCode::MonitorMissing,
            path: format!("sections.{s}.components.{c}.monitor_id"),
            message: MONITOR_MISSING_MESSAGE,
        })
        .collect()
}

fn view(
    doc: &LiveDoc<StatusPageSpec>,
    claims: &Claims,
    names: &MonitorNames,
    live: Option<StatusPageLive>,
    public_origin: Option<&str>,
) -> StatusPageView {
    let id = doc.identity.doc_id;
    let sections = doc
        .spec
        .sections
        .iter()
        .map(|section| PageSectionView {
            name: section.name.clone(),
            components: section
                .components
                .iter()
                .map(|component| {
                    let known = names.get(&component.monitor_id);
                    PageComponentView {
                        id: component_id(id, component.monitor_id),
                        monitor_id: component.monitor_id,
                        name: component.name.clone(),
                        monitor_name: known.cloned().flatten(),
                        monitor_missing: known.is_none(),
                    }
                })
                .collect(),
        })
        .collect();
    StatusPageView {
        id,
        etag: doc.etag,
        created_at: doc.identity.created_at,
        updated_at: doc.updated_at,
        sections,
        conflicts: claims.conflicts(id),
        problems: problems_of(&doc.spec, names),
        size: PageSize {
            bytes: doc.json_len,
            max_bytes: MAX_DOC_BYTES,
        },
        urls: PageUrls {
            path: format!("/{}", doc.spec.slug),
            domains: doc
                .spec
                .domains
                .iter()
                .map(|d| format!("https://{d}/"))
                .collect(),
            default: public_origin.map(|origin| format!("{origin}/{}", doc.spec.slug)),
        },
        live,
        spec: doc.spec.clone(),
    }
}

impl StatusPageFilter {
    fn matches(&self, v: &StatusPageView) -> bool {
        self.public.is_none_or(|p| v.spec.public == p)
            && self.conflicted.is_none_or(|c| v.conflicts.is_empty() != c)
            && self.problems.is_none_or(|p| v.problems.is_empty() != p)
            && self.q.as_deref().is_none_or(|q| {
                let q = q.to_lowercase();
                v.spec.slug.as_str().contains(&q) || v.spec.title.to_lowercase().contains(&q)
            })
            && self
                .overall
                .is_none_or(|o| v.live.as_ref().is_some_and(|l| l.overall == o))
    }
}

impl StatusPageService {
    pub fn new(
        store: Arc<dyn AlertingState>,
        monitors: Arc<MonitorService>,
        board: Arc<StatusBoard>,
        clock: Arc<dyn Clock>,
        ids: Arc<dyn IdGenerator>,
    ) -> StatusPageService {
        StatusPageService {
            docs: ConfigDocs::new(store, clock, ids),
            monitors,
            board,
            public_origin: None,
        }
    }

    /// Views carry `urls.default` under `origin` (`https://status.example.com`, without a
    /// trailing slash): this node's `status_pages.public_url`.
    #[must_use]
    pub fn with_public_origin(mut self, origin: Option<String>) -> StatusPageService {
        self.public_origin = origin.map(|o| o.trim_end_matches('/').to_string());
        self
    }

    /// The page's view, with its live block from the board: only a snapshot of this version
    /// (as for [`StatusPageService::preview`]); an older one describes another page, so until
    /// the board computes this version the block is `None`.
    fn view_of(
        &self,
        doc: &LiveDoc<StatusPageSpec>,
        claims: &Claims,
        names: &MonitorNames,
    ) -> StatusPageView {
        let live = self
            .board
            .snapshot(doc.identity.doc_id)
            .filter(|s| s.version == doc.etag)
            .map(|s| s.live.clone());
        view(doc, claims, names, live, self.public_origin.as_deref())
    }

    /// Batch the distinct ids actually referenced by these sections.
    async fn monitor_names<'a>(
        &self,
        sections: impl Iterator<Item = &'a Section>,
    ) -> Result<MonitorNames, AppError> {
        let ids: std::collections::BTreeSet<_> = sections
            .flat_map(|s| s.components.iter().map(|c| c.monitor_id))
            .collect();
        self.monitors
            .names_for(&ids.into_iter().collect::<Vec<_>>())
            .await
    }

    /// Every live page as a view, with the claims and monitors as they are now.
    async fn views(&self) -> Result<Vec<StatusPageView>, AppError> {
        let live = self.docs.live().await?;
        let names = self
            .monitor_names(live.iter().flat_map(|d| d.spec.sections.iter()))
            .await?;
        let claims = claims_of(&live);
        Ok(live
            .iter()
            .map(|d| self.view_of(d, &claims, &names))
            .collect())
    }

    /// The view of a document just written, against the live pages as they are now.
    async fn written(
        &self,
        doc: &LiveDoc<StatusPageSpec>,
        names: &MonitorNames,
    ) -> Result<StatusPageView, AppError> {
        let live = self.docs.live().await?;
        Ok(self.view_of(doc, &claims_of(&live), names))
    }

    /// Creates a page (`Idempotency-Key` makes a retry return the page it created).
    pub async fn create(
        &self,
        ctx: &RequestContext,
        input: StatusPageInput,
    ) -> Result<StatusPageCreated, AppError> {
        let names = self.monitor_names(input.sections.iter()).await?;
        let (spec, unknown) = checked_spec(input, &names)?;
        let created = self
            .docs
            .create(ctx, &spec, |id, live| {
                check_write(id, &spec, live, &unknown, true)
            })
            .await?;
        self.board.catalog().poke();
        Ok(StatusPageCreated {
            view: self.written(&created.doc, &names).await?,
            created: created.created,
        })
    }

    /// The page's view; its claims are computed over every live page, its view alone.
    pub async fn get(&self, id: ConfigDocId) -> Result<StatusPageView, AppError> {
        let live = self.docs.live().await?;
        let doc = live
            .iter()
            .find(|d| d.identity.doc_id == id)
            .ok_or(AppError::NotFound)?;
        let names = self.monitor_names(doc.spec.sections.iter()).await?;
        Ok(self.view_of(doc, &claims_of(&live), &names))
    }

    /// Live pages that match `filter`, sorted by `sort` in `order` (its default when `None`)
    /// with the page id breaking ties, strictly after `after`. The second value is where the
    /// next page starts, `None` on the last. A position from another sort or order is refused.
    pub async fn list(
        &self,
        filter: &StatusPageFilter,
        sort: StatusPageSort,
        order: Option<SortOrder>,
        after: Option<StatusPagePosition>,
        limit: usize,
    ) -> Result<(Vec<StatusPageView>, Option<StatusPagePosition>), AppError> {
        let order = order.unwrap_or(sort.default_order());
        if let Some(a) = &after
            && (a.key.sort() != sort || a.order != order)
        {
            return Err(AppError::InvalidRequest(OTHER_LISTING.into()));
        }
        let directed = |o: Ordering| match order {
            SortOrder::Asc => o,
            SortOrder::Desc => o.reverse(),
        };
        let mut keyed: Vec<(StatusPageKey, StatusPageView)> = self
            .views()
            .await?
            .into_iter()
            .filter(|v| filter.matches(v))
            .map(|v| (StatusPageKey::of(sort, &v), v))
            .filter(|(key, v)| {
                after
                    .as_ref()
                    .is_none_or(|a| directed((key, v.id).cmp(&(&a.key, a.id))) == Ordering::Greater)
            })
            .collect();
        keyed.sort_by(|(ka, a), (kb, b)| directed((ka, a.id).cmp(&(kb, b.id))));
        let more = keyed.len() > limit;
        keyed.truncate(limit);
        let next = if more {
            keyed.last().map(|(key, v)| StatusPagePosition {
                key: key.clone(),
                order,
                id: v.id,
            })
        } else {
            None
        };
        Ok((keyed.into_iter().map(|(_, v)| v).collect(), next))
    }

    pub async fn summary(&self) -> Result<StatusPagesSummary, AppError> {
        let views = self.views().await?;
        let published = views.iter().filter(|v| v.spec.public).count();
        let mut by_overall = OverallCounts::default();
        for live in views.iter().filter_map(|v| v.live.as_ref()) {
            by_overall.add(live.overall);
        }
        Ok(StatusPagesSummary {
            total: views.len(),
            published,
            drafts: views.len() - published,
            conflicted: views.iter().filter(|v| !v.conflicts.is_empty()).count(),
            with_problems: views.iter().filter(|v| !v.problems.is_empty()).count(),
            max: MAX_STATUS_PAGES,
            by_overall,
        })
    }

    /// Replaces the page; `if_match` is the ETag the caller last saw.
    pub async fn replace(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        input: StatusPageInput,
        if_match: Option<ConfigDocEventId>,
    ) -> Result<StatusPageView, AppError> {
        let names = self.monitor_names(input.sections.iter()).await?;
        let (spec, unknown) = checked_spec(input, &names)?;
        // The request's own violations come before the target is looked at: no 404 or 412
        // hides them, and no second 422 follows either.
        if !unknown.is_empty() {
            return Err(AppError::Validation(SpecViolations(unknown)));
        }
        let doc = self
            .docs
            .replace(ctx, id, &spec, if_match, |id, live| {
                check_write(id, &spec, live, &[], false)
            })
            .await?;
        self.board.catalog().poke();
        self.written(&doc, &names).await
    }

    /// Deletes the page for good; its claims are released at once.
    pub async fn delete(
        &self,
        ctx: &RequestContext,
        id: ConfigDocId,
        if_match: Option<ConfigDocEventId>,
    ) -> Result<(), AppError> {
        self.docs.delete(ctx, id, if_match).await?;
        self.board.catalog().poke();
        Ok(())
    }

    /// What the page serves now (design D23): the board's snapshot of its current version, or,
    /// when the board has none yet (or one of an older version), the summary computed from the
    /// same sources. Drafts and conflicted pages have one too.
    pub async fn preview(&self, id: ConfigDocId) -> Result<Arc<PublicSummary>, AppError> {
        let doc = self.docs.get(id).await?;
        self.board.catalog().refresh().await?;
        match self.board.current_preview(id) {
            Some(snapshot) if snapshot.version == doc.etag => Ok(snapshot.summary.clone()),
            _ => Ok(Arc::new(self.board.preview(&doc.spec, Some(id)).await)),
        }
    }

    /// An unsaved page as it would be served now, written nowhere (F11): the page and its
    /// monitors are validated as a write validates them (422), but a claim another page owns
    /// is reported in `conflicts` instead of refused, and the cap does not apply. `id` names
    /// the page being edited (404 unless it is live): it keeps its component ids, its own
    /// claims do not clash, and the announcements listing it apply; without it, component ids
    /// use the nil id and only `all` announcements apply.
    pub async fn preview_draft(
        &self,
        input: StatusPageInput,
        id: Option<ConfigDocId>,
    ) -> Result<StatusPagePreview, AppError> {
        let names = self.monitor_names(input.sections.iter()).await?;
        let (spec, unknown) = checked_spec(input, &names)?;
        if !unknown.is_empty() {
            return Err(AppError::Validation(SpecViolations(unknown)));
        }
        let bytes = spec.canonical_json().map_err(AppError::Validation)?.len();
        let live = self.docs.live().await?;
        if let Some(id) = id
            && !live.iter().any(|d| d.identity.doc_id == id)
        {
            return Err(AppError::NotFound);
        }
        let conflicts = clashes(id, &spec, &claims_of(&live))
            .into_iter()
            .map(|(path, conflict)| PreviewConflict { path, conflict })
            .collect();
        self.board.catalog().refresh().await?;
        Ok(StatusPagePreview {
            summary: self.board.preview(&spec, id).await,
            problems: problems_of(&spec, &names),
            size: PageSize {
                bytes,
                max_bytes: MAX_DOC_BYTES,
            },
            conflicts,
        })
    }
}
