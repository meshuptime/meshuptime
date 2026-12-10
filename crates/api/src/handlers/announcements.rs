use super::{context, page_limit};
use crate::dto::announcements::{
    AnnouncementList, AnnouncementResponse, AnnouncementWrite, AnnouncementsSummaryQuery,
    AnnouncementsSummaryResponse, ListAnnouncementsQuery,
};
use crate::extract::{ApiJson, ApiPath, ApiQuery, if_match_id};
use crate::{ApiError, AppState, Auth, Problem, cursor};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use meshuptime_application::AnnouncementView;
use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::{ConfigDocEventId, ConfigDocId};

pub const ANNOUNCEMENTS_ROUTE: &str = "/api/v1/announcements";
pub const ANNOUNCEMENT_ROUTE: &str = "/api/v1/announcements/{id}";
pub const ANNOUNCEMENT_EXPIRE_ROUTE: &str = "/api/v1/announcements/{id}/expire";

/// Page labels are labels of pages: only a caller who may read pages sees them.
fn shows_page_labels(auth: &Auth) -> bool {
    auth.principal.require(Scope::StatusPagesRead).is_ok()
}

fn announcement_response(status: StatusCode, view: &AnnouncementView, auth: &Auth) -> Response {
    let mut resp = (
        status,
        Json(AnnouncementResponse::new(view, shows_page_labels(auth))),
    )
        .into_response();
    if let Ok(tag) = HeaderValue::from_str(&format!("\"{}\"", view.etag)) {
        resp.headers_mut().insert(header::ETAG, tag);
    }
    resp
}

/// Create an announcement.
#[utoipa::path(
    post,
    path = "/api/v1/announcements",
    tag = "announcements",
    description = "Creates an announcement: a notice that status pages show while it is active. It is \
scoped to `all` pages or to a list of live pages (422 at `pages.N` for one that is not), and has an \
optional window (`starts_at`, `ends_at`). `published: false` makes it a draft, shown nowhere. An install \
has at most 500 live announcements, expired ones included until they are deleted (409 `limit-reached`; \
`max` in the summary). The write is durable on this node when the response is sent and replicates to \
other nodes asynchronously; until then they return 404 for it. Send an `Idempotency-Key` to make retries \
safe: a retry with the same key and body returns the announcement as it is now, with status 200 and \
`Idempotent-Replayed: true`, on any node that has received it.",
    params(("Idempotency-Key" = Option<String>, Header, description = "1-255 visible ASCII characters")),
    request_body(content = AnnouncementWrite, content_type = "application/json"),
    responses(
        (status = 201, description = "Created", body = AnnouncementResponse,
            headers(("Location" = String, description = "URL of the announcement"), ("ETag" = String, description = "Quoted id of the current version"))),
        (status = 200, description = "Replay of an earlier request with the same Idempotency-Key", body = AnnouncementResponse,
            headers(("Idempotent-Replayed" = String, description = "`true`"), ("Location" = String, description = "URL of the announcement"), ("ETag" = String, description = "Quoted id of the current version"))),
        (status = 400, description = "Malformed JSON or Idempotency-Key", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `announcements:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "`limit-reached`: the install has 500 live announcements", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid announcement (every violation, with its path; `announcement` when it is too big), an unknown page, or Idempotency-Key reused with another body", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn create_announcement(
    auth: Auth,
    State(state): State<AppState>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<AnnouncementWrite>,
) -> Result<Response, ApiError> {
    let principal = auth.require(Scope::AnnouncementsWrite)?;
    let ctx = context(&state, principal, &headers, "POST", ANNOUNCEMENTS_ROUTE)?;
    let created = state
        .announcements
        .create(&ctx, body.into(), shows_page_labels(&auth))
        .await?;
    let mut resp = announcement_response(
        if created.created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        &created.view,
        &auth,
    );
    if let Ok(location) =
        HeaderValue::from_str(&format!("{ANNOUNCEMENTS_ROUTE}/{}", created.view.id))
    {
        resp.headers_mut().insert(header::LOCATION, location);
    }
    if !created.created {
        resp.headers_mut()
            .insert("idempotent-replayed", HeaderValue::from_static("true"));
    }
    Ok(resp)
}

/// List announcements.
#[utoipa::path(
    get,
    path = "/api/v1/announcements",
    tag = "announcements",
    description = "Lists the live announcements from this node's replica; recent writes on other nodes may \
not be visible yet. Filter by `state` (comma-separated: `draft`, `scheduled`, `active`, `expired`, computed \
at read time from the node's clock) and `page` (those a page shows: scoped to `all` or listing it). \
Ordered by creation time then id, `newest` first by default; a cursor carries its order, and with the \
other order it is 400. Follow `next_cursor` until it is absent.",
    params(ListAnnouncementsQuery),
    responses(
        (status = 200, description = "A page of announcements", body = AnnouncementList),
        (status = 400, description = "Invalid limit, cursor (or a cursor of another order), state or page", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `announcements:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn list_announcements(
    auth: Auth,
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<ListAnnouncementsQuery>,
) -> Result<Json<AnnouncementList>, ApiError> {
    auth.require(Scope::AnnouncementsRead)?;
    let limit = page_limit(query.limit)?;
    let filter = query.filter()?;
    let after = query
        .cursor
        .as_deref()
        .map(cursor::decode_announcement)
        .transpose()?;
    let (views, next) = state
        .announcements
        .list(
            &filter,
            query.order(),
            after,
            limit as usize,
            shows_page_labels(&auth),
        )
        .await?;
    Ok(Json(AnnouncementList {
        items: views
            .iter()
            .map(|v| AnnouncementResponse::new(v, shows_page_labels(&auth)))
            .collect(),
        next_cursor: next.as_ref().map(cursor::encode_announcement),
    }))
}

/// Count announcements.
#[utoipa::path(
    get,
    path = "/api/v1/announcements/summary",
    tag = "announcements",
    description = "Counts over the live announcements in this node's replica, by state at read time: all of \
them (`total`), drafts, scheduled, active and expired, and `max`, how many an install may have. With \
`page`, only those that page shows.",
    params(AnnouncementsSummaryQuery),
    responses(
        (status = 200, description = "The counts", body = AnnouncementsSummaryResponse),
        (status = 400, description = "Malformed page", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `announcements:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn announcements_summary(
    auth: Auth,
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<AnnouncementsSummaryQuery>,
) -> Result<Json<AnnouncementsSummaryResponse>, ApiError> {
    auth.require(Scope::AnnouncementsRead)?;
    let page = query.page.map(ConfigDocId::from_uuid);
    Ok(Json(state.announcements.summary(page).await?.into()))
}

/// Get an announcement.
#[utoipa::path(
    get,
    path = "/api/v1/announcements/{id}",
    tag = "announcements",
    description = "Returns the announcement as this node currently sees it, with its state now, the labels \
of the pages it lists (`page_labels`, which need `status_pages:read`) and its `problems` (a listed page \
deleted since). Another node may briefly show an older version or 404 until replication catches up.",
    params(("id" = uuid::Uuid, Path, description = "Announcement id")),
    responses(
        (status = 200, description = "The announcement", body = AnnouncementResponse,
            headers(("ETag" = String, description = "Quoted id of the current version, for If-Match"))),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `announcements:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node, deleted, or the id of something that is not an announcement", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn get_announcement(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<ConfigDocId>,
) -> Result<Response, ApiError> {
    auth.require(Scope::AnnouncementsRead)?;
    let view = state
        .announcements
        .get(id, shows_page_labels(&auth))
        .await?;
    Ok(announcement_response(StatusCode::OK, &view, &auth))
}

/// Replace an announcement.
#[utoipa::path(
    put,
    path = "/api/v1/announcements/{id}",
    tag = "announcements",
    description = "Replaces the announcement with a new version; an edit has no timeline of its own. \
Listed pages must be live (422 at `pages.N`), whatever the announcement's state. `If-Match` is checked \
against this node's current version only: two nodes can accept concurrent edits, and every node then \
converges on the newer one. The write is durable on this node when the response is sent and replicates \
asynchronously.",
    params(
        ("id" = uuid::Uuid, Path, description = "Announcement id"),
        ("If-Match" = Option<String>, Header, description = "Quoted id from ETag, or `*`"),
    ),
    request_body(content = AnnouncementWrite, content_type = "application/json"),
    responses(
        (status = 200, description = "Updated", body = AnnouncementResponse,
            headers(("ETag" = String, description = "Quoted id of the current version"))),
        (status = 400, description = "Malformed id, JSON or If-Match", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `announcements:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node, deleted, or the id of something that is not an announcement", body = Problem, content_type = "application/problem+json"),
        (status = 412, description = "If-Match does not name the current version", body = Problem, content_type = "application/problem+json"),
        (status = 413, description = "Body larger than 16 KiB", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid announcement, or an unknown page", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn replace_announcement(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<ConfigDocId>,
    headers: HeaderMap,
    ApiJson(body): ApiJson<AnnouncementWrite>,
) -> Result<Response, ApiError> {
    let principal = auth.require(Scope::AnnouncementsWrite)?;
    let expected = if_match_id::<ConfigDocEventId>(&headers)?;
    let ctx = context(&state, principal, &headers, "PUT", ANNOUNCEMENT_ROUTE)?;
    let view = state
        .announcements
        .replace(&ctx, id, body.into(), expected, shows_page_labels(&auth))
        .await?;
    Ok(announcement_response(StatusCode::OK, &view, &auth))
}

/// Delete an announcement.
#[utoipa::path(
    delete,
    path = "/api/v1/announcements/{id}",
    tag = "announcements",
    description = "Deletes the announcement for good (its id is never reused), in any state. The write is \
durable on this node when the response is sent and replicates asynchronously.",
    params(
        ("id" = uuid::Uuid, Path, description = "Announcement id"),
        ("If-Match" = Option<String>, Header, description = "Quoted id from ETag, or `*`"),
    ),
    responses(
        (status = 204, description = "Deleted"),
        (status = 400, description = "Malformed id or If-Match", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `announcements:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node, already deleted, or the id of something that is not an announcement", body = Problem, content_type = "application/problem+json"),
        (status = 412, description = "If-Match does not name the current version", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn delete_announcement(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<ConfigDocId>,
    headers: HeaderMap,
) -> Result<StatusCode, ApiError> {
    let principal = auth.require(Scope::AnnouncementsWrite)?;
    let expected = if_match_id::<ConfigDocEventId>(&headers)?;
    let ctx = context(&state, principal, &headers, "DELETE", ANNOUNCEMENT_ROUTE)?;
    state.announcements.delete(&ctx, id, expected).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Expire an announcement.
#[utoipa::path(
    post,
    path = "/api/v1/announcements/{id}/expire",
    tag = "announcements",
    description = "Ends a scheduled or active announcement now, by this server's clock: `ends_at` becomes \
the current time, and a `starts_at` that would leave no valid window (still ahead, at this moment, or \
more than 366 days back) is cleared. Clients never send a time. It changes only the window, so pages \
deleted since do not stop it. A draft or an expired announcement is 409 `announcement-not-live`. \
With `If-Match`, a version that is not the current one on this node is 412. Without it, a write that \
lands during the expiry is read again (a few times) and the expiry still goes through, unless it ended \
the announcement first (409). If other writes keep landing first through every retry, the answer is 503 \
`document-busy` with `Retry-After`, never 412, since no version was sent; retry.",
    params(
        ("id" = uuid::Uuid, Path, description = "Announcement id"),
        ("If-Match" = Option<String>, Header, description = "Quoted id from ETag, or `*`"),
    ),
    responses(
        (status = 200, description = "Expired", body = AnnouncementResponse,
            headers(("ETag" = String, description = "Quoted id of the current version"))),
        (status = 400, description = "Malformed id or If-Match", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `announcements:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node, deleted, or the id of something that is not an announcement", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "`announcement-not-live`: a draft or an expired announcement", body = Problem, content_type = "application/problem+json"),
        (status = 412, description = "`If-Match` was sent and does not name the current version", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, write outcome unknown (see `resource_id`), or `document-busy`: writes kept landing first through every retry (`Retry-After`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn expire_announcement(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(id): ApiPath<ConfigDocId>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let principal = auth.require(Scope::AnnouncementsWrite)?;
    let expected = if_match_id::<ConfigDocEventId>(&headers)?;
    let ctx = context(
        &state,
        principal,
        &headers,
        "POST",
        ANNOUNCEMENT_EXPIRE_ROUTE,
    )?;
    let view = state
        .announcements
        .expire(&ctx, id, expected, shows_page_labels(&auth))
        .await?;
    Ok(announcement_response(StatusCode::OK, &view, &auth))
}
