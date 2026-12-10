//! Sign-in surface: auth config, passkey sign-in, enrollment, the current session, logout.

use crate::client_ip::ClientIp;
use crate::cookies;
use crate::dto::auth::{
    AuthConfigResponse, AuthMethod, CeremonyResponse, EnrollingUser, EnrollmentFinishRequest,
    EnrollmentStartRequest, EnrollmentStartResponse, LoginFinishRequest, PasskeysInfo,
    PrincipalDto, PrincipalKind, SessionResponse,
};
use crate::dto::rfc3339;
use crate::dto::user::UserDto;
use crate::extract::ApiJson;
use crate::limits::{check, rate_key};
use crate::{ApiError, AppState, Auth, Problem};
use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use meshuptime_application::{AuditContext, AuthVia, Principal, SessionIssued};
use secrecy::ExposeSecret;
use std::time::Instant;

const LOGIN_START: &str = "/api/v1/auth/passkey/login/start";
const LOGIN_FINISH: &str = "/api/v1/auth/passkey/login/finish";
const ENROLL_START: &str = "/api/v1/auth/enrollment/start";
const ENROLL_FINISH: &str = "/api/v1/auth/enrollment/finish";

pub(crate) fn audit_context(headers: &HeaderMap) -> AuditContext {
    AuditContext {
        request_id: headers
            .get("x-request-id")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
    }
}

pub(crate) fn no_store(mut resp: Response) -> Response {
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    resp
}

/// Describes `principal`; `session_token` is set for cookie sessions (adds the CSRF token).
pub(crate) async fn session_response(
    state: &AppState,
    principal: &Principal,
    session_token: Option<&str>,
) -> Result<SessionResponse, ApiError> {
    let (kind, via, user) = match principal {
        Principal::Anonymous => return Err(ApiError::Unauthorized),
        Principal::Bootstrap { .. } => (PrincipalKind::Bootstrap, AuthMethod::BootstrapToken, None),
        Principal::Cli => (PrincipalKind::Cli, AuthMethod::BootstrapToken, None),
        Principal::Token(_) => (PrincipalKind::Token, AuthMethod::ClusterToken, None),
        Principal::User(u) => {
            let view = state
                .auth
                .user_view(u.user_id)
                .await?
                .ok_or(ApiError::Unauthorized)?;
            let via = match u.via {
                AuthVia::Session { .. } => AuthMethod::Session,
                AuthVia::ApiToken { .. } => AuthMethod::ApiToken,
            };
            (PrincipalKind::User, via, Some(UserDto::from(&view)))
        }
    };
    // The credential the caller presented: a bootstrap token's id lets headless automation
    // find the token it is using, to delete it.
    let (expires_at, credential_id) = match principal {
        Principal::User(u) => match &u.via {
            AuthVia::Session {
                credential_id,
                expires_at,
                ..
            } => (Some(rfc3339(*expires_at)), Some(credential_id.as_uuid())),
            AuthVia::ApiToken { credential_id, .. } => (None, Some(credential_id.as_uuid())),
        },
        Principal::Token(t) => (None, Some(t.credential_id.as_uuid())),
        Principal::Bootstrap { credential_id } => (None, Some(credential_id.as_uuid())),
        Principal::Anonymous | Principal::Cli => (None, None),
    };
    Ok(SessionResponse {
        principal: PrincipalDto { kind, user },
        via,
        permissions: principal
            .permissions()
            .scopes()
            .iter()
            .map(|s| s.as_str().to_string())
            .collect(),
        csrf_token: session_token.map(|t| state.auth.csrf_token(t)),
        expires_at,
        credential_id,
    })
}

/// The session response plus its `Set-Cookie`.
async fn signed_in(
    state: &AppState,
    status: StatusCode,
    issued: SessionIssued,
) -> Result<Response, ApiError> {
    let token = issued.token.expose_secret();
    let body = session_response(state, &issued.principal, Some(token)).await?;
    let mut resp = (status, Json(body)).into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        cookies::session_cookie(
            state.auth_http.cookie_name(),
            token,
            state.auth_http.session_ttl.as_secs(),
            state.auth_http.cookie_secure,
        ),
    );
    Ok(no_store(resp))
}

/// What the sign-in page needs to know about this node.
#[utoipa::path(
    get,
    path = "/api/v1/auth/config",
    tag = "auth",
    description = "Public. Whether passkeys are configured on this node, its relying-party id, and \
whether first-run setup is still open (`setup_required`: no user has a passkey yet; based on this \
node's replica).",
    responses((status = 200, description = "Auth configuration", body = AuthConfigResponse))
)]
pub async fn auth_config(
    State(state): State<AppState>,
) -> Result<Json<AuthConfigResponse>, ApiError> {
    let core = state.auth.core();
    Ok(Json(AuthConfigResponse {
        passkeys: PasskeysInfo {
            enabled: core.passkeys_enabled(),
            rp_id: core.rp_id().map(str::to_string),
        },
        setup_required: state.auth.setup_required().await?,
        session_cookie: state.auth_http.cookie_name().to_string(),
    }))
}

/// Start a passkey sign-in.
#[utoipa::path(
    post,
    path = "/api/v1/auth/passkey/login/start",
    tag = "auth",
    description = "Public. Returns WebAuthn options for a username-less sign-in. Finish on the same \
node within 5 minutes (behind a load balancer, sign-in needs session affinity). Rate-limited per \
client address.",
    responses(
        (status = 200, description = "Ceremony started", body = CeremonyResponse),
        (status = 429, description = "Too many attempts from this address", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Passkeys not configured, or too many ceremonies in progress", body = Problem, content_type = "application/problem+json"),
    )
)]
pub async fn login_start(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
) -> Result<Json<CeremonyResponse>, ApiError> {
    check(&state.limiters.login_start, &rate_key(ip), LOGIN_START)?;
    let c = state.auth.start_login(Instant::now())?;
    Ok(Json(CeremonyResponse {
        ceremony_id: c.ceremony_id,
        options: c.options,
    }))
}

/// Finish a passkey sign-in.
#[utoipa::path(
    post,
    path = "/api/v1/auth/passkey/login/finish",
    tag = "auth",
    description = "Public. Verifies the assertion and sets the session cookie (HttpOnly). Every \
failure is the same 401 `sign-in-failed`. The session row replicates to other nodes \
asynchronously.",
    request_body(content = LoginFinishRequest, content_type = "application/json"),
    responses(
        (status = 200, description = "Signed in; `Set-Cookie` carries the session", body = SessionResponse,
            headers(("Set-Cookie" = String, description = "The session cookie"))),
        (status = 400, description = "Ceremony expired, used, or started on another node: start again", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Sign-in failed", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "Too many attempts from this address", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Passkeys not configured, or storage unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
pub async fn login_finish(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    ApiJson(body): ApiJson<LoginFinishRequest>,
) -> Result<Response, ApiError> {
    check(&state.limiters.login_finish, &rate_key(ip), LOGIN_FINISH)?;
    let issued = state
        .auth
        .finish_login(
            &body.ceremony_id,
            &body.credential,
            &audit_context(&headers),
            Instant::now(),
        )
        .await?;
    signed_in(&state, StatusCode::OK, issued).await
}

/// Start enrolling a passkey with an enrollment token.
#[utoipa::path(
    post,
    path = "/api/v1/auth/enrollment/start",
    tag = "auth",
    description = "Public; the enrollment token is the credential. Returns WebAuthn creation options \
and the account being enrolled. Rate-limited per client address.",
    request_body(content = EnrollmentStartRequest, content_type = "application/json"),
    responses(
        (status = 200, description = "Ceremony started", body = EnrollmentStartResponse),
        (status = 400, description = "Enrollment token unknown, expired or used", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "The account already has the maximum number of passkeys", body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "Too many attempts from this address", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Passkeys not configured", body = Problem, content_type = "application/problem+json"),
    )
)]
pub async fn enrollment_start(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    ApiJson(body): ApiJson<EnrollmentStartRequest>,
) -> Result<Json<EnrollmentStartResponse>, ApiError> {
    check(
        &state.limiters.enrollment_start,
        &rate_key(ip),
        ENROLL_START,
    )?;
    let s = state
        .auth
        .start_enrollment(&body.token, Instant::now())
        .await?;
    Ok(Json(EnrollmentStartResponse {
        ceremony_id: s.ceremony_id,
        options: s.options,
        user: EnrollingUser {
            username: s.username.map(|u| u.as_str().to_string()),
            display_name: s.display_name,
        },
    }))
}

/// Finish enrolling: registers the passkey, consumes the token and signs in.
#[utoipa::path(
    post,
    path = "/api/v1/auth/enrollment/finish",
    tag = "auth",
    description = "Public. Registers the passkey, consumes the enrollment token and sets the \
session cookie, in one write. A token is single-use per node; two nodes that both accept it \
before it replicates register two passkeys for the same user.",
    request_body(content = EnrollmentFinishRequest, content_type = "application/json"),
    responses(
        (status = 201, description = "Enrolled and signed in", body = SessionResponse,
            headers(("Set-Cookie" = String, description = "The session cookie"))),
        (status = 400, description = "Ceremony expired, or enrollment token no longer usable", body = Problem, content_type = "application/problem+json"),
        (status = 415, description = "Not JSON", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid passkey name, or the credential could not be verified", body = Problem, content_type = "application/problem+json"),
        (status = 429, description = "Too many attempts from this address", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Passkeys not configured, or write outcome unknown", body = Problem, content_type = "application/problem+json"),
    )
)]
pub async fn enrollment_finish(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    ApiJson(body): ApiJson<EnrollmentFinishRequest>,
) -> Result<Response, ApiError> {
    check(
        &state.limiters.enrollment_finish,
        &rate_key(ip),
        ENROLL_FINISH,
    )?;
    let issued = state
        .auth
        .finish_enrollment(
            &body.ceremony_id,
            &body.credential,
            &body.passkey_name,
            &audit_context(&headers),
            Instant::now(),
        )
        .await?;
    signed_in(&state, StatusCode::CREATED, issued).await
}

/// Who is calling.
#[utoipa::path(
    get,
    path = "/api/v1/auth/session",
    tag = "auth",
    description = "The caller, how they authenticated and their effective permissions. For cookie \
sessions it also returns the CSRF token to send as `X-CSRF-Token`.",
    responses(
        (status = 200, description = "The caller", body = SessionResponse),
        (status = 401, description = "Not signed in", body = Problem, content_type = "application/problem+json"),
    ),
    security(("bearer" = []), ("session" = []))
)]
pub async fn get_session(State(state): State<AppState>, auth: Auth) -> Result<Response, ApiError> {
    let token = auth.session_token.as_ref().map(ExposeSecret::expose_secret);
    let body = session_response(&state, &auth.principal, token).await?;
    Ok(no_store(Json(body).into_response()))
}

/// End the current browser session.
#[utoipa::path(
    post,
    path = "/api/v1/auth/logout",
    tag = "auth",
    description = "Deletes this session and clears the cookie. Other nodes stop accepting it once \
the deletion replicates.",
    responses(
        (status = 204, description = "Signed out",
            headers(("Set-Cookie" = String, description = "Clears the session cookie"))),
        (status = 401, description = "Not signed in", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Not a browser session, or missing `X-CSRF-Token`", body = Problem, content_type = "application/problem+json"),
    ),
    security(("session" = []))
)]
pub async fn logout(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let user = auth.principal.require_session()?;
    state.auth.logout(user, &audit_context(&headers)).await?;
    let mut resp = StatusCode::NO_CONTENT.into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        cookies::clear(state.auth_http.cookie_name(), state.auth_http.cookie_secure),
    );
    Ok(resp)
}
