//! Status pages (design §5). Everything a page editor or list shows is computed by the server:
//! component ids, monitor names, conflicts, problems, the document's size, the page's URLs,
//! the board's live state of each page, previews, and every count, filter and sort.
//!
//! A preview is the domain's `PublicSummary`, serialized as it is: `summary.json`'s bytes.
//! `PublicSummaryDto` and the types under it are its OpenAPI mirror, never built: the contract
//! tests validate real previews against it, and its object schemas are closed, so a field the
//! summary gains without its mirror fails them.

use super::announcements::SeverityDto;
use super::incidents::ImpactDto;
use super::rfc3339;
use crate::ApiError;
use meshuptime_application::{
    OverallCounts, PageComponentView, PageProblem, PageProblemCode, SortOrder, StatusPageFilter,
    StatusPagePreview as Preview, StatusPageSort, StatusPageView, StatusPagesSummary,
};
use meshuptime_domain::ids::MonitorId;
use meshuptime_domain::status::{
    ClaimField, Component, Conflict, DEFAULT_UPTIME_DAYS, HOSTNAME_PATTERN, MAX_DOMAINS,
    MAX_HOSTNAME_LEN, MAX_SLUG_LEN, MIN_SLUG_LEN, OverallState, PublicSummary, RESERVED_SLUGS,
    SLUG_PATTERN, Section, StatusPageInput, StatusPageLive as Live,
};
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

/// `q`: 1-100 characters.
pub const MAX_QUERY_CHARS: usize = 100;

/// `slug` in a write: its shape, and the slugs it may not be, as a machine-readable list
/// (`x-reserved-slugs`, which is `RESERVED_SLUGS`).
fn slug_schema() -> utoipa::openapi::schema::Object {
    use utoipa::openapi::extensions::Extensions;
    use utoipa::openapi::schema::{ObjectBuilder, Type};
    ObjectBuilder::new()
        .schema_type(Type::String)
        .min_length(Some(MIN_SLUG_LEN))
        .max_length(Some(MAX_SLUG_LEN))
        .pattern(Some(SLUG_PATTERN))
        .description(Some(
            "The page's path, `/{slug}`. Not one of the reserved slugs listed in `x-reserved-slugs`. \
Unique among live pages, drafts included.",
        ))
        .extensions(Some(Extensions::from_iter([(
            "x-reserved-slugs",
            serde_json::json!(RESERVED_SLUGS),
        )])))
        .build()
}

/// `domains` in a write: at most 5 names of 1-253 characters each.
fn domains_schema() -> utoipa::openapi::schema::Array {
    use utoipa::openapi::schema::{ArrayBuilder, ObjectBuilder, Type};
    ArrayBuilder::new()
        .items(
            ObjectBuilder::new()
                .schema_type(Type::String)
                .min_length(Some(1))
                .max_length(Some(MAX_HOSTNAME_LEN))
                .pattern(Some(HOSTNAME_PATTERN))
                .description(Some(
                    "A public DNS name: dot-separated labels of ASCII letters, digits and hyphens \
(the punycode form of an internationalized name), at least two, at most 253 characters. The \
pattern is the name's shape; a name whose last label is all digits, and `localhost` and names \
under it, are refused too.",
                )),
        )
        .max_items(Some(MAX_DOMAINS))
        .description(Some(
            "Domains that serve this page at `/`: distinct, and unique among live pages. Sent in \
any case, with or without a trailing dot; stored lowercase without it.",
        ))
        .build()
}

/// One monitor shown on the page.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StatusPageComponentWrite {
    /// A live monitor; each monitor appears at most once per page.
    pub monitor_id: Uuid,
    /// The name the page shows, 1-60 characters without control characters.
    #[schema(min_length = 1, max_length = 60)]
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StatusPageSectionWrite {
    /// 1-60 characters without control characters.
    #[schema(min_length = 1, max_length = 60)]
    pub name: String,
    /// At least one; at most 50 components on the whole page.
    #[schema(min_items = 1, max_items = 50)]
    pub components: Vec<StatusPageComponentWrite>,
}

/// A status page, as written by clients (POST and PUT replace it entirely). Its canonical JSON
/// is at most 4096 bytes: a page within every field's limits can still be too big, which is
/// one violation at `page` that says how big it is.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StatusPageWrite {
    #[schema(schema_with = slug_schema)]
    pub slug: String,
    /// 1-100 characters without control characters.
    #[schema(min_length = 1, max_length = 100)]
    pub title: String,
    /// At most 500 characters; line breaks are the only control characters allowed.
    #[serde(default)]
    #[schema(max_length = 500)]
    pub description: Option<String>,
    /// An absolute `http` or `https` URL with a host, without credentials or a fragment.
    #[serde(default)]
    #[schema(min_length = 1, max_length = 300)]
    pub home_url: Option<String>,
    /// `false` makes the page a draft: never served publicly.
    pub public: bool,
    /// Days of uptime bars, 0-90 (default 90); 0 hides them.
    #[serde(default)]
    #[schema(minimum = 0, maximum = 90, default = 90)]
    pub uptime_days: Option<u16>,
    #[serde(default)]
    #[schema(schema_with = domains_schema)]
    pub domains: Option<Vec<String>>,
    /// 1-20 sections.
    #[schema(min_items = 1, max_items = 20)]
    pub sections: Vec<StatusPageSectionWrite>,
}

impl From<StatusPageWrite> for StatusPageInput {
    fn from(w: StatusPageWrite) -> Self {
        StatusPageInput {
            slug: w.slug,
            title: w.title,
            description: w.description.unwrap_or_default(),
            home_url: w.home_url,
            public: w.public,
            uptime_days: w.uptime_days.unwrap_or(DEFAULT_UPTIME_DAYS),
            domains: w.domains.unwrap_or_default(),
            sections: w
                .sections
                .into_iter()
                .map(|s| Section {
                    name: s.name,
                    components: s
                        .components
                        .into_iter()
                        .map(|c| Component {
                            monitor_id: MonitorId::from_uuid(c.monitor_id),
                            name: c.name,
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

/// What a claim is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ClaimFieldDto {
    Slug,
    Domain,
}

/// A slug or domain this page claims that another live page owns: after a partition, the
/// page created first (then the smaller id) owns a contested claim, and the public listener
/// routes it there.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPageConflict {
    pub field: ClaimFieldDto,
    pub value: String,
    /// The page that owns the claim.
    pub owner_id: Uuid,
}

impl From<&Conflict> for StatusPageConflict {
    fn from(c: &Conflict) -> Self {
        StatusPageConflict {
            field: match c.field {
                ClaimField::Slug => ClaimFieldDto::Slug,
                ClaimField::Domain => ClaimFieldDto::Domain,
            },
            value: c.value.clone(),
            owner_id: c.owner.as_uuid(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub enum StatusPageProblemCode {
    /// A component's monitor is deleted or unknown on this node; the public page shows the
    /// component as `unknown`.
    #[serde(rename = "monitor-missing")]
    MonitorMissing,
}

/// Something wrong with a page that does not stop it being served.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPageProblem {
    pub code: StatusPageProblemCode,
    /// The field it concerns, as in validation errors (`sections.0.components.1.monitor_id`).
    pub path: String,
    pub message: String,
}

impl From<&PageProblem> for StatusPageProblem {
    fn from(p: &PageProblem) -> Self {
        StatusPageProblem {
            code: match p.code {
                PageProblemCode::MonitorMissing => StatusPageProblemCode::MonitorMissing,
            },
            path: p.path.clone(),
            message: p.message.to_string(),
        }
    }
}

/// The page's canonical JSON against the document limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPageSize {
    pub bytes: u32,
    pub max_bytes: u32,
}

/// Where the public listener serves the page once it is published (`status_pages.enabled` on
/// the nodes that serve it).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPageUrls {
    /// `/{slug}`, on any host the public listener serves pages by slug.
    pub path: String,
    /// `https://{domain}/` for each of the page's domains, in order.
    pub domains: Vec<String>,
    /// `{public_url}/{slug}`: the page's full link on the default host, when this node's
    /// `status_pages.public_url` names that host; otherwise `null` (the host is not known here).
    #[schema(required = true)]
    pub default: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPageComponent {
    /// The component's public id (16 hex digits), stable for this monitor on this page.
    pub id: String,
    pub monitor_id: Uuid,
    pub name: String,
    /// The monitor's own name: `null` without `monitors:read`, and for a missing monitor.
    pub monitor_name: Option<String>,
    /// The monitor is deleted or unknown on this node (see `problems`).
    pub monitor_missing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPageSection {
    pub name: String,
    pub components: Vec<StatusPageComponent>,
}

/// A status page as this node currently sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPageResponse {
    pub id: Uuid,
    pub slug: String,
    pub title: String,
    /// Empty when there is none.
    pub description: String,
    pub home_url: Option<String>,
    /// `false`: a draft.
    pub public: bool,
    pub uptime_days: u16,
    pub domains: Vec<String>,
    pub sections: Vec<StatusPageSection>,
    /// Claims this page makes that another page owns (empty for most pages).
    pub conflicts: Vec<StatusPageConflict>,
    pub problems: Vec<StatusPageProblem>,
    pub size: StatusPageSize,
    pub urls: StatusPageUrls,
    /// Identifies the current version: send it (as the quoted `ETag` header shows it, or
    /// bare) in `If-Match` to replace or delete safely.
    pub etag: Uuid,
    pub created_at: String,
    pub updated_at: String,
    /// The board's current state of the page: `null` until this node has computed it (about a
    /// second after a write here, a few seconds after one replicates).
    #[schema(required = true)]
    pub live: Option<StatusPageLive>,
}

fn component(c: &PageComponentView, show_monitor_names: bool) -> StatusPageComponent {
    StatusPageComponent {
        id: c.id.clone(),
        monitor_id: c.monitor_id.as_uuid(),
        name: c.name.clone(),
        monitor_name: c.monitor_name.clone().filter(|_| show_monitor_names),
        monitor_missing: c.monitor_missing,
    }
}

fn size(v: &StatusPageView) -> StatusPageSize {
    StatusPageSize {
        bytes: u32::try_from(v.size.bytes).unwrap_or(u32::MAX),
        max_bytes: u32::try_from(v.size.max_bytes).unwrap_or(u32::MAX),
    }
}

fn urls(v: &StatusPageView) -> StatusPageUrls {
    StatusPageUrls {
        path: v.urls.path.clone(),
        domains: v.urls.domains.clone(),
        default: v.urls.default.clone(),
    }
}

impl StatusPageResponse {
    /// `show_monitor_names`: the caller may read monitors.
    pub fn new(v: &StatusPageView, show_monitor_names: bool) -> Self {
        StatusPageResponse {
            id: v.id.as_uuid(),
            slug: v.spec.slug.to_string(),
            title: v.spec.title.clone(),
            description: v.spec.description.clone(),
            home_url: v.spec.home_url.clone(),
            public: v.spec.public,
            uptime_days: v.spec.uptime_days,
            domains: v.spec.domains.iter().map(ToString::to_string).collect(),
            sections: v
                .sections
                .iter()
                .map(|s| StatusPageSection {
                    name: s.name.clone(),
                    components: s
                        .components
                        .iter()
                        .map(|c| component(c, show_monitor_names))
                        .collect(),
                })
                .collect(),
            conflicts: v.conflicts.iter().map(Into::into).collect(),
            problems: v.problems.iter().map(Into::into).collect(),
            size: size(v),
            urls: urls(v),
            etag: v.etag.as_uuid(),
            created_at: rfc3339(v.created_at),
            updated_at: rfc3339(v.updated_at),
            live: v.live.as_ref().map(Into::into),
        }
    }
}

/// A page in a listing: what a list row shows, counted by the server.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPageListItem {
    pub id: Uuid,
    pub slug: String,
    pub title: String,
    pub public: bool,
    pub domains: Vec<String>,
    /// How many sections the page has.
    pub sections: u32,
    /// How many components the page has, over all its sections.
    pub components: u32,
    /// The page loses at least one claim (see `conflicts` on the page).
    pub conflicted: bool,
    /// How many problems the page has (see `problems` on the page).
    pub problems: u32,
    pub urls: StatusPageUrls,
    pub updated_at: String,
    /// The current version, for `If-Match`.
    pub etag: Uuid,
    /// As on the page: `null` until this node has computed it.
    #[schema(required = true)]
    pub live: Option<StatusPageLive>,
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl From<&StatusPageView> for StatusPageListItem {
    fn from(v: &StatusPageView) -> Self {
        StatusPageListItem {
            id: v.id.as_uuid(),
            slug: v.spec.slug.to_string(),
            title: v.spec.title.clone(),
            public: v.spec.public,
            domains: v.spec.domains.iter().map(ToString::to_string).collect(),
            sections: count(v.sections.len()),
            components: count(v.sections.iter().map(|s| s.components.len()).sum()),
            conflicted: !v.conflicts.is_empty(),
            problems: count(v.problems.len()),
            urls: urls(v),
            updated_at: rfc3339(v.updated_at),
            etag: v.etag.as_uuid(),
            live: v.live.as_ref().map(Into::into),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPageList {
    pub items: Vec<StatusPageListItem>,
    /// Pass as `cursor`, with the same `sort` and `order`, to get the next page; absent on
    /// the last page.
    pub next_cursor: Option<String>,
}

/// Counts over the live pages this node sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPagesSummaryResponse {
    pub total: u32,
    /// `public: true`.
    pub published: u32,
    pub drafts: u32,
    /// Pages that lose at least one claim.
    pub conflicted: u32,
    /// Pages with at least one problem.
    pub with_problems: u32,
    /// Live pages an install may have; creating one more is 409 `limit-reached`.
    pub max: u32,
    /// The pages this node's board has computed, by overall state (a page written since its
    /// last pass is not counted yet).
    pub by_overall: StatusPagesByOverall,
}

/// Pages by overall state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPagesByOverall {
    pub operational: u32,
    pub degraded: u32,
    pub partial_outage: u32,
    pub major_outage: u32,
    pub maintenance: u32,
    pub unknown: u32,
}

impl From<OverallCounts> for StatusPagesByOverall {
    fn from(c: OverallCounts) -> Self {
        StatusPagesByOverall {
            operational: count(c.operational),
            degraded: count(c.degraded),
            partial_outage: count(c.partial_outage),
            major_outage: count(c.major_outage),
            maintenance: count(c.maintenance),
            unknown: count(c.unknown),
        }
    }
}

impl From<StatusPagesSummary> for StatusPagesSummaryResponse {
    fn from(s: StatusPagesSummary) -> Self {
        StatusPagesSummaryResponse {
            total: count(s.total),
            published: count(s.published),
            drafts: count(s.drafts),
            conflicted: count(s.conflicted),
            with_problems: count(s.with_problems),
            max: count(s.max),
            by_overall: s.by_overall.into(),
        }
    }
}

/// What a status page listing is sorted by; the page id breaks ties.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum StatusPageSortDto {
    #[default]
    Slug,
    /// Case-insensitive.
    Title,
    /// When the page was last changed.
    Updated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SortOrderDto {
    Asc,
    Desc,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListStatusPagesQuery {
    /// Page size, 1–200 (default 50).
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page, listed with the same `sort` and `order`.
    pub cursor: Option<String>,
    /// `slug` (default), `title` (case-insensitive) or `updated`.
    pub sort: Option<StatusPageSortDto>,
    /// `asc` or `desc`. Default: `asc`, except `desc` for `sort=updated`.
    pub order: Option<SortOrderDto>,
    /// Published pages (`true`) or drafts (`false`).
    pub public: Option<bool>,
    /// Pages that lose a claim (`true`), or that do not (`false`).
    pub conflicted: Option<bool>,
    /// Pages with problems (`true`), or without (`false`).
    pub problems: Option<bool>,
    /// A case-insensitive substring of the slug or title, 1-100 characters.
    #[param(min_length = 1, max_length = 100)]
    pub q: Option<String>,
    /// Pages this node's board has computed in this overall state (`live.overall`); a page
    /// written since its last pass matches no state yet.
    pub overall: Option<OverallStateDto>,
}

impl ListStatusPagesQuery {
    pub fn sort(&self) -> StatusPageSort {
        match self.sort.unwrap_or_default() {
            StatusPageSortDto::Slug => StatusPageSort::Slug,
            StatusPageSortDto::Title => StatusPageSort::Title,
            StatusPageSortDto::Updated => StatusPageSort::Updated,
        }
    }

    /// The order asked for; `None` leaves the sort's default.
    pub fn order(&self) -> Option<SortOrder> {
        self.order.map(|o| match o {
            SortOrderDto::Asc => SortOrder::Asc,
            SortOrderDto::Desc => SortOrder::Desc,
        })
    }

    pub fn filter(&self) -> Result<StatusPageFilter, ApiError> {
        if let Some(q) = &self.q {
            let n = q.chars().count();
            if n == 0 || n > MAX_QUERY_CHARS {
                return Err(ApiError::InvalidRequest(format!(
                    "q must be 1-{MAX_QUERY_CHARS} characters"
                )));
            }
        }
        Ok(StatusPageFilter {
            public: self.public,
            conflicted: self.conflicted,
            problems: self.problems,
            q: self.q.clone(),
            overall: self.overall.map(Into::into),
        })
    }
}

/// A page's state as a whole (design D10), over its components that are not `unknown`:
/// `unknown` when none is known, `major_outage` when all are `outage`, `partial_outage` when
/// some are, then `degraded`, `maintenance`, `operational`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum OverallStateDto {
    Operational,
    Degraded,
    PartialOutage,
    MajorOutage,
    Maintenance,
    Unknown,
}

impl From<OverallState> for OverallStateDto {
    fn from(o: OverallState) -> Self {
        match o {
            OverallState::Operational => OverallStateDto::Operational,
            OverallState::Degraded => OverallStateDto::Degraded,
            OverallState::PartialOutage => OverallStateDto::PartialOutage,
            OverallState::MajorOutage => OverallStateDto::MajorOutage,
            OverallState::Maintenance => OverallStateDto::Maintenance,
            OverallState::Unknown => OverallStateDto::Unknown,
        }
    }
}

impl From<OverallStateDto> for OverallState {
    fn from(o: OverallStateDto) -> Self {
        match o {
            OverallStateDto::Operational => OverallState::Operational,
            OverallStateDto::Degraded => OverallState::Degraded,
            OverallStateDto::PartialOutage => OverallState::PartialOutage,
            OverallStateDto::MajorOutage => OverallState::MajorOutage,
            OverallStateDto::Maintenance => OverallState::Maintenance,
            OverallStateDto::Unknown => OverallState::Unknown,
        }
    }
}

/// How many of a page's components are in each state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPageComponentCounts {
    pub operational: u32,
    pub degraded: u32,
    pub outage: u32,
    pub maintenance: u32,
    pub unknown: u32,
}

/// The board's current state of a page (design §5): what its public summary says, counted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPageLive {
    pub overall: OverallStateDto,
    pub components: StatusPageComponentCounts,
    /// Open incidents the page lists (at most 50).
    pub active_incidents: u32,
    /// Maintenance windows in progress it lists (at most 20).
    pub active_maintenance: u32,
    /// Windows starting within 7 days it lists (at most 20).
    pub upcoming_maintenance: u32,
    /// Announcements it shows (at most 10).
    pub active_announcements: u32,
    /// The weak ETag the public `summary.json` is served with (`W/"…"`).
    pub summary_etag: String,
    /// The page's `status_etag`: it changes when what the page says changes, not when its
    /// uptime bars move.
    pub status_etag: String,
}

impl From<&Live> for StatusPageLive {
    fn from(l: &Live) -> Self {
        StatusPageLive {
            overall: l.overall.into(),
            components: StatusPageComponentCounts {
                operational: l.components.operational,
                degraded: l.components.degraded,
                outage: l.components.outage,
                maintenance: l.components.maintenance,
                unknown: l.components.unknown,
            },
            active_incidents: l.active_incidents,
            active_maintenance: l.active_maintenance,
            upcoming_maintenance: l.upcoming_maintenance,
            active_announcements: l.active_announcements,
            summary_etag: l.summary_etag.clone(),
            status_etag: l.status_etag.clone(),
        }
    }
}

/// An unsaved page as it would be served now.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct StatusPagePreview {
    /// The public summary the page would serve.
    #[schema(value_type = PublicSummaryDto)]
    pub summary: PublicSummary,
    /// As a saved page's would be.
    pub problems: Vec<StatusPageProblem>,
    pub size: StatusPageSize,
    /// The slug and domains another live page owns: saving this page would answer 409
    /// `slug-taken` or `domain-taken`, whose `conflicts` lists the same paths. Empty when it
    /// would not.
    pub conflicts: Vec<StatusPagePreviewConflict>,
}

impl From<Preview> for StatusPagePreview {
    fn from(p: Preview) -> Self {
        StatusPagePreview {
            problems: p.problems.iter().map(Into::into).collect(),
            size: StatusPageSize {
                bytes: u32::try_from(p.size.bytes).unwrap_or(u32::MAX),
                max_bytes: u32::try_from(p.size.max_bytes).unwrap_or(u32::MAX),
            },
            conflicts: p
                .conflicts
                .iter()
                .map(|c| StatusPagePreviewConflict {
                    path: c.path.clone(),
                    field: match c.conflict.field {
                        ClaimField::Slug => ClaimFieldDto::Slug,
                        ClaimField::Domain => ClaimFieldDto::Domain,
                    },
                    value: c.conflict.value.clone(),
                    owner_id: c.conflict.owner.as_uuid(),
                })
                .collect(),
            summary: p.summary,
        }
    }
}

/// A slug or domain of a previewed page that another live page owns.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct StatusPagePreviewConflict {
    /// Where the value is in the request: `slug`, or `domains.N` (as in a 409's `conflicts`).
    pub path: String,
    pub field: ClaimFieldDto,
    /// The value, as it would be stored.
    pub value: String,
    /// The page that owns it.
    pub owner_id: Uuid,
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PreviewQuery {
    /// The saved page being edited: the preview keeps its component ids, its own slug and
    /// domains do not clash, and the announcements listing it apply. Without it, component
    /// ids use the nil page id and only announcements for `all` pages apply.
    pub id: Option<Uuid>,
}

// The public summary's OpenAPI mirror. These types are documentation only: previews serialize
// the domain value.

/// A component's state (design D10): from its monitor's health (`down` is `outage`;
/// `unknown`, `paused` and a missing monitor are `unknown`), raised by open manual incidents
/// (minor: at least `degraded`; major or critical: `outage`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ComponentStateDto {
    Operational,
    Degraded,
    Outage,
    Maintenance,
    Unknown,
}

/// How a day's bar looks (design D11), the first that applies: `no_data` (before the monitor
/// existed, or its creation is unknown here), `major_outage` (below 99 %), `partial_outage`
/// (any downtime), `degraded` (an incident without downtime), `maintenance` (only
/// maintenance), `operational`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum DayLevelDto {
    NoData,
    Operational,
    Degraded,
    Maintenance,
    PartialOutage,
    MajorOutage,
}

/// Where a listed incident stands; an automatic incident without an update is
/// `investigating`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublicIncidentStatusDto {
    Investigating,
    Identified,
    Monitoring,
    Resolved,
}

/// What an update was: the progress an opening or an update set, or the event itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublicUpdateStatusDto {
    Investigating,
    Identified,
    Monitoring,
    Resolved,
    Reopened,
    Scheduled,
    Cancelled,
}

/// A listed maintenance window's phase.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PublicPhaseDto {
    Scheduled,
    InProgress,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PublicPageDto {
    pub slug: String,
    pub title: String,
    /// `null` when the page has none.
    #[schema(required = true)]
    pub description: Option<String>,
    #[schema(required = true)]
    pub home_url: Option<String>,
    /// Days of uptime bars; 0: components carry no `uptime`.
    pub uptime_days: u16,
}

/// One UTC day of a component's bar.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UptimeDayDto {
    /// `YYYY-MM-DD`.
    #[schema(format = Date)]
    pub date: String,
    /// Up time over observed time (maintenance removed from both), rounded down to three
    /// decimals; `null` when nothing was observed.
    #[schema(minimum = 0, maximum = 100, required = true)]
    pub percent: Option<f64>,
    /// Downtime outside maintenance, in whole seconds.
    pub downtime_secs: u64,
    pub level: DayLevelDto,
}

/// A component's uptime from the replicated incident history (design D11): confirmed outages
/// of its monitor and manual incidents at major or critical impact, maintenance excluded.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UptimeDto {
    /// Over the whole window, computed like a day's.
    #[schema(minimum = 0, maximum = 100, required = true)]
    pub percent: Option<f64>,
    /// Oldest first, ending today (UTC), `uptime_days` of them.
    pub days: Vec<UptimeDayDto>,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PublicComponentDto {
    /// The public component id (16 hex digits).
    pub id: String,
    /// The display name.
    pub name: String,
    pub state: ComponentStateDto,
    /// Absent when the page shows no uptime.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uptime: Option<UptimeDto>,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PublicSectionDto {
    pub name: String,
    /// The worst of its components; `unknown` only when all are.
    pub state: ComponentStateDto,
    pub components: Vec<PublicComponentDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PublicUpdateDto {
    pub at: String,
    pub status: PublicUpdateStatusDto,
    /// The operator's message, if the update had one.
    #[schema(required = true)]
    pub message: Option<String>,
}

/// An incident the page lists: automatic (confirmed) or manual, not merged, affecting one of
/// its components.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PublicIncidentDto {
    pub id: Uuid,
    /// The operator's, or `"{display name} outage"` for an automatic incident.
    pub title: String,
    #[schema(required = true)]
    pub impact: Option<ImpactDto>,
    pub status: PublicIncidentStatusDto,
    pub started_at: String,
    /// `null` while it is open.
    #[schema(required = true)]
    pub resolved_at: Option<String>,
    /// Display names of this page's components it affects, in page order.
    pub components: Vec<String>,
    /// Newest first, at most 20.
    pub updates: Vec<PublicUpdateDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PublicIncidentsDto {
    /// Open, newest first, at most 50.
    pub active: Vec<PublicIncidentDto>,
    /// Resolved within 14 days, the most recently resolved first, at most 25.
    pub recent: Vec<PublicIncidentDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PublicMaintenanceDto {
    pub id: Uuid,
    pub title: String,
    pub phase: PublicPhaseDto,
    pub starts_at: String,
    pub ends_at: String,
    pub components: Vec<String>,
    /// Newest first, at most 20.
    pub updates: Vec<PublicUpdateDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PublicMaintenanceWindowsDto {
    /// In progress, by start, at most 20.
    pub active: Vec<PublicMaintenanceDto>,
    /// Starting within 7 days, soonest first, at most 20.
    pub upcoming: Vec<PublicMaintenanceDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PublicAnnouncementDto {
    pub id: Uuid,
    pub title: String,
    pub body: String,
    pub severity: SeverityDto,
    #[schema(required = true)]
    pub starts_at: Option<String>,
    #[schema(required = true)]
    pub ends_at: Option<String>,
    pub updated_at: String,
}

/// A status page's public summary (design D12): what its `summary.json` serves, byte for
/// byte. It carries display names and what an operator published, and nothing else: no
/// monitor ids, names or targets, probe messages, node ids, authors or acknowledgements, and
/// nothing that tells a draft or a conflicted page. Times are RFC 3339 in UTC with three
/// fractional digits.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PublicSummaryDto {
    pub page: PublicPageDto,
    pub overall: OverallStateDto,
    /// 16 hex digits: the digest of this summary without its uptime blocks and this field.
    pub status_etag: String,
    pub sections: Vec<PublicSectionDto>,
    pub incidents: PublicIncidentsDto,
    pub maintenance: PublicMaintenanceWindowsDto,
    /// Active and scoped to the page: critical first, then the latest start; at most 10.
    pub announcements: Vec<PublicAnnouncementDto>,
}
