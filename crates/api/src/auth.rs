//! Authentication for API handlers (design § Credentials, § Sessions, cookies, CSRF).
//!
//! `Authorization: Bearer` must authenticate (an API token or the bootstrap token); it never
//! falls back to the cookie. Otherwise the session cookie is tried: a valid one yields the
//! user, and a stale or invalid one is treated as anonymous so public routes keep working. A
//! cookie-authenticated request with an unsafe method must carry a valid `X-CSRF-Token`.

use crate::problem::ApiError;
use crate::state::AppState;
use axum::extract::FromRequestParts;
use axum::http::{HeaderMap, Method, header, request::Parts};
use meshuptime_application::{AppError, AuthService, Principal};
use meshuptime_domain::auth::Scope;
use meshuptime_domain::ids::PrincipalId;
use secrecy::{ExposeSecret, SecretString};

pub const CSRF_HEADER: &str = "x-csrf-token";
/// Session cookie name with `cookie_secure` (requires HTTPS, `Path=/`, no `Domain`).
pub const SESSION_COOKIE_SECURE: &str = "__Host-meshuptime-session";
/// Session cookie name for plain-HTTP development.
pub const SESSION_COOKIE_DEV: &str = "meshuptime-session";

/// The caller of a handler. Handlers call [`Auth::require`] for their scope.
#[derive(Clone, Debug)]
pub struct Auth {
    pub principal: Principal,
    /// The session token when authenticated by cookie (for the CSRF token and logout).
    pub session_token: Option<SecretString>,
    /// The bearer token when authenticated by one.
    bearer_token: Option<SecretString>,
}

impl Auth {
    /// 401 for anonymous callers, 403 when `scope` is missing; the caller's principal id.
    pub fn require(&self, scope: Scope) -> Result<PrincipalId, ApiError> {
        self.principal.require(scope)?;
        Ok(self.principal.actor_id())
    }

    /// Authenticates the request's credential again, as the extractor did: a response that
    /// lasts (an event stream) learns whether it was revoked, or its user disabled or changed,
    /// since. `Unauthenticated` when there is no credential or it no longer authenticates.
    pub(crate) async fn reauthenticate(&self, auth: &AuthService) -> Result<Principal, AppError> {
        if let Some(token) = &self.bearer_token {
            return auth.authenticate_bearer(token.expose_secret()).await;
        }
        if let Some(token) = &self.session_token {
            return auth.authenticate_session(token.expose_secret()).await;
        }
        Err(AppError::Unauthenticated)
    }
}

/// The value of cookie `name`, if present.
pub(crate) fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.trim().to_string())
}

fn safe(method: &Method) -> bool {
    matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS)
}

impl FromRequestParts<AppState> for Auth {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        // Only a Bearer token is ours. Other schemes (a basic-auth reverse proxy forwards its own
        // `Authorization: Basic …`) are ignored, so the session cookie still authenticates.
        let bearer = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token.trim().to_string());
        if let Some(token) = bearer {
            let principal = state.auth.authenticate_bearer(&token).await?;
            state.limiters.check_principal(&principal)?;
            return Ok(Auth {
                principal,
                session_token: None,
                bearer_token: Some(SecretString::from(token)),
            });
        }
        if let Some(token) = cookie(&parts.headers, state.auth_http.cookie_name()) {
            match state.auth.authenticate_session(&token).await {
                Ok(principal) => {
                    if !safe(&parts.method) {
                        let presented = parts
                            .headers
                            .get(CSRF_HEADER)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default();
                        if !state.auth.verify_csrf(&token, presented) {
                            return Err(ApiError::CsrfFailed);
                        }
                    }
                    state.limiters.check_principal(&principal)?;
                    return Ok(Auth {
                        principal,
                        session_token: Some(SecretString::from(token)),
                        bearer_token: None,
                    });
                }
                // A stale cookie must not break public routes; protected ones answer 401.
                Err(AppError::Unauthenticated) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(Auth {
            principal: Principal::Anonymous,
            session_token: None,
            bearer_token: None,
        })
    }
}
