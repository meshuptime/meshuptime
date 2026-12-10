//! Response headers of the public listener (design D17, D18): caching, validators, the CSP and
//! the security headers, and the fixed error bodies.

use axum::http::{HeaderMap, HeaderValue, header};

/// Every response of the public listener carries it. The page needs no script: only styles and
/// images from its own origin (and `data:` images).
pub const CSP: &str = "default-src 'none'; style-src 'self'; img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
pub const LIVE_CSP: &str = "default-src 'none'; style-src 'self'; img-src 'self' data:; script-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
pub const REFERRER_POLICY: &str = "no-referrer";
pub const CROSS_ORIGIN_OPENER_POLICY: &str = "same-origin";
/// Fingerprinted theme assets (`/_assets/{version}/…`).
pub const ASSET_CACHE_CONTROL: &str = "public, max-age=31536000, immutable";
/// Every 404, whatever was not found.
pub const NOT_FOUND_CACHE_CONTROL: &str = "public, max-age=10";
/// 429, 503, `/_readyz` and anything else that must not be cached.
pub const NO_STORE: &str = "no-store";
pub const HTML: &str = "text/html; charset=utf-8";
pub const JSON: &str = "application/json";
pub const PROBLEM_JSON: &str = "application/problem+json";
/// Methods the listener answers.
pub const ALLOW: &str = "GET, HEAD";

/// `Cache-Control` of pages and `summary.json`.
pub fn page_cache_control(
    max_age_secs: u32,
    stale_while_revalidate_secs: u32,
    stale_if_error_secs: u32,
) -> String {
    format!(
        "public, max-age={max_age_secs}, stale-while-revalidate={stale_while_revalidate_secs}, stale-if-error={stale_if_error_secs}"
    )
}

/// `W/"<16 hex of SHA-256(body)>"`: one validator for the identity and compressed forms.
pub fn weak_etag(body: &[u8]) -> String {
    meshuptime_domain::status::summary_etag(body)
}

/// The opaque part of an entity tag, without `W/` and quotes.
fn opaque(tag: &str) -> &str {
    let tag = tag.trim();
    let tag = tag.strip_prefix("W/").unwrap_or(tag);
    tag.strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(tag)
}

/// `If-None-Match` matches `etag` by the weak comparison (RFC 9110 §13.1.2): `*`, or any listed
/// tag with the same opaque part, weak or strong.
pub fn if_none_match(headers: &HeaderMap, etag: &str) -> bool {
    let want = opaque(etag);
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|tag| {
            let tag = tag.trim();
            tag == "*" || (!tag.is_empty() && opaque(tag) == want)
        })
}

/// The security headers every response carries, and `Vary: Accept-Encoding` (the body may be
/// compressed).
pub fn secure(headers: &mut HeaderMap) {
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CSP),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static(REFERRER_POLICY),
    );
    headers.insert(
        "cross-origin-opener-policy",
        HeaderValue::from_static(CROSS_ORIGIN_OPENER_POLICY),
    );
    let varies = headers
        .get_all(header::VARY)
        .iter()
        .any(|v| v.as_bytes().eq_ignore_ascii_case(b"accept-encoding"));
    if !varies {
        headers.append(header::VARY, HeaderValue::from_static("accept-encoding"));
    }
}

/// A fixed `application/problem+json` body: no request id, no detail, nothing from the request.
pub fn problem_body(code: &str) -> &'static str {
    match code {
        "invalid-request" => {
            r#"{"type":"urn:meshuptime:problem:invalid-request","title":"Invalid request","status":400,"code":"invalid-request"}"#
        }
        "not-found" => {
            r#"{"type":"urn:meshuptime:problem:not-found","title":"Not found","status":404,"code":"not-found"}"#
        }
        "method-not-allowed" => {
            r#"{"type":"urn:meshuptime:problem:method-not-allowed","title":"Method not allowed","status":405,"code":"method-not-allowed"}"#
        }
        "rate-limited" => {
            r#"{"type":"urn:meshuptime:problem:rate-limited","title":"Too many requests","status":429,"code":"rate-limited"}"#
        }
        "too-many-streams" => {
            r#"{"type":"urn:meshuptime:problem:too-many-streams","title":"Too many open streams","status":429,"code":"too-many-streams"}"#
        }
        "overloaded" => {
            r#"{"type":"urn:meshuptime:problem:overloaded","title":"Server overloaded","status":503,"code":"overloaded"}"#
        }
        "timeout" => {
            r#"{"type":"urn:meshuptime:problem:timeout","title":"Request timed out","status":503,"code":"timeout"}"#
        }
        "not-ready" => {
            r#"{"type":"urn:meshuptime:problem:not-ready","title":"Not ready","status":503,"code":"not-ready"}"#
        }
        _ => {
            r#"{"type":"urn:meshuptime:problem:internal","title":"Internal error","status":500,"code":"internal"}"#
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn if_none_match_compares_weakly() {
        let etag = r#"W/"0123456789abcdef""#;
        let with = |v: &str| {
            let mut h = HeaderMap::new();
            h.insert(header::IF_NONE_MATCH, HeaderValue::from_str(v).unwrap());
            if_none_match(&h, etag)
        };
        assert!(with(etag));
        assert!(
            with(r#""0123456789abcdef""#),
            "strong and weak compare weakly"
        );
        assert!(with(r#""other", W/"0123456789abcdef""#));
        assert!(with("*"));
        assert!(!with(r#"W/"fedcba9876543210""#));
        assert!(!with(""));
        assert!(!if_none_match(&HeaderMap::new(), etag));
    }

    #[test]
    fn problem_bodies_are_fixed_json() {
        for (code, status) in [
            ("not-found", 404),
            ("method-not-allowed", 405),
            ("rate-limited", 429),
            ("too-many-streams", 429),
            ("overloaded", 503),
            ("timeout", 503),
            ("not-ready", 503),
            ("internal", 500),
        ] {
            let v: serde_json::Value = serde_json::from_str(problem_body(code)).unwrap();
            assert_eq!(v["code"], code);
            assert_eq!(v["status"], status);
            assert_eq!(v["type"], format!("urn:meshuptime:problem:{code}"));
        }
    }
}
