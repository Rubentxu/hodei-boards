//! Hodei-authored change-proposal review UI (HDB-34 / AG-04).
//!
//! The pinned upstream React bundle is never modified: conflict review
//! is an additive Hodei capability served as static HTML plus an
//! external self-hosted script so the hosted CSP (`script-src 'self'`)
//! admits it without inline script.

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};

/// Static review page served on `/hodei/changes/{token}`.
pub const PAGE_HTML: &str = include_str!("../../assets/hodei/changes.html");
/// External self-hosted review script served on `/hodei/changes.js`.
pub const CLIENT_JS: &str = include_str!("../../assets/hodei/changes.js");

/// Serves the review page.
#[must_use]
pub fn page_response() -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html;charset=utf-8".to_string()),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        PAGE_HTML,
    )
        .into_response()
}

/// Serves the external review script.
#[must_use]
pub fn script_response() -> Response {
    (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            "text/javascript;charset=utf-8".to_string(),
        )],
        CLIENT_JS,
    )
        .into_response()
}
