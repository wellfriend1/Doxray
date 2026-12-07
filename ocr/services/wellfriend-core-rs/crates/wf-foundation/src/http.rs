//! Success responses with the cache directives the TypeScript routes set.

use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

/// `Response.json(value, { status, headers: { "Cache-Control": "private, no-store" } })`.
pub fn private_json<T: Serialize>(status: u16, value: &T) -> Response {
    let mut response = (
        StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
        axum::Json(value),
    )
        .into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

/// `Response.json(value, { status })` with no explicit cache directive.
pub fn plain_json<T: Serialize>(status: u16, value: &T) -> Response {
    (
        StatusCode::from_u16(status).unwrap_or(StatusCode::OK),
        axum::Json(value),
    )
        .into_response()
}

/// `Response.json(value, { status, headers: { "Cache-Control": "no-store" } })`.
pub fn no_store_json<T: Serialize>(status: u16, value: &T) -> Response {
    let mut response = plain_json(status, value);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
