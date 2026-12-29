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
//! `assets/web/NOTICE.md`). The license notices themselves (HDB-277)
//! travel with the binary the same way: `NOTICE.md` (Backlog.md MIT,
//! full Geist OFL summary and the transitive JavaScript notices) and
//! `Geist-OFL.txt` (the full SIL Open Font License 1.1 text) are embedded
//! and served under `/legal/`, and ride along in the static export and
//! the local installation, so every download carries them offline.

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};

const INDEX_HTML: &[u8] = include_bytes!("../../assets/web/index.html");
const APP_JS: &[u8] = include_bytes!("../../assets/web/chunk-sv6qq5ky.js");
const APP_CSS: &[u8] = include_bytes!("../../assets/web/chunk-t03whq8k.css");
const FAVICON_PNG: &[u8] = include_bytes!("../../assets/web/favicon-nj6r3f8v.png");
const NOTICE_MD: &[u8] = include_bytes!("../../assets/web/NOTICE.md");
const GEIST_OFL: &[u8] = include_bytes!("../../assets/web/Geist-OFL.txt");

/// Route of the hashed script asset referenced by the shell.
pub const APP_JS_PATH: &str = "/chunk-sv6qq5ky.js";
/// Route of the hashed stylesheet asset referenced by the shell.
pub const APP_CSS_PATH: &str = "/chunk-t03whq8k.css";
/// Route of the favicon asset referenced by the shell.
pub const FAVICON_PATH: &str = "/favicon-nj6r3f8v.png";
/// Route of the embedded license notices (Backlog.md MIT and transitive
/// JavaScript notices; HDB-277).
pub const NOTICE_PATH: &str = "/legal/NOTICE-web.md";
/// Route of the full Geist SIL Open Font License 1.1 text (HDB-277).
pub const GEIST_OFL_PATH: &str = "/legal/Geist-OFL.txt";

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

/// Serves the embedded frontend license notices.
pub async fn legal_notice() -> Response {
    asset_response(NOTICE_MD, "text/markdown;charset=utf-8")
}

/// Serves the full Geist OFL 1.1 text.
pub async fn geist_ofl() -> Response {
    asset_response(GEIST_OFL, "text/plain;charset=utf-8")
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
        ("NOTICE-web.md".to_string(), NOTICE_MD),
        ("Geist-OFL.txt".to_string(), GEIST_OFL),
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
    use super::{GEIST_OFL, NOTICE_MD, export_files, geist_ofl, legal_notice};
    use axum::body::to_bytes;

    #[test]
    fn export_snapshot_cannot_break_out_of_the_json_script_block() {
        let hostile = r#"{"title":"</script><script>alert(1)</script>"}"#;
        let page = render_export_page(hostile);
        assert!(!page.contains("</script><script>alert(1)"), "{page}");
        assert!(page.contains("<\\/script><script>alert(1)"), "{page}");
    }

    #[test]
    fn embedded_legal_texts_carry_mit_ofl_and_transitive_notices() {
        let notice = String::from_utf8_lossy(NOTICE_MD);
        assert!(notice.contains("MIT License"), "missing MIT heading");
        assert!(
            notice.contains("Copyright (c) 2025 Backlog.md"),
            "missing Backlog.md MIT copyright"
        );
        assert!(
            notice.contains("Permission is hereby granted"),
            "missing MIT permission text"
        );
        assert!(
            notice.contains("SIL Open Font License, Version 1.1"),
            "missing Geist OFL reference"
        );
        assert!(
            notice.contains("- unist-util-visit@5.2.0 "),
            "missing transitive notice line"
        );
        assert!(
            notice.contains("- boolbase@1.0.0 "),
            "missing declared-only transitive notice line"
        );
        let ofl = String::from_utf8_lossy(GEIST_OFL);
        assert!(ofl.starts_with("Copyright 2026 The Geist Project Authors"));
        assert!(ofl.contains("SIL OPEN FONT LICENSE Version 1.1 - 26 February 2007"));
        assert!(ofl.contains("OTHER DEALINGS IN THE FONT SOFTWARE"));
    }

    #[test]
    fn static_export_includes_the_legal_texts() {
        let files = export_files();
        let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
        assert!(names.contains(&"NOTICE-web.md"), "{names:?}");
        assert!(names.contains(&"Geist-OFL.txt"), "{names:?}");
        let notice = files
            .iter()
            .find(|(name, _)| name == "NOTICE-web.md")
            .map(|(_, body)| *body)
            .expect("NOTICE-web.md in export");
        assert_eq!(notice, NOTICE_MD);
        let ofl = files
            .iter()
            .find(|(name, _)| name == "Geist-OFL.txt")
            .map(|(_, body)| *body)
            .expect("Geist-OFL.txt in export");
        assert_eq!(ofl, GEIST_OFL);
    }

    #[tokio::test]
    async fn legal_routes_serve_their_texts() {
        let notice = legal_notice().await;
        assert_eq!(notice.status(), axum::http::StatusCode::OK);
        let notice_body = to_bytes(notice.into_body(), usize::MAX)
            .await
            .expect("notice body");
        assert!(!notice_body.is_empty());

        let ofl = geist_ofl().await;
        assert_eq!(ofl.status(), axum::http::StatusCode::OK);
        let ofl_body = to_bytes(ofl.into_body(), usize::MAX)
            .await
            .expect("ofl body");
        assert_eq!(&ofl_body[..], GEIST_OFL);
    }
}
