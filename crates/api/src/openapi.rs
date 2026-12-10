//! The OpenAPI document is generated from the registered routes (spec §20).

use crate::dto::announcements::AnnouncementOrderDto;
use crate::dto::events::{
    AnnouncementChangedEvent, AnnouncementRemovedEvent, AnnouncementsReloadEvent, HealthEvent,
    HealthReloadEvent, IncidentChangedEvent, IncidentsReloadEvent, MeshLocalEvent, MeshMemberEvent,
    MonitorRemovedEvent, StatusPageChangedEvent, StatusPageRemovedEvent, StatusPagesReloadEvent,
};
use crate::dto::incidents::{IncidentKindDto, IncidentStateQuery};
use crate::dto::notifications::{ListOrderDto, NotificationStateDto};
use crate::dto::status_pages::{OverallStateDto, SortOrderDto, StatusPageSortDto};
use crate::health::{self, ReadinessProvider};
use crate::problem::{FieldError, Problem};
use axum::extract::FromRef;
use std::sync::Arc;
use utoipa::openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

#[derive(OpenApi)]
#[openapi(
    info(
        title = "meshuptime API",
        description = "Mesh-native uptime monitoring. Every node serves this API from its local replica: \
writes are accepted by the receiving node and replicate asynchronously, so other nodes may briefly return \
stale data or 404 for new resources (see docs/architecture/consistency-model.md).",
        license(name = "MIT OR Apache-2.0")
    ),
    modifiers(&SecurityAddon),
    // Query parameters name their enum schemas by reference, which nothing else registers;
    // nor does anything reference the event payloads (`GET /api/v1/events` streams them).
    components(schemas(
        Problem,
        FieldError,
        IncidentStateQuery,
        IncidentKindDto,
        NotificationStateDto,
        ListOrderDto,
        StatusPageSortDto,
        OverallStateDto,
        AnnouncementOrderDto,
        SortOrderDto,
        HealthEvent,
        MonitorRemovedEvent,
        HealthReloadEvent,
        IncidentChangedEvent,
        IncidentsReloadEvent,
        MeshMemberEvent,
        StatusPageChangedEvent, StatusPageRemovedEvent, StatusPagesReloadEvent,
        AnnouncementChangedEvent, AnnouncementRemovedEvent, AnnouncementsReloadEvent,
        MeshLocalEvent
    )),
    tags(
        (name = "health", description = "Liveness and readiness (public)"),
        (name = "monitors", description = "Monitor configuration, stored as immutable revisions"),
        (name = "incidents", description = "Automatic, manual and maintenance incidents, with their events and the people's actions on them"),
        (name = "maintenance", description = "Scheduling, moving and cancelling maintenance windows (read them as incidents)"),
        (name = "notification-channels", description = "Where notifications go; secrets are named by reference, never sent"),
        (name = "notifications", description = "Notifications and how their delivery stands"),
        (name = "status-pages", description = "Status pages: their configuration, conflicts, previews and live status"),
        (name = "announcements", description = "Announcements: notices that status pages show while they are active"),
        (name = "nodes", description = "Registered nodes and their observed liveness"),
        (name = "mesh", description = "This node's view of the mesh"),
        (name = "system", description = "Versions and detailed health of this node"),
        (name = "auth", description = "Passkey sign-in, enrollment and the current session"),
        (name = "account", description = "Your own passkeys, API tokens and sessions (browser session only)"),
        (name = "users", description = "User administration: roles, status, enrollment links, passkeys and sessions"),
        (name = "tokens", description = "Every API token, personal or cluster, for administrators"),
        (name = "audit", description = "Who did what to users and credentials"),
        (name = "events", description = "Live events from this node (Server-Sent Events)")
    )
)]
struct ApiDoc;

struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "bearer",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .description(Some(
                        "An API token or the operator's bootstrap token. A personal token (`mut_…`, \
see `/api/v1/account/tokens`) never does more than its owner's current role allows. A cluster \
token (`muc_…`, minted by an administrator at `/api/v1/tokens`) has no owner and exactly the \
scopes it was minted with. Neither kind can mint credentials.",
                    ))
                    .build(),
            ),
        );
        components.add_security_scheme(
            "session",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::with_description(
                crate::SESSION_COOKIE_SECURE,
                "Browser session from passkey sign-in (HttpOnly cookie; `meshuptime-session` when \
`auth.session.cookie_secure` is off). Requests other than GET/HEAD/OPTIONS must also send the \
session's CSRF token in `X-CSRF-Token` (from `GET /api/v1/auth/session`).",
            ))),
        );
    }
}

/// Every documented route, generic over the router state.
pub(crate) fn routes<S>() -> OpenApiRouter<S>
where
    S: Clone + Send + Sync + 'static,
    Arc<dyn ReadinessProvider>: FromRef<S>,
{
    OpenApiRouter::with_openapi(ApiDoc::openapi())
        .routes(routes!(health::livez))
        .routes(routes!(health::readyz))
}

/// Final touches applied to the generated document.
pub(crate) fn finish(mut doc: utoipa::openapi::OpenApi) -> utoipa::openapi::OpenApi {
    use utoipa::openapi::{Content, Header, Object, Ref, RefOr, ResponseBuilder, Type};
    const RESPONSE: &str = "PrincipalRateLimited";
    const DETAIL: &str = "This principal exhausted its configured request budget on this node";
    let retry = Header::new(Object::with_type(Type::Integer));
    let mut uses_limit = false;
    for path in doc.paths.paths.values_mut() {
        for op in [
            &mut path.get,
            &mut path.post,
            &mut path.put,
            &mut path.patch,
            &mut path.delete,
            &mut path.head,
            &mut path.options,
            &mut path.trace,
        ]
        .into_iter()
        .flatten()
        {
            if op.security.as_ref().is_none_or(|s| s.is_empty()) {
                continue;
            }
            uses_limit = true;
            let response = op
                .responses
                .responses
                .entry("429".into())
                .or_insert_with(|| Ref::from_response_name(RESPONSE).into());
            // Preserve route-specific refusals (setup attempts, passkeys, stream slots).
            if let RefOr::T(r) = response {
                r.description.push_str(&format!(". {DETAIL}."));
                r.headers
                    .entry("Retry-After".into())
                    .or_insert_with(|| retry.clone().into());
            }
        }
    }
    if uses_limit {
        doc.components
            .get_or_insert_with(Default::default)
            .responses
            .insert(
                RESPONSE.into(),
                ResponseBuilder::new()
                    .description(DETAIL)
                    .header("Retry-After", retry)
                    .content(
                        "application/problem+json",
                        Content::new(Some(Ref::from_schema_name("Problem"))),
                    )
                    .into(),
            );
    }
    doc.info.version = env!("CARGO_PKG_VERSION").to_string();
    doc
}
