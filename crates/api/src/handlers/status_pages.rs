use super::{context, page_limit};
use crate::dto::status_pages::{
    ListStatusPagesQuery, PreviewQuery, PublicSummaryDto, StatusPageList, StatusPageListItem,
    StatusPagePreview, StatusPageResponse, StatusPageWrite, StatusPagesSummaryResponse,
};
use crate::extract::{ApiJson, ApiPath, ApiQuery, if_match_id};
use crate::{ApiError, AppState, Auth, Problem, cursor};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use meshuptime_application::{PreviewLinks, StatusPageView};
use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::{ConfigDocEventId, ConfigDocId};

pub const STATUS_PAGES_ROUTE: &str = "/api/v1/status-pages";
pub const STATUS_PAGE_ROUTE: &str = "/api/v1/status-pages/{id}";

/// Monitor names are labels of monitors: only a caller who may read monitors sees them.
fn shows_monitor_names(auth: &Auth) -> bool {
    auth.principal.require(Scope::MonitorsRead).is_ok()
}

fn page_response(status: StatusCode, view: &StatusPageView, auth: &Auth) -> Response {
    let mut resp = (
        status,
        Json(StatusPageResponse::new(view, shows_monitor_names(auth))),
    )
        .into_response();
    if let Ok(tag) = HeaderValue::from_str(&format!("\"{}\"", view.etag)) {
        resp.headers_mut().insert(header::ETAG, tag);
    }
    resp
}

/// Create a status page.
#[utoipa::path(
    post,
    path = "/api/v1/status-pages",
    tag = "status-pages",
    description = "Creates a status page: its slug and domains, and the monitors it shows in sections, \
under display names. `public: false` makes it a draft, which the public listener never serves. The slug \
and every domain must be free among the live pages this node sees, drafts included (409 `slug-taken` or \
`domain-taken`, whose `detail` names the value), every monitor must be live here (422 at \
`sections.N.components.M.monitor_id`), and an install has at most 200 live pages (409 `limit-reached`; \
`max` in the summary). A 409 for a slug or domain lists every clashing value of the request, by its \
path, in `conflicts`. The response's `live` is `null` until this node's board has computed the page \
(about a second). The write is durable on this node when the response is sent and replicates to \
other nodes asynchronously; until then they return 404 for it. Send an `Idempotency-Key` to make retries \
safe: a retry with the same key and body returns the page as it is now, with status 200 and \
`Idempotent-Replayed: true`, on any node that has received it.",
    params(("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters")),
    request_body(content = StatusPageWrite, content_type = "application/json"),
    responses(
        (status = 201, description = "Created", body = StatusPageResponse,
            headers(("Location" = String, description = "URL of the page"), ("ETag" = String, description = "Quoted id of the current version"))),
        (status = 200, description = "Replay of an earlier request with the same Idempotency-Key", body = StatusPageResponse,
            headers(("Idempotent-Replayed" = String, description = "`true`"), ("Location" = String, description = "URL of the page"), ("ETag" = String, description = "Quoted id of the current version"))),
        (status = 400, description = "Malformed JSON or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `status_pages:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "`slug-taken` or `domain-taken` (the detail names the first clashing value; `conflicts` lists each with its path, `slug` or `domains.N`), or `limit-reached`", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid page (every violation, with its path; `page` when the page is too big), an unknown monitor, or Idempotency-Key reused with another body", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn create_status_page(
    auth: Auth,
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<StatusPageWrite>,
) -> Result<Response, ApiError> {
    let principal = auth.require(Scope::StatusPagesWrite)?;
    let ctx = context(&state, principal, &headers, "POST", STATUS_PAGES_ROUTE)?;
    let created = state.status_pages.create(&ctx, body.into()).await?;
    let mut resp = page_response(
        if created.created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        &created.view,
        &auth,
    );
    if let Ok(location) =
        HeaderValue::from_str(&format!("{STATUS_PAGES_ROUTE}/{}", created.view.id))
    {
        resp.headers_mut().insert(header::LOCATION, location);
    }
    if !created.created {
        resp.headers_mut()
            .insert("idempotent-replayed", HeaderValue::from_static("true"));
    }
    Ok(resp)
}

/// List status pages.
#[utoipa::path(
    get,
    path = "/api/v1/status-pages",
    tag = "status-pages",
    description = "Lists the live status pages from this node's replica; recent writes on other nodes may \
not be visible yet. Filter by `public`, `conflicted`, `problems`, `overall` (the state this node's \
board computed, `live.overall`: a page it has not computed yet matches none) and `q` (a \
case-insensitive substring of the slug or title); sort by `slug` (default), `title` (case-insensitive) or `updated`, `asc` or `desc` \
(default `asc`, `desc` for `updated`), the page id breaking ties. A cursor carries its sort and order: \
with another, it is 400. Follow `next_cursor` until it is absent.",
    params(ListStatusPagesQuery),
    responses(
        (status = 200, description = "A page of status pages", body = StatusPageList),
        (status = 400, description = "Invalid limit, cursor (or a cursor of another sort or order), filter or sort", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `status_pages:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn list_status_pages(
    auth: Auth,
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<ListStatusPagesQuery>,
) -> Result<Json<StatusPageList>, ApiError> {
    auth.require(Scope::StatusPagesRead)?;
    let limit = page_limit(query.limit)?;
    let filter = query.filter()?;
    let after = query
        .cursor
        .as_deref()
        .map(cursor::decode_status_page)
        .transpose()?;
    let (views, next) = state
        .status_pages
        .list(&filter, query.sort(), query.order(), after, limit as usize)
        .await?;
    Ok(Json(StatusPageList {
        items: views.iter().map(StatusPageListItem::from).collect(),
        next_cursor: next.as_ref().map(cursor::encode_status_page),
    }))
}

/// Count status pages.
#[utoipa::path(
    get,
    path = "/api/v1/status-pages/summary",
    tag = "status-pages",
    description = "Counts over the live status pages in this node's replica: all of them, published and \
drafts, those that lose a claim (`conflicted`) and those with problems, `max`, how many an install \
may have, and `by_overall`: the pages this node's board has computed, by overall state.",
    responses(
        (status = 200, description = "The counts", body = StatusPagesSummaryResponse),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `status_pages:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn status_pages_summary(
    auth: Auth,
    State(state): State<AppState>,
) -> Result<Json<StatusPagesSummaryResponse>, ApiError> {
    auth.require(Scope::StatusPagesRead)?;
    Ok(Json(state.status_pages.summary().await?.into()))
}

/// Get a status page.
#[utoipa::path(
    get,
    path = "/api/v1/status-pages/{id}",
    tag = "status-pages",
    description = "Returns the page as this node currently sees it, with its components' public ids and \
monitors (names need `monitors:read`), the claims it loses to another page (`conflicts`), its \
`problems`, its size against the 4096-byte limit, its public URLs, and `live`: the state this node's \
board computed for it (`null` until it has). Another node may briefly show an older version or 404 \
until replication catches up.",
    params(("id" = uuid::Uuid, Path, description = "Status page id")),
    responses(
        (status = 200, description = "The page", body = StatusPageResponse,
            headers(("ETag" = String, description = "Quoted id of the current version, for If-Match"))),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `status_pages:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node, or deleted", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn get_status_page(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<ConfigDocId>,
) -> Result<Response, ApiError> {
    auth.require(Scope::StatusPagesRead)?;
    let view = state.status_pages.get(id).await?;
    Ok(page_response(StatusCode::OK, &view, &auth))
}

/// Replace a status page.
#[utoipa::path(
    put,
    path = "/api/v1/status-pages/{id}",
    tag = "status-pages",
    description = "Replaces the page with a new version. The page keeps the slug and domains it owns; \
another page's are 409 as on create. `If-Match` is checked against this node's current version only: two \
nodes can accept concurrent edits, and every node then converges on the newer one. The write is durable \
on this node when the response is sent and replicates asynchronously.",
    params(
        ("id" = uuid::Uuid, Path, description = "Status page id"),
        ("If-Match" = Option<String>, Header, description = "Quoted id from ETag, or `*`"),
    ),
    request_body(content = StatusPageWrite, content_type = "application/json"),
    responses(
        (status = 200, description = "Updated", body = StatusPageResponse,
            headers(("ETag" = String, description = "Quoted id of the current version"))),
        (status = 400, description = "Malformed id, JSON or If-Match", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `status_pages:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node, or deleted", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "`slug-taken` or `domain-taken` (the detail names the first clashing value; `conflicts` lists each with its path, `slug` or `domains.N`)", body = Problem, content_type = "application/problem+json"),
        (status = 412, description = "If-Match does not name the current version", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid page, or an unknown monitor", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn replace_status_page(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<ConfigDocId>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<StatusPageWrite>,
) -> Result<Response, ApiError> {
    let principal = auth.require(Scope::StatusPagesWrite)?;
    let expected = if_match_id::<ConfigDocEventId>(&headers)?;
    let ctx = context(&state, principal, &headers, "PUT", STATUS_PAGE_ROUTE)?;
    let view = state
        .status_pages
        .replace(&ctx, id, body.into(), expected)
        .await?;
    Ok(page_response(StatusCode::OK, &view, &auth))
}

/// Delete a status page.
#[utoipa::path(
    delete,
    path = "/api/v1/status-pages/{id}",
    tag = "status-pages",
    description = "Deletes the page for good (its id is never reused) and releases its slug and domains at \
once. The write is durable on this node when the response is sent and replicates asynchronously.",
    params(
        ("id" = uuid::Uuid, Path, description = "Status page id"),
        ("If-Match" = Option<String>, Header, description = "Quoted id from ETag, or `*`"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, description = "Malformed id or If-Match", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `status_pages:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node, or already deleted", body = Problem, content_type = "application/problem+json"),
        (status = 412, description = "If-Match does not name the current version", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn delete_status_page(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<ConfigDocId>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let principal = auth.require(Scope::StatusPagesWrite)?;
    let expected = if_match_id::<ConfigDocEventId>(&headers)?;
    let ctx = context(&state, principal, &headers, "DELETE", STATUS_PAGE_ROUTE)?;
    state.status_pages.delete(&ctx, id, expected).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Preview a status page.
#[utoipa::path(
    get,
    path = "/api/v1/status-pages/{id}/preview",
    tag = "status-pages",
    description = "Returns the public summary the page would serve now, draft or conflicted alike: \
the value and the bytes its public `summary.json` serves. It is this node's board's snapshot of the \
page's current version, or, when the board has not computed that version yet (it does within about a \
second of a write here, a few seconds after one replicates), the summary computed for the request from \
the same sources. The board's snapshot is used whenever the page's version matches, so an announcement \
or incident written in the last board pass (about 1-2 seconds) may not show yet.",
    params(("id" = uuid::Uuid, Path, description = "Status page id")),
    responses(
        (status = 200, description = "The public summary", body = PublicSummaryDto),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `status_pages:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node, or deleted", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn preview_status_page(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<ConfigDocId>,
) -> Result<Response, ApiError> {
    auth.require(Scope::StatusPagesRead)?;
    let summary = state.status_pages.preview(id).await?;
    Ok(Json(&*summary).into_response())
}

/// Preview an unsaved status page.
#[utoipa::path(
    post,
    path = "/api/v1/status-pages/preview",
    tag = "status-pages",
    description = "Returns the public summary a page with this body would serve now, its `problems` \
and its `size`, and saves nothing. The body is validated as a create validates it (422 with every \
violation, unknown monitors included), but a slug or domain another live page owns is listed in \
`conflicts` instead of refused (409 on a write), and the page cap does not apply. With `id`, the \
preview is of an edit of that saved page (404 unless it is live here): it keeps the page's component \
ids, its own slug and domains do not clash, and announcements listing it apply. Without, component ids \
use the nil page id and only announcements for `all` pages apply. Needs `status_pages:write`, because it \
reads the live state of any monitor the body names.",
    params(PreviewQuery),
    request_body(content = StatusPageWrite, content_type = "application/json"),
    responses(
        (status = 200, description = "The preview", body = StatusPagePreview),
        (status = 400, description = "Malformed JSON or `id`", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `status_pages:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "`id` is unknown on this node, or deleted", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid page (every violation, with its path; `page` when the page is too big), or an unknown monitor", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn preview_status_page_draft(
    auth: Auth,
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<PreviewQuery>,
    ApiJson(body): ApiJson<StatusPageWrite>,
) -> Result<Json<StatusPagePreview>, ApiError> {
    auth.require(Scope::StatusPagesWrite)?;
    let preview = state
        .status_pages
        .preview_draft(body.into(), query.id.map(ConfigDocId::from_uuid))
        .await?;
    Ok(Json(preview.into()))
}

/// The HTML preview's CSP (design D23): the page's own, except that the console may frame it
/// from the same origin.
pub const PREVIEW_CSP: &str = "default-src 'none'; style-src 'self'; img-src 'self' data:; frame-ancestors 'self'; base-uri 'none'; form-action 'none'";
const PREVIEW_ASSETS_ROUTE: &str = "/api/v1/status-pages/assets";

/// A theme file's bytes (its content type says what it is).
pub struct ThemeFile;

impl utoipa::PartialSchema for ThemeFile {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::schema::Schema> {
        use utoipa::openapi::schema::{ObjectBuilder, Type};
        use utoipa::openapi::{KnownFormat, SchemaFormat};
        ObjectBuilder::new()
            .schema_type(Type::String)
            .format(Some(SchemaFormat::KnownFormat(KnownFormat::Binary)))
            .description(Some("The file's bytes"))
            .into()
    }
}

impl utoipa::ToSchema for ThemeFile {}

fn preview_headers(resp: &mut Response) {
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(PREVIEW_CSP),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
}

/// Preview a status page as HTML.
#[utoipa::path(
    get,
    path = "/api/v1/status-pages/{id}/preview.html",
    tag = "status-pages",
    description = "Returns the page as the public listener would render it now, in this node's theme, \
draft or conflicted alike, under a \"Preview — not published\" banner. It is rendered from the same \
summary as `GET /api/v1/status-pages/{id}/preview`. Its stylesheet and images come from \
`GET /api/v1/status-pages/assets/{version}/{file}` on this listener, and its JSON link is that JSON \
preview. The CSP allows framing from the same origin only (`frame-ancestors 'self'`), so the console \
can show it in an iframe; the page runs no script. Never cached (`no-store`).",
    params(("id" = uuid::Uuid, Path, description = "Status page id")),
    responses(
        (status = 200, description = "The page", body = String, content_type = "text/html; charset=utf-8",
            headers(("Content-Security-Policy" = String, description = "Only same-origin framing; no script"))),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `status_pages:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node, or deleted", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The theme could not render the page (the reason is logged and counted)", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn preview_status_page_html(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<ConfigDocId>,
) -> Result<Response, ApiError> {
    auth.require(Scope::StatusPagesRead)?;
    let summary = state.status_pages.preview(id).await?;
    let links = PreviewLinks {
        base: format!("{STATUS_PAGES_ROUTE}/{id}/preview.html"),
        summary_json: format!("{STATUS_PAGES_ROUTE}/{id}/preview"),
        assets: format!("{PREVIEW_ASSETS_ROUTE}/{}", state.renderer.theme_version()),
    };
    let html = state
        .renderer
        .render_preview(&summary, &links)
        .map_err(|_| ApiError::Internal)?;
    let mut resp = (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        html,
    )
        .into_response();
    preview_headers(&mut resp);
    Ok(resp)
}

/// A theme asset of the HTML preview.
#[utoipa::path(
    get,
    path = "/api/v1/status-pages/assets/{version}/{file}",
    tag = "status-pages",
    description = "Public. A file of this node's status page theme (a stylesheet, an image, a font), \
as the HTML preview links it. Only the current theme version is served, and its files never \
change, so they may be cached for a year. These are the files the public listener serves at \
`/_assets/{version}/{file}`; nothing here is private.",
    params(
        ("version" = String, Path, description = "The theme version (12 hex digits)"),
        ("file" = String, Path, description = "The asset's name"),
    ),
    responses(
        (status = 200, description = "The file, with its own content type (`text/css; charset=utf-8`, `image/svg+xml`, `image/png`, `font/woff2` …)", body = inline(ThemeFile), content_type = "application/octet-stream",
            headers(("Cache-Control" = String, description = "`public, max-age=31536000, immutable`"))),
        (status = 404, description = "Another theme version, or no such file", body = Problem, content_type = "application/problem+json"),
    )
)]
pub async fn preview_asset(
    State(state): State<AppState>,
    axum::extract::Path((version, file)): axum::extract::Path<(String, String)>,
) -> Result<Response, ApiError> {
    let asset = state
        .renderer
        .asset(&version, &file)
        .ok_or(ApiError::NotFound)?;
    let mut resp = (
        [
            (header::CONTENT_TYPE, asset.content_type),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        asset.bytes,
    )
        .into_response();
    preview_headers(&mut resp);
    Ok(resp)
}
