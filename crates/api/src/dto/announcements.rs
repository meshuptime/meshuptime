//! Announcements (design §5). Everything the console shows is computed by the server: the
//! lifecycle state, page labels, problems, counts, filters, the order and the cap.

use super::maintenance::Instant;
use super::rfc3339;
use crate::ApiError;
use meshuptime_application::{
    AnnouncementFilter, AnnouncementOrder, AnnouncementProblem, AnnouncementProblemCode,
    AnnouncementView, AnnouncementsSummary, PageLabel,
};
use meshuptime_domain::ids::ConfigDocId;
use meshuptime_domain::status::{AnnouncementSpec, AnnouncementState, PageSelector, Severity};
use meshuptime_domain::time::TimestampMs;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum SeverityDto {
    Info,
    Warning,
    /// Listed first on a page.
    Critical,
}

impl From<SeverityDto> for Severity {
    fn from(s: SeverityDto) -> Self {
        match s {
            SeverityDto::Info => Severity::Info,
            SeverityDto::Warning => Severity::Warning,
            SeverityDto::Critical => Severity::Critical,
        }
    }
}

impl From<Severity> for SeverityDto {
    fn from(s: Severity) -> Self {
        match s {
            Severity::Info => SeverityDto::Info,
            Severity::Warning => SeverityDto::Warning,
            Severity::Critical => SeverityDto::Critical,
        }
    }
}

/// Where an announcement is in its life, at the time of the read on this node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum AnnouncementStateDto {
    /// Not published.
    Draft,
    /// Published, and `starts_at` is still ahead.
    Scheduled,
    /// Published and inside its window (or without one): pages show it.
    Active,
    /// Published, and `ends_at` has passed.
    Expired,
}

impl From<AnnouncementState> for AnnouncementStateDto {
    fn from(s: AnnouncementState) -> Self {
        match s {
            AnnouncementState::Draft => AnnouncementStateDto::Draft,
            AnnouncementState::Scheduled => AnnouncementStateDto::Scheduled,
            AnnouncementState::Active => AnnouncementStateDto::Active,
            AnnouncementState::Expired => AnnouncementStateDto::Expired,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AllPages {
    #[serde(rename = "all")]
    All,
}

/// Which pages show an announcement: the string `all` (every published page, including pages
/// created later), or a list of page ids.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PagesDto {
    All(AllPages),
    Only(Vec<Uuid>),
}

/// `pages`: `"all"`, or 1-20 distinct page ids.
fn pages_schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
    use utoipa::openapi::schema::{ArrayBuilder, ObjectBuilder, OneOfBuilder, Type};
    utoipa::openapi::RefOr::T(utoipa::openapi::schema::Schema::OneOf(
        OneOfBuilder::new()
            .item(
                ObjectBuilder::new()
                    .schema_type(Type::String)
                    .enum_values(Some(["all"]))
                    .description(Some("Every published page, including pages created later.")),
            )
            .item(
                ArrayBuilder::new()
                    .items(ObjectBuilder::new().schema_type(Type::String).format(Some(
                        utoipa::openapi::SchemaFormat::KnownFormat(
                            utoipa::openapi::KnownFormat::Uuid,
                        ),
                    )))
                    .min_items(Some(1))
                    .max_items(Some(20))
                    .unique_items(true)
                    .description(Some("Distinct live status pages.")),
            )
            .description(Some(
                "The string `all`, or 1-20 distinct ids of live status pages (422 at `pages.N` for \
one that is not).",
            ))
            .build(),
    ))
}

impl From<PagesDto> for PageSelector {
    fn from(p: PagesDto) -> Self {
        match p {
            PagesDto::All(_) => PageSelector::All,
            PagesDto::Only(ids) => {
                PageSelector::Only(ids.into_iter().map(ConfigDocId::from_uuid).collect())
            }
        }
    }
}

impl From<&PageSelector> for PagesDto {
    fn from(p: &PageSelector) -> Self {
        match p {
            PageSelector::All => PagesDto::All(AllPages::All),
            PageSelector::Only(ids) => {
                PagesDto::Only(ids.iter().map(ConfigDocId::as_uuid).collect())
            }
        }
    }
}

/// An announcement, as written by clients (POST and PUT replace it entirely). Its canonical
/// JSON is at most 4096 bytes: an announcement within every field's limits can still be too
/// big, which is one violation at `announcement` that says how big it is.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AnnouncementWrite {
    /// 1-120 characters without control characters.
    #[schema(min_length = 1, max_length = 120)]
    pub title: String,
    /// 1-2000 characters of plain text; line breaks allowed. Pages show it as paragraphs, with
    /// `http` and `https` addresses made into links; there is no Markdown and no HTML.
    #[schema(min_length = 1, max_length = 2000)]
    pub body: String,
    pub severity: SeverityDto,
    #[schema(schema_with = pages_schema)]
    pub pages: PagesDto,
    /// `false` makes the announcement a draft: shown nowhere.
    pub published: bool,
    /// Not shown before this time. Between 1970 and 3000.
    #[serde(default)]
    pub starts_at: Option<Instant>,
    /// Not shown from this time on: after `starts_at` when both are set, and at most 366 days
    /// after it.
    #[serde(default)]
    pub ends_at: Option<Instant>,
    /// Send notifications when it is first published (default false).
    #[serde(default)]
    pub notify: Option<bool>,
}

impl From<AnnouncementWrite> for AnnouncementSpec {
    fn from(w: AnnouncementWrite) -> Self {
        AnnouncementSpec {
            title: w.title,
            body: w.body,
            severity: w.severity.into(),
            pages: w.pages.into(),
            published: w.published,
            starts_at_ms: w.starts_at.map(Instant::millis),
            ends_at_ms: w.ends_at.map(Instant::millis),
            notify: w.notify.unwrap_or(false),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub enum AnnouncementProblemCodeDto {
    /// A listed page is deleted, or unknown on this node.
    #[serde(rename = "page-missing")]
    PageMissing,
}

/// Something wrong with an announcement that does not stop it being served.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct AnnouncementProblemDto {
    pub code: AnnouncementProblemCodeDto,
    /// The field it concerns, as in validation errors (`pages.1`).
    pub path: String,
    pub message: String,
}

impl From<&AnnouncementProblem> for AnnouncementProblemDto {
    fn from(p: &AnnouncementProblem) -> Self {
        AnnouncementProblemDto {
            code: match p.code {
                AnnouncementProblemCode::PageMissing => AnnouncementProblemCodeDto::PageMissing,
            },
            path: p.path.clone(),
            message: p.message.to_string(),
        }
    }
}

/// A page an announcement lists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct PageLabelDto {
    pub id: Uuid,
    pub slug: String,
    pub title: String,
}

impl From<&PageLabel> for PageLabelDto {
    fn from(l: &PageLabel) -> Self {
        PageLabelDto {
            id: l.id.as_uuid(),
            slug: l.slug.clone(),
            title: l.title.clone(),
        }
    }
}

/// An announcement as this node currently sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct AnnouncementResponse {
    pub id: Uuid,
    pub title: String,
    pub body: String,
    pub severity: SeverityDto,
    #[schema(schema_with = pages_schema)]
    pub pages: PagesDto,
    /// The listed pages that still exist, in the listed order (empty for `all`); `null` without
    /// `status_pages:read`.
    pub page_labels: Option<Vec<PageLabelDto>>,
    /// `false`: a draft.
    pub published: bool,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub notify: bool,
    pub state: AnnouncementStateDto,
    pub problems: Vec<AnnouncementProblemDto>,
    /// Identifies the current version: send it (as the quoted `ETag` header shows it, or
    /// bare) in `If-Match` to replace, expire or delete safely.
    pub etag: Uuid,
    pub created_at: String,
    pub updated_at: String,
    /// When the announcement notified its channels: the time of its first publication with
    /// `notify` on (edits, and turning `notify` on later, never notify again). `null` when it
    /// has not. Derived from its history, not from delivery: see the notifications listed
    /// with `announcement=<id>` for how they went.
    pub notified_at: Option<String>,
}

impl AnnouncementResponse {
    pub fn new(v: &AnnouncementView, show_page_labels: bool) -> Self {
        let at = |ms: Option<i64>| ms.map(|ms| rfc3339(TimestampMs(ms)));
        AnnouncementResponse {
            id: v.id.as_uuid(),
            title: v.spec.title.clone(),
            body: v.spec.body.clone(),
            severity: v.spec.severity.into(),
            pages: (&v.spec.pages).into(),
            page_labels: v
                .page_labels
                .as_ref()
                .filter(|_| show_page_labels)
                .map(|labels| labels.iter().map(Into::into).collect()),
            published: v.spec.published,
            starts_at: at(v.spec.starts_at_ms),
            ends_at: at(v.spec.ends_at_ms),
            notify: v.spec.notify,
            state: v.state.into(),
            problems: v.problems.iter().map(Into::into).collect(),
            etag: v.etag.as_uuid(),
            created_at: rfc3339(v.created_at),
            updated_at: rfc3339(v.updated_at),
            notified_at: v.notified_at.map(rfc3339),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct AnnouncementList {
    pub items: Vec<AnnouncementResponse>,
    /// Pass as `cursor`, with the same `order`, to get the next page; absent on the last page.
    pub next_cursor: Option<String>,
}

/// Counts over the live announcements this node sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct AnnouncementsSummaryResponse {
    pub total: u32,
    pub draft: u32,
    pub scheduled: u32,
    pub active: u32,
    pub expired: u32,
    /// Live announcements an install may have; creating one more is 409 `limit-reached`.
    pub max: u32,
}

fn count(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

impl From<AnnouncementsSummary> for AnnouncementsSummaryResponse {
    fn from(s: AnnouncementsSummary) -> Self {
        AnnouncementsSummaryResponse {
            total: count(s.total),
            draft: count(s.draft),
            scheduled: count(s.scheduled),
            active: count(s.active),
            expired: count(s.expired),
            max: count(s.max),
        }
    }
}

/// How a listing is ordered, by creation time and then id.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum AnnouncementOrderDto {
    /// Latest created first (default).
    #[default]
    Newest,
    Oldest,
}

impl From<AnnouncementOrderDto> for AnnouncementOrder {
    fn from(o: AnnouncementOrderDto) -> Self {
        match o {
            AnnouncementOrderDto::Newest => AnnouncementOrder::Newest,
            AnnouncementOrderDto::Oldest => AnnouncementOrder::Oldest,
        }
    }
}

fn parse_states(list: &str) -> Result<Vec<AnnouncementState>, ApiError> {
    list.split(',')
        .map(|s| match s {
            "draft" => Ok(AnnouncementState::Draft),
            "scheduled" => Ok(AnnouncementState::Scheduled),
            "active" => Ok(AnnouncementState::Active),
            "expired" => Ok(AnnouncementState::Expired),
            other => Err(ApiError::InvalidRequest(format!(
                "unknown state `{other}`; use draft, scheduled, active or expired, comma-separated"
            ))),
        })
        .collect()
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct ListAnnouncementsQuery {
    /// Page size, 1–200 (default 50).
    pub limit: Option<u32>,
    /// `next_cursor` from the previous page, listed in the same `order`.
    pub cursor: Option<String>,
    /// `newest` (default) or `oldest`, by creation time then id.
    pub order: Option<AnnouncementOrderDto>,
    /// Comma-separated states to list: `draft`, `scheduled`, `active`, `expired`. Default: all.
    pub state: Option<String>,
    /// Only announcements shown on this page: scoped to `all`, or listing it.
    pub page: Option<Uuid>,
}

impl ListAnnouncementsQuery {
    pub fn order(&self) -> AnnouncementOrder {
        self.order.unwrap_or_default().into()
    }

    pub fn filter(&self) -> Result<AnnouncementFilter, ApiError> {
        Ok(AnnouncementFilter {
            states: self
                .state
                .as_deref()
                .map(parse_states)
                .transpose()?
                .unwrap_or_default(),
            page: self.page.map(ConfigDocId::from_uuid),
        })
    }
}

#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct AnnouncementsSummaryQuery {
    /// Count only announcements shown on this page: scoped to `all`, or listing it.
    pub page: Option<Uuid>,
}
