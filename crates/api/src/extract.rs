//! Extractors and header parsing that reject bad input as Problem Details.

use crate::{ApiError, FieldError};
use axum::body::Bytes;
use axum::extract::{FromRequest, FromRequestParts, Path, Query, Request};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use meshuptime_domain::ids::RevisionId;
use serde::de::DeserializeOwned;
use serde_json::error::Category;
use std::str::FromStr;

/// A JSON body: 415 for other media types, 413 above the route's body limit, 400 for
/// malformed JSON, 422 (with the field path) for JSON that does not match the schema.
pub struct ApiJson<T>(pub T);

fn is_json(headers: &HeaderMap) -> bool {
    let Some(ct) = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let essence = ct
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    essence == "application/json"
        || (essence.starts_with("application/") && essence.ends_with("+json"))
}

impl<S, T> FromRequest<S> for ApiJson<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, ApiError> {
        if !is_json(req.headers()) {
            return Err(ApiError::UnsupportedMediaType);
        }
        let bytes = Bytes::from_request(req, state).await.map_err(|rejection| {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError::PayloadTooLarge
            } else {
                ApiError::InvalidRequest("could not read the request body".into())
            }
        })?;
        let mut de = serde_json::Deserializer::from_slice(&bytes);
        match serde_path_to_error::deserialize::<_, T>(&mut de) {
            Ok(value) => {
                de.end()
                    .map_err(|e| ApiError::InvalidRequest(format!("malformed JSON: {e}")))?;
                Ok(ApiJson(value))
            }
            Err(e) => {
                let path = e.path().to_string();
                let inner = e.into_inner();
                match inner.classify() {
                    Category::Data => Err(ApiError::Validation(vec![FieldError {
                        path: if path == "." { String::new() } else { path },
                        message: inner.to_string(),
                    }])),
                    Category::Syntax | Category::Eof | Category::Io => {
                        Err(ApiError::InvalidRequest(format!("malformed JSON: {inner}")))
                    }
                }
            }
        }
    }
}

/// A JSON body that may be left out entirely (no `Content-Type`, no bytes), which reads as
/// `T::default()`. A body that is sent follows the rules of [`ApiJson`].
pub struct OptionalJson<T>(pub T);

impl<S, T> FromRequest<S> for OptionalJson<T>
where
    T: DeserializeOwned + Default,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, ApiError> {
        if req.headers().contains_key(header::CONTENT_TYPE) {
            return ApiJson::<T>::from_request(req, state)
                .await
                .map(|ApiJson(v)| OptionalJson(v));
        }
        let bytes = Bytes::from_request(req, state).await.map_err(|rejection| {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError::PayloadTooLarge
            } else {
                ApiError::InvalidRequest("could not read the request body".into())
            }
        })?;
        if bytes.is_empty() {
            Ok(OptionalJson(T::default()))
        } else {
            Err(ApiError::UnsupportedMediaType)
        }
    }
}

/// Query parameters; anything that does not parse is a 400.
pub struct ApiQuery<T>(pub T);

impl<S, T> FromRequestParts<S> for ApiQuery<T>
where
    T: DeserializeOwned,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        Query::<T>::from_request_parts(parts, state)
            .await
            .map(|Query(v)| ApiQuery(v))
            .map_err(|rejection| ApiError::InvalidRequest(rejection.body_text()))
    }
}

/// One path segment parsed as `T` (an id); a malformed id is a 400.
pub struct ApiPath<T>(pub T);

impl<S, T> FromRequestParts<S> for ApiPath<T>
where
    T: FromStr,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let Path(raw) = Path::<String>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError::InvalidRequest("malformed path".into()))?;
        raw.parse::<T>()
            .map(ApiPath)
            .map_err(|_| ApiError::InvalidRequest(format!("{raw:?} is not a valid id (a UUID)")))
    }
}

/// Two path segments parsed as `A` and `B` (ids); a malformed id is a 400.
pub struct ApiPath2<A, B>(pub A, pub B);

impl<S, A, B> FromRequestParts<S> for ApiPath2<A, B>
where
    A: FromStr,
    B: FromStr,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let Path((a, b)) = Path::<(String, String)>::from_request_parts(parts, state)
            .await
            .map_err(|_| ApiError::InvalidRequest("malformed path".into()))?;
        let malformed =
            |raw: &str| ApiError::InvalidRequest(format!("{raw:?} is not a valid id (a UUID)"));
        Ok(ApiPath2(
            a.parse().map_err(|_| malformed(&a))?,
            b.parse().map_err(|_| malformed(&b))?,
        ))
    }
}

pub const IDEMPOTENCY_KEY: &str = "idempotency-key";

/// `Idempotency-Key`: 1–255 visible ASCII characters (0x21–0x7E).
pub fn idempotency_key(headers: &HeaderMap) -> Result<Option<String>, ApiError> {
    let Some(value) = headers.get(IDEMPOTENCY_KEY) else {
        return Ok(None);
    };
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 255 || !bytes.iter().all(|b| (0x21..=0x7e).contains(b)) {
        return Err(ApiError::InvalidRequest(
            "Idempotency-Key must be 1-255 visible ASCII characters".into(),
        ));
    }
    Ok(Some(String::from_utf8_lossy(bytes).into_owned()))
}

/// `If-Match`: `*`, or one quoted id (the resource's `ETag`).
pub fn if_match(headers: &HeaderMap) -> Result<Option<RevisionId>, ApiError> {
    if_match_id(headers)
}

/// `If-Match` for a resource whose ETag is the quoted id of type `T`.
pub fn if_match_id<T: FromStr>(headers: &HeaderMap) -> Result<Option<T>, ApiError> {
    let Some(value) = headers.get(header::IF_MATCH) else {
        return Ok(None);
    };
    let bad = || {
        ApiError::InvalidRequest(
            "If-Match must be `*` or one quoted id, as in the ETag header".into(),
        )
    };
    let text = value.to_str().map_err(|_| bad())?.trim();
    if text == "*" {
        return Ok(None);
    }
    let inner = text
        .strip_prefix('"')
        .and_then(|t| t.strip_suffix('"'))
        .unwrap_or(text);
    inner.parse::<T>().map(Some).map_err(|_| bad())
}
