//! Static client bundle served by the local API.
//!
//! The assets are the files served on `/` and under their hashed names,
//! embedded in the binary so the local API serves the client without a
//! network or build step. Since HDB-58 the script is a rebuild of the
//! pinned oracle source with the assignee fix, since HDB-59 also with
//! the client operability fixes, since HDB-60 also with the trash
//! (archived) view and the app-owned confirmation dialog, and since
//! HDB-62 also with My work and saved queries; CSS and
//! favicon remain byte-identical to the pinned oracle (see
//! `assets/web/NOTICE.md`).

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};

const INDEX_HTML: &[u8] = include_bytes!("../../assets/web/index.html");
const APP_JS: &[u8] = include_bytes!("../../assets/web/chunk-8djjfqqx.js");
const APP_CSS: &[u8] = include_bytes!("../../assets/web/chunk-t03whq8k.css");
const FAVICON_PNG: &[u8] = include_bytes!("../../assets/web/favicon-nj6r3f8v.png");

/// Route of the hashed script asset referenced by the shell.
pub const APP_JS_PATH: &str = "/chunk-8djjfqqx.js";
/// Route of the hashed stylesheet asset referenced by the shell.
pub const APP_CSS_PATH: &str = "/chunk-t03whq8k.css";
/// Route of the favicon asset referenced by the shell.
pub const FAVICON_PATH: &str = "/favicon-nj6r3f8v.png";

/// Answers the single-page shell with the headers of the oracle.
#[must_use]
pub fn index_response() -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "text/html;charset=utf-8".to_string()),
            (
                header::CACHE_CONTROL,
                "no-store, max-age=0, must-revalidate".to_string(),
            ),
            (header::PRAGMA, "no-cache".to_string()),
            (header::EXPIRES, "0".to_string()),
        ],
        INDEX_HTML,
    )
        .into_response()
}

fn asset_response(body: &'static [u8], content_type: &str) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, content_type.to_string())],
        body,
    )
        .into_response()
}

/// Serves the hashed script asset.
pub async fn app_js() -> Response {
    asset_response(APP_JS, "text/javascript;charset=utf-8")
}

/// Serves the hashed stylesheet asset.
pub async fn app_css() -> Response {
    asset_response(APP_CSS, "text/css;charset=utf-8")
}

/// Serves the favicon asset.
pub async fn favicon() -> Response {
    asset_response(FAVICON_PNG, "image/png")
}

/// The bundle files written by a static browser export: the shell plus
/// its hashed assets, by basename.
#[must_use]
pub(crate) fn export_files() -> Vec<(String, &'static [u8])> {
    vec![
        ("index.html".to_string(), INDEX_HTML),
        (APP_JS_PATH.trim_start_matches('/').to_string(), APP_JS),
        (APP_CSS_PATH.trim_start_matches('/').to_string(), APP_CSS),
        (
            FAVICON_PATH.trim_start_matches('/').to_string(),
            FAVICON_PNG,
        ),
    ]
}

/// Renders the static export page from the served shell: drops the
/// server base href and the shell-refresh probe, rewrites bundle
/// references to relative paths, and embeds the snapshot JSON with a
/// `noindex` robots marker, like the snapshot HTMLRewriter pass.
#[must_use]
pub(crate) fn render_export_page(snapshot_json: &str) -> String {
    let mut html = String::from_utf8_lossy(INDEX_HTML).into_owned();
    html = html.replace("<base href=\"/\">", "");
    if let Some(start) = html.find("<script data-backlog-shell-refresh>") {
        if let Some(end) = html[start..].find("</script>") {
            let end = start + end + "</script>".len();
            html.replace_range(start..end, "");
        }
    }
    for (name, _) in export_files() {
        if name == "index.html" {
            continue;
        }
        html = html.replace(&format!("href=\"/{name}\""), &format!("href=\"./{name}\""));
        html = html.replace(&format!("src=\"/{name}\""), &format!("src=\"./{name}\""));
    }
    // Hostile record text must never break out of the JSON script
    // block (HDB-33 / HST-05): escape every `</script` sequence.
    // `\/` is a valid JSON escape, so clients parse identical data.
    let mut safe_snapshot = String::with_capacity(snapshot_json.len());
    let mut rest = snapshot_json;
    while let Some(found) = rest.to_ascii_lowercase().find("</script") {
        safe_snapshot.push_str(&rest[..found]);
        safe_snapshot.push_str("<\\/script");
        rest = &rest[found + "</script".len()..];
    }
    safe_snapshot.push_str(rest);
    let injection = format!(
        "<meta name=\"robots\" content=\"noindex\"><script type=\"application/json\" id=\"backlog-snapshot\">{safe_snapshot}</script>"
    );
    match html.find("</head>") {
        Some(index) => html.insert_str(index, &injection),
        None => html.push_str(&injection),
    }
    html
}

#[cfg(test)]
mod tests {
    use super::render_export_page;

    #[test]
    fn export_snapshot_cannot_break_out_of_the_json_script_block() {
        let hostile = r#"{"title":"</script><script>alert(1)</script>"}"#;
        let page = render_export_page(hostile);
        assert!(!page.contains("</script><script>alert(1)"), "{page}");
        assert!(page.contains("<\\/script><script>alert(1)"), "{page}");
    }
}
