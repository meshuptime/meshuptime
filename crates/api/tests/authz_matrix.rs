#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every operation's authorization rule, checked for every kind of caller.
//!
//! A denial is 401 `unauthorized` or any 403. Other statuses (400, 404, 409, 422, 429, a 401
//! `sign-in-failed` …) mean the caller got past authorization; the bodies below are valid
//! enough to reach it.

mod common;

use axum::extract::ConnectInfo;
use axum::http::StatusCode;
use common::*;
use meshuptime_api::openapi_doc;
use meshuptime_domain::auth::{PermissionSet, Role, Scope};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr};

#[derive(Clone, Copy, Debug)]
enum Rule {
    /// Anyone; never denied.
    Public,
    /// Any authenticated caller.
    AnyPrincipal,
    /// The scope, from any kind of caller.
    Scoped(Scope),
    /// Every one of the scopes; 403 `forbidden` without one of them.
    AllOf(&'static [Scope]),
    /// At least one of the scopes; 403 `forbidden` without any.
    AnyOf(&'static [Scope]),
    /// The scope, from a browser session or the bootstrap token: the operation mints a
    /// credential, so API tokens get 403 (`session-required` when they hold the scope).
    Minting(Scope),
    /// A browser session (account self-service): tokens and bootstrap get `session-required`.
    SessionOnly,
    /// The bootstrap token only (first-run setup): 401 `bootstrap-invalid` without a credential,
    /// 403 `forbidden` for every other kind of caller.
    BootstrapOnly,
}

const ID: &str = "00000000-0000-7000-8000-0000000000aa";
const ID2: &str = "00000000-0000-7000-8000-0000000000bb";

struct Row {
    method: &'static str,
    path: &'static str,
    /// Appended to the path (`?…`): one operation can have a row per query.
    query: &'static str,
    rule: Rule,
    body: Option<Value>,
}

fn row(method: &'static str, path: &'static str, rule: Rule) -> Row {
    Row {
        method,
        path,
        query: "",
        rule,
        body: None,
    }
}

fn with_query(method: &'static str, path: &'static str, query: &'static str, rule: Rule) -> Row {
    Row {
        query,
        ..row(method, path, rule)
    }
}

fn with_body(method: &'static str, path: &'static str, rule: Rule, body: Value) -> Row {
    Row {
        body: Some(body),
        ..row(method, path, rule)
    }
}

fn window() -> Value {
    json!({"title": "matrix", "monitors": [ID],
        "starts_at": "2999-01-01T00:00:00Z", "ends_at": "2999-01-01T01:00:00Z"})
}

fn channel() -> Value {
    json!({"name": "matrix", "target": {"type": "slack", "url_ref": "matrix"}, "monitors": "all"})
}

fn status_page() -> Value {
    json!({"slug": "matrix", "title": "Matrix", "public": true,
        "sections": [{"name": "s", "components": [{"monitor_id": ID, "name": "c"}]}]})
}

fn announcement() -> Value {
    json!({"title": "matrix", "body": "matrix", "severity": "info", "pages": "all", "published": true})
}

fn table() -> Vec<Row> {
    use Rule::*;
    let ceremony = json!({"ceremony_id": "unknown-ceremony", "credential": {}});
    vec![
        row("GET", "/livez", Public),
        row("GET", "/readyz", Public),
        row("GET", "/api/v1/auth/config", Public),
        row("POST", "/api/v1/auth/passkey/login/start", Public),
        with_body(
            "POST",
            "/api/v1/auth/passkey/login/finish",
            Public,
            ceremony.clone(),
        ),
        with_body(
            "POST",
            "/api/v1/auth/enrollment/start",
            Public,
            json!({"token": "mue_00000000000000000000000000000000_AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA"}),
        ),
        with_body(
            "POST",
            "/api/v1/auth/enrollment/finish",
            Public,
            json!({"ceremony_id": "unknown-ceremony", "credential": {}, "passkey_name": "key"}),
        ),
        with_body(
            "POST",
            "/api/v1/setup",
            BootstrapOnly,
            json!({"username": "matrix-setup"}),
        ),
        row("GET", "/api/v1/heartbeats/{token}", Public),
        row("POST", "/api/v1/heartbeats/{token}", Public),
        row("GET", "/api/v1/auth/session", AnyPrincipal),
        row("POST", "/api/v1/auth/logout", SessionOnly),
        row("GET", "/api/v1/account/passkeys", SessionOnly),
        row(
            "POST",
            "/api/v1/account/passkeys/register/start",
            SessionOnly,
        ),
        with_body(
            "POST",
            "/api/v1/account/passkeys/register/finish",
            SessionOnly,
            json!({"ceremony_id": "unknown-ceremony", "credential": {}, "name": "key"}),
        ),
        row("DELETE", "/api/v1/account/passkeys/{id}", SessionOnly),
        row("POST", "/api/v1/account/sessions/revoke", SessionOnly),
        row("GET", "/api/v1/account/tokens", SessionOnly),
        with_body(
            "POST",
            "/api/v1/account/tokens",
            SessionOnly,
            json!({"name": "matrix", "scopes": ["monitors:read"]}),
        ),
        row("DELETE", "/api/v1/account/tokens/{id}", SessionOnly),
        row("GET", "/api/v1/mesh", Scoped(Scope::MeshRead)),
        with_body(
            "POST",
            "/api/v1/mesh/enrollments",
            Minting(Scope::MeshWrite),
            json!({"name": "matrix-node"}),
        ),
        with_body(
            "POST",
            "/api/v1/mesh/nodes/{id}/revoke",
            Scoped(Scope::MeshWrite),
            json!({"reason": "matrix"}),
        ),
        row("GET", "/api/v1/monitors", Scoped(Scope::MonitorsRead)),
        with_body(
            "POST",
            "/api/v1/monitors",
            Scoped(Scope::MonitorsWrite),
            monitor("matrix"),
        ),
        row("GET", "/api/v1/monitors/{id}", Scoped(Scope::MonitorsRead)),
        with_body(
            "PUT",
            "/api/v1/monitors/{id}",
            Scoped(Scope::MonitorsWrite),
            monitor("matrix"),
        ),
        row(
            "DELETE",
            "/api/v1/monitors/{id}",
            Scoped(Scope::MonitorsWrite),
        ),
        row(
            "GET",
            "/api/v1/monitors/{id}/revisions",
            Scoped(Scope::MonitorsRead),
        ),
        row(
            "GET",
            "/api/v1/monitors/health",
            Scoped(Scope::MonitorsRead),
        ),
        row(
            "GET",
            "/api/v1/monitors/summary",
            Scoped(Scope::MonitorsRead),
        ),
        row(
            "GET",
            "/api/v1/monitors/{id}/health",
            Scoped(Scope::MonitorsRead),
        ),
        row(
            "GET",
            "/api/v1/monitors/{id}/schedule",
            Scoped(Scope::MonitorsRead),
        ),
        row(
            "GET",
            "/api/v1/monitors/{id}/observations",
            Scoped(Scope::MonitorsRead),
        ),
        row(
            "GET",
            "/api/v1/monitors/{id}/uptime",
            Scoped(Scope::MonitorsRead),
        ),
        row(
            "POST",
            "/api/v1/monitors/{id}/heartbeat-token",
            Scoped(Scope::MonitorsWrite),
        ),
        row("GET", "/api/v1/incidents", Scoped(Scope::IncidentsRead)),
        with_body(
            "POST",
            "/api/v1/incidents",
            Scoped(Scope::IncidentsWrite),
            json!({"title": "matrix", "impact": "minor", "monitors": [ID]}),
        ),
        row(
            "GET",
            "/api/v1/incidents/summary",
            Scoped(Scope::IncidentsRead),
        ),
        row(
            "GET",
            "/api/v1/incidents/{id}",
            Scoped(Scope::IncidentsRead),
        ),
        with_body(
            "POST",
            "/api/v1/incidents/{id}/updates",
            Scoped(Scope::IncidentsWrite),
            json!({"progress": "monitoring", "message": "matrix"}),
        ),
        row(
            "POST",
            "/api/v1/incidents/{id}/acknowledge",
            Scoped(Scope::IncidentsWrite),
        ),
        row(
            "POST",
            "/api/v1/incidents/{id}/resolve",
            Scoped(Scope::IncidentsWrite),
        ),
        row(
            "POST",
            "/api/v1/incidents/{id}/reopen",
            Scoped(Scope::IncidentsWrite),
        ),
        with_body(
            "POST",
            "/api/v1/maintenance",
            Scoped(Scope::IncidentsWrite),
            window(),
        ),
        with_body(
            "PUT",
            "/api/v1/maintenance/{id}",
            Scoped(Scope::IncidentsWrite),
            window(),
        ),
        row(
            "POST",
            "/api/v1/maintenance/{id}/cancel",
            Scoped(Scope::IncidentsWrite),
        ),
        row(
            "GET",
            "/api/v1/notification-channels",
            Scoped(Scope::NotificationsRead),
        ),
        with_body(
            "POST",
            "/api/v1/notification-channels",
            Scoped(Scope::NotificationsWrite),
            channel(),
        ),
        row(
            "GET",
            "/api/v1/notification-channels/{id}",
            Scoped(Scope::NotificationsRead),
        ),
        with_body(
            "PUT",
            "/api/v1/notification-channels/{id}",
            Scoped(Scope::NotificationsWrite),
            channel(),
        ),
        row(
            "DELETE",
            "/api/v1/notification-channels/{id}",
            Scoped(Scope::NotificationsWrite),
        ),
        row(
            "POST",
            "/api/v1/notification-channels/{id}/test",
            Scoped(Scope::NotificationsWrite),
        ),
        row(
            "GET",
            "/api/v1/notifications",
            Scoped(Scope::NotificationsRead),
        ),
        row(
            "POST",
            "/api/v1/notifications/{id}/retry",
            Scoped(Scope::NotificationsWrite),
        ),
        row(
            "GET",
            "/api/v1/status-pages",
            Scoped(Scope::StatusPagesRead),
        ),
        with_body(
            "POST",
            "/api/v1/status-pages",
            Scoped(Scope::StatusPagesWrite),
            status_page(),
        ),
        row(
            "GET",
            "/api/v1/status-pages/summary",
            Scoped(Scope::StatusPagesRead),
        ),
        row(
            "GET",
            "/api/v1/status-pages/{id}",
            Scoped(Scope::StatusPagesRead),
        ),
        with_body(
            "PUT",
            "/api/v1/status-pages/{id}",
            Scoped(Scope::StatusPagesWrite),
            status_page(),
        ),
        row(
            "DELETE",
            "/api/v1/status-pages/{id}",
            Scoped(Scope::StatusPagesWrite),
        ),
        row(
            "GET",
            "/api/v1/status-pages/{id}/preview",
            Scoped(Scope::StatusPagesRead),
        ),
        row(
            "GET",
            "/api/v1/status-pages/{id}/preview.html",
            Scoped(Scope::StatusPagesRead),
        ),
        // The public theme's files, for the HTML preview.
        row(
            "GET",
            "/api/v1/status-pages/assets/{version}/{file}",
            Public,
        ),
        // Reads any monitor's live state: write, like the editor that sends it.
        with_body(
            "POST",
            "/api/v1/status-pages/preview",
            Scoped(Scope::StatusPagesWrite),
            status_page(),
        ),
        row(
            "GET",
            "/api/v1/announcements",
            Scoped(Scope::AnnouncementsRead),
        ),
        with_body(
            "POST",
            "/api/v1/announcements",
            Scoped(Scope::AnnouncementsWrite),
            announcement(),
        ),
        row(
            "GET",
            "/api/v1/announcements/summary",
            Scoped(Scope::AnnouncementsRead),
        ),
        row(
            "GET",
            "/api/v1/announcements/{id}",
            Scoped(Scope::AnnouncementsRead),
        ),
        with_body(
            "PUT",
            "/api/v1/announcements/{id}",
            Scoped(Scope::AnnouncementsWrite),
            announcement(),
        ),
        row(
            "DELETE",
            "/api/v1/announcements/{id}",
            Scoped(Scope::AnnouncementsWrite),
        ),
        row(
            "POST",
            "/api/v1/announcements/{id}/expire",
            Scoped(Scope::AnnouncementsWrite),
        ),
        row("GET", "/api/v1/nodes", Scoped(Scope::NodesRead)),
        row("GET", "/api/v1/nodes/{id}", Scoped(Scope::NodesRead)),
        row("GET", "/api/v1/system", Scoped(Scope::SystemRead)),
        row("GET", "/api/v1/system/health", Scoped(Scope::SystemRead)),
        row("GET", "/api/v1/users", Scoped(Scope::UsersRead)),
        with_body(
            "POST",
            "/api/v1/users",
            Minting(Scope::UsersWrite),
            json!({"username": "matrix-user", "role": "viewer"}),
        ),
        row("GET", "/api/v1/users/{id}", Scoped(Scope::UsersRead)),
        with_body(
            "PATCH",
            "/api/v1/users/{id}",
            Scoped(Scope::UsersWrite),
            json!({"display_name": "Matrix"}),
        ),
        row("DELETE", "/api/v1/users/{id}", Scoped(Scope::UsersWrite)),
        row(
            "POST",
            "/api/v1/users/{id}/enrollments",
            Minting(Scope::UsersWrite),
        ),
        row(
            "GET",
            "/api/v1/users/{id}/passkeys",
            Scoped(Scope::UsersRead),
        ),
        row(
            "DELETE",
            "/api/v1/users/{id}/passkeys/{passkey_id}",
            Scoped(Scope::UsersWrite),
        ),
        row(
            "POST",
            "/api/v1/users/{id}/sessions/revoke",
            Scoped(Scope::UsersWrite),
        ),
        row("GET", "/api/v1/tokens", Scoped(Scope::TokensRead)),
        with_body(
            "POST",
            "/api/v1/tokens",
            Minting(Scope::TokensWrite),
            json!({"name": "matrix", "scopes": ["monitors:read"]}),
        ),
        row("GET", "/api/v1/tokens/{id}", Scoped(Scope::TokensRead)),
        row("DELETE", "/api/v1/tokens/{id}", Scoped(Scope::TokensWrite)),
        row("GET", "/api/v1/audit-events", Scoped(Scope::AuditRead)),
        // Live events: each topic needs its read scope; without `topics`, any one of them.
        with_query(
            "GET",
            "/api/v1/events",
            "topics=health",
            Scoped(Scope::MonitorsRead),
        ),
        with_query(
            "GET",
            "/api/v1/events",
            "topics=incidents",
            Scoped(Scope::IncidentsRead),
        ),
        with_query(
            "GET",
            "/api/v1/events",
            "topics=mesh",
            Scoped(Scope::MeshRead),
        ),
        with_query(
            "GET",
            "/api/v1/events",
            "topics=health,incidents,mesh",
            AllOf(EVENT_SCOPES),
        ),
        row("GET", "/api/v1/events", AnyOf(EVENT_SCOPES)),
    ]
}

const EVENT_SCOPES: &[Scope] = &[
    Scope::MonitorsRead,
    Scope::IncidentsRead,
    Scope::MeshRead,
    Scope::StatusPagesRead,
    Scope::AnnouncementsRead,
];

/// `(METHOD, path)` for every operation in the OpenAPI document, and whether it declares
/// security.
fn documented_operations() -> Vec<(String, String, bool)> {
    let doc = serde_json::to_value(openapi_doc()).unwrap();
    let mut ops = Vec::new();
    for (path, item) in doc["paths"].as_object().unwrap() {
        for (method, op) in item.as_object().unwrap() {
            if ["get", "post", "put", "patch", "delete"].contains(&method.as_str()) {
                let secured = op
                    .get("security")
                    .and_then(Value::as_array)
                    .is_some_and(|s| !s.is_empty());
                ops.push((method.to_uppercase(), path.clone(), secured));
            }
        }
    }
    ops.sort();
    ops
}

#[test]
fn the_table_covers_exactly_the_documented_operations() {
    let documented: BTreeSet<(String, String)> = documented_operations()
        .into_iter()
        .map(|(m, p, _)| (m, p))
        .collect();
    let distinct: BTreeSet<(&str, &str, &str)> = table()
        .iter()
        .map(|r| (r.method, r.path, r.query))
        .collect();
    assert_eq!(distinct.len(), table().len(), "duplicate rows");
    let rows: BTreeSet<(String, String)> = table()
        .iter()
        .map(|r| (r.method.to_string(), r.path.to_string()))
        .collect();
    let missing: Vec<_> = documented.difference(&rows).collect();
    let extra: Vec<_> = rows.difference(&documented).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "not in the table: {missing:?}; not documented: {extra:?}"
    );
}

#[test]
fn every_operation_declares_security_or_is_public() {
    let public: BTreeSet<(String, String)> = table()
        .iter()
        .filter(|r| matches!(r.rule, Rule::Public))
        .map(|r| (r.method.to_string(), r.path.to_string()))
        .collect();
    let unsecured: BTreeSet<(String, String)> = documented_operations()
        .into_iter()
        .filter(|(_, _, secured)| !secured)
        .map(|(m, p, _)| (m, p))
        .collect();
    assert_eq!(unsecured, public);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Caller {
    Anonymous,
    Viewer,
    Editor,
    Admin,
    /// An API token with `monitors:read` only.
    MonitorsReadToken,
    /// An API token with `announcements:read` only: it reads, and cannot write.
    AnnouncementsReadToken,
    /// A cluster token with `monitors:read` only.
    ClusterToken,
    /// The operator's file token (a user-defined bootstrap secret).
    Bootstrap,
    /// A generated bootstrap token (`mub_…`).
    GeneratedBootstrap,
}

impl Caller {
    const ALL: [Caller; 9] = [
        Caller::Anonymous,
        Caller::Viewer,
        Caller::Editor,
        Caller::Admin,
        Caller::MonitorsReadToken,
        Caller::AnnouncementsReadToken,
        Caller::ClusterToken,
        Caller::Bootstrap,
        Caller::GeneratedBootstrap,
    ];

    fn permissions(self) -> PermissionSet {
        match self {
            Caller::Anonymous => PermissionSet::none(),
            Caller::Viewer => Role::Viewer.permissions(),
            Caller::Editor => Role::Editor.permissions(),
            Caller::Admin | Caller::Bootstrap | Caller::GeneratedBootstrap => PermissionSet::all(),
            Caller::MonitorsReadToken | Caller::ClusterToken => {
                PermissionSet::of(&[Scope::MonitorsRead])
            }
            Caller::AnnouncementsReadToken => PermissionSet::of(&[Scope::AnnouncementsRead]),
        }
    }

    fn is_session(self) -> bool {
        matches!(self, Caller::Viewer | Caller::Editor | Caller::Admin)
    }
}

/// What a caller should see, as a description, or `None` when the outcome is right.
fn judge(rule: Rule, caller: Caller, status: StatusCode, code: &str) -> Option<String> {
    let unauthorized = status == StatusCode::UNAUTHORIZED && code == "unauthorized";
    let forbidden = status == StatusCode::FORBIDDEN;
    let denied = unauthorized || forbidden;
    let expect = |ok: bool, wanted: &str| (!ok).then(|| wanted.to_string());
    if let Rule::BootstrapOnly = rule {
        return match caller {
            Caller::Anonymous => expect(
                status == StatusCode::UNAUTHORIZED && code == "bootstrap-invalid",
                "401 bootstrap-invalid",
            ),
            Caller::Bootstrap | Caller::GeneratedBootstrap => {
                expect(!denied && status != StatusCode::UNAUTHORIZED, "not denied")
            }
            _ => expect(forbidden && code == "forbidden", "403 forbidden"),
        };
    }
    if caller == Caller::Anonymous && !matches!(rule, Rule::Public) {
        return expect(unauthorized, "401 unauthorized");
    }
    match rule {
        Rule::Public => expect(!denied, "not denied"),
        Rule::AnyPrincipal => expect(!denied, "not denied"),
        Rule::Scoped(scope) => {
            if caller.permissions().allows(scope) {
                expect(!denied, "not denied")
            } else {
                expect(forbidden && code == "forbidden", "403 forbidden")
            }
        }
        Rule::AllOf(scopes) | Rule::AnyOf(scopes) => {
            let allows = |s: &Scope| caller.permissions().allows(*s);
            let allowed = match rule {
                Rule::AllOf(_) => scopes.iter().all(allows),
                _ => scopes.iter().any(allows),
            };
            if allowed {
                expect(!denied, "not denied")
            } else {
                expect(forbidden && code == "forbidden", "403 forbidden")
            }
        }
        Rule::Minting(scope) => match caller {
            Caller::MonitorsReadToken | Caller::AnnouncementsReadToken | Caller::ClusterToken => {
                if caller.permissions().allows(scope) {
                    expect(
                        forbidden && code == "session-required",
                        "403 session-required",
                    )
                } else {
                    expect(forbidden, "403")
                }
            }
            _ if caller.permissions().allows(scope) => expect(!denied, "not denied"),
            _ => expect(forbidden && code == "forbidden", "403 forbidden"),
        },
        Rule::BootstrapOnly => unreachable!("judged above"),
        Rule::SessionOnly => {
            if caller.is_session() {
                expect(!denied, "not denied")
            } else {
                expect(
                    forbidden && code == "session-required",
                    "403 session-required",
                )
            }
        }
    }
}

#[tokio::test]
async fn authorization_matrix() {
    let app = test_app();
    let mut wrong = Vec::new();
    let mut checked = 0;
    for (n, r) in table().into_iter().enumerate() {
        let mut uri = r.path.replace("{id}", ID).replace("{passkey_id}", ID2);
        if !r.query.is_empty() {
            uri = format!("{uri}?{}", r.query);
        }
        let body = r.body.clone().map(|mut b| {
            // Distinct names so that one caller's creation does not collide with the next.
            if b.get("username").is_some() {
                b["username"] = json!(format!("matrix-user-{n}"));
            }
            b
        });
        for caller in Caller::ALL {
            // Fresh credentials for every request: some operations end the caller's sessions.
            let session;
            let token;
            let who = match caller {
                Caller::Anonymous => As::Anonymous,
                Caller::Viewer | Caller::Editor | Caller::Admin => {
                    let role = match caller {
                        Caller::Viewer => Role::Viewer,
                        Caller::Editor => Role::Editor,
                        _ => Role::Admin,
                    };
                    session = app.session_for(role).await;
                    session.as_()
                }
                Caller::MonitorsReadToken => {
                    token = app.token_with(Role::Viewer, &[Scope::MonitorsRead]).await;
                    As::Bearer(&token)
                }
                Caller::AnnouncementsReadToken => {
                    token = app
                        .token_with(Role::Viewer, &[Scope::AnnouncementsRead])
                        .await;
                    As::Bearer(&token)
                }
                Caller::ClusterToken => {
                    token = app.cluster_token_with(&[Scope::MonitorsRead]).await;
                    As::Bearer(&token)
                }
                Caller::Bootstrap => As::Bearer(TOKEN),
                Caller::GeneratedBootstrap => {
                    token = app.generated_bootstrap().await.1;
                    As::Bearer(&token)
                }
            };
            // Every request comes from an address of its own, so per-address rate limits (the
            // ceremonies', setup's) never decide an outcome here.
            let mut req = request_as(who, r.method, &uri, &[], body.clone());
            let addr = SocketAddr::from((Ipv4Addr::from(0x0a00_0000 + checked), 40000));
            req.extensions_mut().insert(ConnectInfo(addr));
            let resp = app.send(req).await;
            let code = resp.body["code"].as_str().unwrap_or("");
            checked += 1;
            if let Some(wanted) = judge(r.rule, caller, resp.status, code) {
                wrong.push(format!(
                    "{} {} as {caller:?} ({:?}): got {} {code}, wanted {wanted}",
                    r.method, uri, r.rule, resp.status
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {checked} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

/// Channels show webhook URLs (which may carry tokens) and email recipients: only admins read
/// them, or the notifications sent to them.
#[tokio::test]
async fn viewers_and_editors_cannot_read_channels_or_notifications() {
    let app = test_app();
    for role in [Role::Viewer, Role::Editor] {
        for path in [
            "/api/v1/notification-channels",
            &format!("/api/v1/notification-channels/{ID}"),
            "/api/v1/notifications",
        ] {
            let session = app.session_for(role).await;
            let resp = app.call_as(session.as_(), "GET", path, &[], None).await;
            assert_eq!(resp.status, StatusCode::FORBIDDEN, "{role:?} GET {path}");
            assert_eq!(resp.body["code"], "forbidden", "{role:?} GET {path}");
        }
    }
    let admin = app.session_for(Role::Admin).await;
    let resp = app
        .call_as(
            admin.as_(),
            "GET",
            "/api/v1/notification-channels",
            &[],
            None,
        )
        .await;
    assert_eq!(resp.status, StatusCode::OK);
}
