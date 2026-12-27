//! Hodei-authored parallel-projects work view (HDB-95 / DIST-UX1).
//!
//! The pinned upstream React bundle is never modified: parallel
//! project control is an additive Hodei capability served as static
//! HTML plus an external self-hosted script so CSP (`script-src
//! 'self'`) admits it without inline script, mirroring
//! [`super::change_ui`].

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};

/// Static parallel-projects page served on `/hodei/projects`.
pub const PAGE_HTML: &str = include_str!("../../assets/hodei/projects.html");
/// External self-hosted parallel-projects script.
pub const CLIENT_JS: &str = include_str!("../../assets/hodei/projects.js");

/// Serves the parallel-projects page.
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

/// Serves the external parallel-projects script.
#[must_use]
pub fn script_response() -> Response {
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                "text/javascript;charset=utf-8".to_string(),
            ),
            (header::CACHE_CONTROL, "no-store".to_string()),
        ],
        CLIENT_JS,
    )
        .into_response()
}
