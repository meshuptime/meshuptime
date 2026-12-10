use super::{context, page_limit};
use crate::dto::notifications::{ListNotificationsQuery, NotificationPage, NotificationResponse};
use crate::extract::{ApiPath, ApiQuery};
use crate::{ApiError, AppState, Auth, Problem, cursor};
use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use meshuptime_application::{NotificationFilter, NotificationOrder};
use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::NotificationId;

pub const NOTIFICATION_RETRY_ROUTE: &str = "/api/v1/notifications/{id}/retry";

/// List notifications.
#[utoipa::path(
    get,
    path = "/api/v1/notifications",
    tag = "notifications",
    description = "Lists the notifications of the last 7 days with how their delivery stands, oldest first \
or, with `order=newest`, newest first (by creation time, then id). Filter by `state`, `channel`, \
`on` (the event, `test` for test sends) and `announcement` (the notifications of one announcement's \
publication). Read from this node's replica: a notification written or \
attempted elsewhere may not be visible yet. Follow `next_cursor` until it is absent, with the same \
`order` (a cursor from the other order is refused); a page can be shorter than `limit` only on the \
last page.",
    params(ListNotificationsQuery),
    responses(
        (status = 200, description = "A page of notifications", body = NotificationPage),
        (status = 400, description = "Invalid limit, cursor or filter", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `notifications:read`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn list_notifications(
    auth: Auth,
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<ListNotificationsQuery>,
) -> Result<Json<NotificationPage>, ApiError> {
    auth.require(Scope::NotificationsRead)?;
    let limit = page_limit(query.limit)?;
    let order = NotificationOrder::from(query.order.unwrap_or_default());
    let after = query
        .cursor
        .as_deref()
        .map(|c| cursor::decode_notification(c, order))
        .transpose()?;
    let (views, next) = state
        .notifications
        .list(
            NotificationFilter::from(&query),
            order,
            after,
            limit as usize,
        )
        .await?;
    Ok(Json(NotificationPage {
        items: views.iter().map(NotificationResponse::from).collect(),
        next_cursor: next.as_ref().map(|p| cursor::encode_notification(p, order)),
    }))
}

/// Retry a failed notification.
#[utoipa::path(
    post,
    path = "/api/v1/notifications/{id}/retry",
    tag = "notifications",
    description = "Requeues a notification whose delivery is `failed` or `dead`: delivery starts over with a \
fresh set of attempts. A requeued notification is picked up within about 5 minutes (the delivering \
nodes re-check settled notifications on their full rescan); it shows as `pending` straight away. The \
write is durable on this node when the response is sent and replicates asynchronously.",
    params(
        ("id" = String, Path, description = "Notification id (32 lowercase hexadecimal characters)"),
    ),
    responses(
        (status = 200, description = "Requeued", body = NotificationResponse),
        (status = 400, description = "Malformed id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Missing or invalid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Missing permission `notifications:write`, or a cookie request without a valid `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown on this node", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Delivery has not failed (`notification-not-failed`): it is pending, delivered or suppressed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Local storage unavailable, or write outcome unknown (see `resource_id`)", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn retry_notification(
    auth: Auth,
    State(state): State<AppState>,
    ApiPath(raw): ApiPath<String>,
    headers: HeaderMap,
) -> Result<Json<NotificationResponse>, ApiError> {
    let principal = auth.require(Scope::NotificationsWrite)?;
    let id = NotificationId::parse(&raw).map_err(|_| {
        ApiError::InvalidRequest(format!(
            "{raw:?} is not a valid notification id (32 lowercase hexadecimal characters)"
        ))
    })?;
    let ctx = context(
        &state,
        principal,
        &headers,
        "POST",
        NOTIFICATION_RETRY_ROUTE,
    )?;
    let view = state.notifications.retry(&ctx, &id).await?;
    Ok(Json(NotificationResponse::from(&view)))
}
