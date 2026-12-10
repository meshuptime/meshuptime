//! The complete HTTP application: health, product API, OpenAPI and docs, with middleware.

use crate::handlers::{
    account, announcements, audit, auth, channels, events, health, incidents, maintenance, mesh,
    monitors, nodes, notifications, setup, status_pages, system, tokens, users,
};
use crate::{ApiError, AppState, apply_middleware, docs, openapi, with_limits};
use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::{HeaderName, HeaderValue};
use axum::routing::get;
use std::sync::Arc;
use tower_http::set_header::SetResponseHeaderLayer;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

/// Default body limit for monitor, incident, maintenance, channel and status page writes
/// (canonical specs are at most 4 KiB).
pub const MONITOR_BODY_LIMIT: usize = 16 * 1024;
pub const NODE_HEADER: &str = "x-meshuptime-node";

fn product_routes(monitor_body_limit: usize) -> OpenApiRouter<AppState> {
    let monitor_routes = OpenApiRouter::new()
        .routes(routes!(monitors::create_monitor, monitors::list_monitors))
        .routes(routes!(
            monitors::get_monitor,
            monitors::update_monitor,
            monitors::delete_monitor
        ))
        .routes(routes!(monitors::monitors_summary))
        .routes(routes!(monitors::monitor_history))
        .routes(routes!(health::health_page))
        .routes(routes!(health::monitor_health))
        .routes(routes!(health::get_monitor_schedule))
        .routes(routes!(health::monitor_observations))
        .routes(routes!(health::monitor_uptime))
        .routes(routes!(health::heartbeat_token))
        .routes(routes!(health::ping_post, health::ping_get))
        .routes(routes!(incidents::open_incident, incidents::list_incidents))
        .routes(routes!(incidents::incident_summary))
        .routes(routes!(incidents::get_incident))
        .routes(routes!(incidents::post_update))
        .routes(routes!(incidents::acknowledge_incident))
        .routes(routes!(incidents::resolve_incident))
        .routes(routes!(incidents::reopen_incident))
        .routes(routes!(maintenance::schedule_maintenance))
        .routes(routes!(maintenance::reschedule_maintenance))
        .routes(routes!(maintenance::cancel_maintenance))
        .routes(routes!(channels::create_channel, channels::list_channels))
        .routes(routes!(
            channels::get_channel,
            channels::replace_channel,
            channels::delete_channel
        ))
        .routes(routes!(channels::test_channel))
        .routes(routes!(notifications::list_notifications))
        .routes(routes!(notifications::retry_notification))
        .routes(routes!(
            status_pages::create_status_page,
            status_pages::list_status_pages
        ))
        .routes(routes!(status_pages::status_pages_summary))
        .routes(routes!(
            status_pages::get_status_page,
            status_pages::replace_status_page,
            status_pages::delete_status_page
        ))
        .routes(routes!(status_pages::preview_status_page))
        .routes(routes!(status_pages::preview_status_page_html))
        .routes(routes!(status_pages::preview_asset))
        .routes(routes!(status_pages::preview_status_page_draft))
        .routes(routes!(
            announcements::create_announcement,
            announcements::list_announcements
        ))
        .routes(routes!(announcements::announcements_summary))
        .routes(routes!(
            announcements::get_announcement,
            announcements::replace_announcement,
            announcements::delete_announcement
        ))
        .routes(routes!(announcements::expire_announcement))
        .layer(DefaultBodyLimit::max(monitor_body_limit));
    OpenApiRouter::new()
        .merge(monitor_routes)
        .routes(routes!(nodes::list_nodes))
        .routes(routes!(nodes::get_node))
        .routes(routes!(mesh::get_mesh))
        .routes(routes!(mesh::create_enrollment))
        .routes(routes!(mesh::revoke_node))
        .routes(routes!(system::get_system))
        .routes(routes!(system::get_health))
        .routes(routes!(auth::auth_config))
        .routes(routes!(auth::login_start))
        .routes(routes!(auth::login_finish))
        .routes(routes!(auth::enrollment_start))
        .routes(routes!(auth::enrollment_finish))
        .routes(routes!(setup::setup))
        .routes(routes!(auth::get_session))
        .routes(routes!(auth::logout))
        .routes(routes!(account::list_passkeys))
        .routes(routes!(account::register_start))
        .routes(routes!(account::register_finish))
        .routes(routes!(account::delete_passkey))
        .routes(routes!(account::list_tokens, account::create_token))
        .routes(routes!(account::delete_token))
        .routes(routes!(account::revoke_sessions))
        .routes(routes!(users::list_users, users::create_user))
        .routes(routes!(
            users::get_user,
            users::update_user,
            users::delete_user
        ))
        .routes(routes!(users::create_enrollment))
        .routes(routes!(users::list_user_passkeys))
        .routes(routes!(users::delete_user_passkey))
        .routes(routes!(users::revoke_user_sessions))
        .routes(routes!(tokens::list_tokens, tokens::create_cluster_token))
        .routes(routes!(tokens::get_token, tokens::revoke_token))
        .routes(routes!(audit::list_audit))
        .routes(routes!(events::events))
}

/// The complete OpenAPI document (deterministic; exported by `meshuptime openapi`).
pub fn openapi_doc() -> utoipa::openapi::OpenApi {
    let mut doc = openapi::routes::<AppState>().split_for_parts().1;
    doc.merge(product_routes(MONITOR_BODY_LIMIT).split_for_parts().1);
    openapi::finish(doc)
}

/// The OpenAPI document as committed in `openapi/openapi.json`: pretty JSON plus a newline.
pub fn openapi_json() -> String {
    let mut json = serde_json::to_string_pretty(&openapi_doc()).unwrap_or_default();
    json.push('\n');
    json
}

/// The application router. Product routes get the timeout, load shedding and concurrency
/// limit; health routes do not (an overloaded node must still answer its probes). Every
/// response carries `X-Meshuptime-Node`.
pub fn router(state: AppState) -> Router {
    let settings = state.settings.clone();
    let (health, mut doc) = openapi::routes::<AppState>().split_for_parts();
    let (product, product_doc) =
        product_routes(settings.monitor_body_limit_bytes).split_for_parts();
    doc.merge(product_doc);
    let doc = openapi::finish(doc);
    let json = Arc::new(serde_json::to_string(&doc).unwrap_or_default());
    let mut router = health.merge(with_limits(product, &settings)).route(
        "/openapi.json",
        get(move || {
            let json = json.clone();
            async move {
                (
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    json.as_str().to_owned(),
                )
            }
        }),
    );
    if state.docs_enabled {
        router = router.merge(docs::docs_router(doc));
    }
    let node = HeaderValue::from_str(&state.node_id.to_string()).ok();
    let router = apply_middleware(
        router
            .fallback(|| async { ApiError::NotFound })
            .with_state(state),
        &settings,
    );
    match node {
        Some(value) => router.layer(SetResponseHeaderLayer::overriding(
            HeaderName::from_static(NODE_HEADER),
            value,
        )),
        None => router,
    }
}
