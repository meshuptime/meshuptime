//! The session cookie: `HttpOnly`, `SameSite=Lax`, `Path=/`, and `Secure` (with the `__Host-`
//! name) unless `auth.session.cookie_secure` is off for plain-HTTP development.

use axum::http::HeaderValue;

/// `Set-Cookie` for a new session (the attribute order is fixed).
pub fn session_cookie(name: &str, value: &str, max_age_secs: u64, secure: bool) -> HeaderValue {
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; HttpOnly; SameSite=Lax{secure}; Max-Age={max_age_secs}"
    ))
    .unwrap_or_else(|_| HeaderValue::from_static("invalid=; Max-Age=0"))
}

/// `Set-Cookie` that removes the session cookie.
pub fn clear(name: &str, secure: bool) -> HeaderValue {
    session_cookie(name, "", 0, secure)
}
