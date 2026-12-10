//! Interactive API docs (Scalar), pinned by version and Subresource Integrity, served with a
//! strict Content-Security-Policy because operators may paste tokens into this page.
//!
//! The page runs no inline code: the OpenAPI document is embedded as inert JSON, and a small
//! same-origin script (`/docs/init.js`) mounts Scalar with explicit options.

use axum::Router;
use axum::http::{HeaderValue, header};
use axum::routing::get;
use tower_http::set_header::SetResponseHeaderLayer;
use utoipa_scalar::{Scalar, Servable};

pub const SCALAR_VERSION: &str = "1.87.0";
/// SHA-384 of `@scalar/api-reference@1.87.0/dist/browser/standalone.js` (computed 2026-12-05).
pub const SCALAR_SRI: &str =
    "sha384-+sgZYb2eSTs2GLw3iFI0qYbCoogQntMNTpDj7r+JdL53zyrzVGjlh2zhF9SPmc7M";

pub const DOCS_CSP: &str = "default-src 'none'; script-src 'self' https://cdn.jsdelivr.net; \
style-src 'self' 'unsafe-inline' https://cdn.jsdelivr.net; img-src 'self' data:; \
font-src 'self' data: https://cdn.jsdelivr.net https://fonts.scalar.com; connect-src 'self'; \
frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

/// Mounts Scalar on the embedded document. The developer toolbar, hosting invitation and AI
/// agent stay off (Scalar shows them on loopback hosts, where operators often open this page),
/// and so do its telemetry and the link that hands this page's URL to Scalar's hosted client.
pub const INIT_JS: &str = r#"// meshuptime: mount the API reference with the embedded OpenAPI document.
Scalar.createApiReference('#app', {
  content: document.getElementById('openapi-document').textContent,
  showDeveloperTools: 'never',
  agent: { disabled: true },
  telemetry: false,
  hideClientButton: true,
});
"#;

fn html() -> String {
    format!(
        r#"<!doctype html>
<html>
<head>
  <title>meshuptime API</title>
  <meta charset="utf-8"/>
  <meta name="viewport" content="width=device-width, initial-scale=1"/>
  <link rel="icon" href="data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg'/%3E"/>
</head>
<body>
<div id="app"></div>
<script id="openapi-document" type="application/json">
$spec
</script>
<script src="https://cdn.jsdelivr.net/npm/@scalar/api-reference@{SCALAR_VERSION}/dist/browser/standalone.js" integrity="{SCALAR_SRI}" crossorigin="anonymous"></script>
<script src="/docs/init.js"></script>
</body>
</html>
"#
    )
}

pub fn docs_router<S>(doc: utoipa::openapi::OpenApi) -> Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let scalar = Scalar::with_url("/docs", doc).custom_html(html());
    Router::<S>::from(scalar)
        .route(
            "/docs/init.js",
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                    INIT_JS,
                )
            }),
        )
        .layer(SetResponseHeaderLayer::overriding(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(DOCS_CSP),
        ))
}
