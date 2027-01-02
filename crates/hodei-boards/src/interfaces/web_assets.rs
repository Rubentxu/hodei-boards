//! Static client bundle served by the local API.
//!
//! The assets are the files served on `/` and under their hashed names,
//! embedded in the binary so the local API serves the client without a
//! network or build step. Since HDB-58 the script is a rebuild of the
//! pinned oracle source with the assignee fix, since HDB-59 also with
//! the client operability fixes, since HDB-60 also with the trash
//! (archived) view and the app-owned confirmation dialog, since
//! HDB-62 also with My work and saved queries, and since HDB-309 also
//! with the complete Studio frame (flush night rail, project selector,
//! 18 reference destinations and actor footer). Since HDB-373 the shell
//! also links the PWA manifest and registers the shell service worker
//! at serve time (both embedded like the shim, shell bytes untouched);
//! CSS and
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
/// HDB-288 WebMCP bridge shim served alongside the bundle; inert in
/// browsers without `navigator.modelContext`.
const WEBMCP_SHIM_JS: &[u8] = include_bytes!("../../assets/web/webmcp-shim.js");
/// HDB-373 shell service worker: runtime-caches the shell and static
/// assets so an offline reload still boots into the IndexedDB replica.
const SERVICE_WORKER_JS: &[u8] = include_bytes!("../../assets/web/sw.js");
/// HDB-373 installability manifest (PWA) linked from the served shell.
const SITE_MANIFEST: &[u8] = include_bytes!("../../assets/web/site.webmanifest");
const GEIST_OFL: &[u8] = include_bytes!("../../assets/web/Geist-OFL.txt");

/// Route of the hashed script asset referenced by the shell.
pub const APP_JS_PATH: &str = "/chunk-sv6qq5ky.js";
/// Route of the hashed stylesheet asset referenced by the shell.
pub const APP_CSS_PATH: &str = "/chunk-t03whq8k.css";
/// Route of the favicon asset referenced by the shell.
pub const FAVICON_PATH: &str = "/favicon-nj6r3f8v.png";
/// Route of the HDB-288 WebMCP bridge shim script.
pub const WEBMCP_SHIM_PATH: &str = "/webmcp-shim.js";
/// Route of the HDB-373 shell service worker script.
pub const SERVICE_WORKER_PATH: &str = "/sw.js";
/// Route of the HDB-373 PWA manifest.
pub const SITE_MANIFEST_PATH: &str = "/manifest.webmanifest";
/// Route of the embedded license notices (Backlog.md MIT and transitive
/// JavaScript notices; HDB-277).
pub const NOTICE_PATH: &str = "/legal/NOTICE-web.md";
/// Route of the full Geist SIL Open Font License 1.1 text (HDB-277).
pub const GEIST_OFL_PATH: &str = "/legal/Geist-OFL.txt";

/// Answers the single-page shell with the headers of the oracle.
///
/// The HDB-288 bridge shim tag is injected at serve time (the pinned
/// shell bytes stay untouched, and the static export keeps serving
/// the raw shell without a server-backed bridge). The shim script
/// loads before the deferred application module so its registration
/// interception is installed before the bundle registers its tools.
#[must_use]
pub fn index_response() -> Response {
    let mut html = String::from_utf8_lossy(INDEX_HTML).into_owned();
    // HDB-373: the PWA manifest link and the service-worker registration
    // ride the same serve-time injection as the shim (pinned shell bytes
    // untouched; the static export serves the raw shell and simply never
    // registers a worker). Registration is feature-detected and failures
    // are swallowed: offline capability is an enhancement, never a gate.
    let tag = format!(
        "<script src=\"{WEBMCP_SHIM_PATH}\"></script>\
         <link rel=\"manifest\" href=\"{SITE_MANIFEST_PATH}\">\
         <script>if('serviceWorker' in navigator){{window.addEventListener('load',\
         function(){{navigator.serviceWorker.register('{SERVICE_WORKER_PATH}')\
         .catch(function(){{}});}});}}</script>"
    );
    match html.find("</head>") {
        Some(index) => html.insert_str(index, &tag),
        None => html.push_str(&tag),
    }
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
        html.into_bytes(),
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

/// Serves the HDB-288 WebMCP bridge shim script.
pub async fn webmcp_shim() -> Response {
    asset_response(WEBMCP_SHIM_JS, "text/javascript;charset=utf-8")
}

/// Placeholder in `sw.js` replaced at serve time with the embedded
/// chunk revision (HDB-373/0173): the served chunk name is constant
/// while its content changes per rebuild, so the shell cache must be
/// named after the content, never a fixed `v1`.
const SERVICE_WORKER_REV_PLACEHOLDER: &str = "__HODEI_REV__";

/// Content revision of a byte slice: FNV-1a (64-bit) over the bytes,
/// hex-formatted. Deterministic across processes and rebuilds of the
/// same content; any content change yields a different revision (and
/// therefore different served SW bytes and cache name), which is all
/// the cache-busting contract needs.
fn chunk_revision(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The service worker as served: the raw script with the chunk
/// revision substituted, computed once per process.
fn rendered_service_worker() -> &'static [u8] {
    static RENDERED: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    RENDERED.get_or_init(|| {
        String::from_utf8_lossy(SERVICE_WORKER_JS)
            .replace(SERVICE_WORKER_REV_PLACEHOLDER, &chunk_revision(APP_JS))
            .into_bytes()
    })
}

/// Serves the HDB-373 shell service worker. `no-cache` lets the browser
/// revalidate worker updates promptly; `Service-Worker-Allowed: /`
/// scopes the worker to the whole origin even though it is served
/// from the root already.
pub async fn service_worker() -> Response {
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                "text/javascript;charset=utf-8".to_string(),
            ),
            (header::CACHE_CONTROL, "no-cache".to_string()),
            (
                axum::http::HeaderName::from_static("service-worker-allowed"),
                "/".to_string(),
            ),
        ],
        rendered_service_worker(),
    )
        .into_response()
}

/// Serves the HDB-373 PWA manifest.
pub async fn site_manifest() -> Response {
    asset_response(SITE_MANIFEST, "application/manifest+json;charset=utf-8")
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
        (
            SERVICE_WORKER_PATH.trim_start_matches('/').to_string(),
            rendered_service_worker(),
        ),
        (
            SITE_MANIFEST_PATH.trim_start_matches('/').to_string(),
            SITE_MANIFEST,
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
    use super::{
        chunk_revision, export_files, geist_ofl, index_response, legal_notice,
        rendered_service_worker, service_worker, site_manifest, webmcp_shim, APP_JS, GEIST_OFL,
        NOTICE_MD, SERVICE_WORKER_JS, SERVICE_WORKER_PATH, SERVICE_WORKER_REV_PLACEHOLDER,
        SITE_MANIFEST, SITE_MANIFEST_PATH, WEBMCP_SHIM_JS, WEBMCP_SHIM_PATH,
    };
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

    #[test]
    fn served_shell_injects_the_webmcp_shim_tag() {
        // The pinned shell bytes stay untouched; the tag exists only
        // in the served response, before </head>.
        assert!(!String::from_utf8_lossy(super::INDEX_HTML).contains(WEBMCP_SHIM_PATH));
        let response = index_response();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
    }

    #[tokio::test]
    async fn served_shell_body_loads_shim_before_head_close_without_credentials() {
        let response = index_response();
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("shell body");
        let html = String::from_utf8_lossy(&body);
        let tag = format!("<script src=\"{WEBMCP_SHIM_PATH}\"></script>");
        let tag_at = html.find(&tag).expect("shim tag served");
        let head_at = html.find("</head>").expect("head close");
        assert!(
            tag_at < head_at,
            "shim must load before the bundle module runs"
        );
        for needle in ["Bearer", "password", "api_key", "dapp"] {
            assert!(
                !html
                    .to_ascii_lowercase()
                    .contains(&needle.to_ascii_lowercase()),
                "served shell must not embed credential material ({needle})"
            );
        }
    }

    #[tokio::test]
    async fn webmcp_shim_is_feature_detected_and_carries_no_credentials() {
        let response = webmcp_shim().await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("shim body");
        assert_eq!(body.as_ref(), WEBMCP_SHIM_JS);
        let shim = String::from_utf8_lossy(WEBMCP_SHIM_JS);
        // Feature detection, never assumed support.
        assert!(shim.contains("navigator.modelContext"));
        assert!(shim.contains("typeof mc.registerTool"));
        // Consent gate and invalidation hooks are present.
        assert!(shim.contains("/api/webmcp/consent"));
        assert!(shim.contains("/api/webmcp/session/revoke"));
        assert!(shim.contains("webmcp-consent-confirm"));
        // Fail-closed interception verification (HDB-288 review B1)
        // and the explicit hosted-unauthenticated degradation are
        // part of the served contract, not silent fallbacks.
        assert!(shim.contains("wrappersActive"));
        assert!(shim.contains("__hodeiWebmcpState"));
        assert!(shim.contains("degraded-interception"));
        assert!(shim.contains("degraded-unauthenticated"));
        assert!(shim.contains("neutralizeSurface"));
        // No credential material embedded in the served script.
        for needle in ["Bearer ", "password", "secret"] {
            assert!(
                !shim
                    .to_ascii_lowercase()
                    .contains(&needle.to_ascii_lowercase()),
                "shim must not embed {needle}"
            );
        }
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

    #[tokio::test]
    async fn served_shell_links_manifest_and_registers_service_worker() {
        // HDB-373: pinned shell bytes stay untouched; the manifest link and
        // the feature-detected SW registration ride the serve-time tag.
        assert!(!String::from_utf8_lossy(super::INDEX_HTML).contains(SERVICE_WORKER_PATH));
        assert!(!String::from_utf8_lossy(super::INDEX_HTML).contains(SITE_MANIFEST_PATH));
        let response = index_response();
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("shell body");
        let html = String::from_utf8_lossy(&body);
        assert!(
            html.contains(&format!(
                "<link rel=\"manifest\" href=\"{SITE_MANIFEST_PATH}\">"
            )),
            "manifest link served: {html}"
        );
        assert!(
            html.contains("navigator.serviceWorker.register('/sw.js')"),
            "service worker registration served"
        );
        assert!(html.contains("'serviceWorker' in navigator"));
        for needle in ["Bearer ", "password", "api_key"] {
            assert!(
                !html
                    .to_ascii_lowercase()
                    .contains(&needle.to_ascii_lowercase()),
                "served shell must not embed credential material ({needle})"
            );
        }
    }

    #[tokio::test]
    async fn service_worker_and_manifest_routes_serve_their_assets() {
        let worker = service_worker().await;
        assert_eq!(worker.status(), axum::http::StatusCode::OK);
        let allowed = worker
            .headers()
            .get("service-worker-allowed")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        assert_eq!(allowed, "/");
        let worker_body = to_bytes(worker.into_body(), usize::MAX)
            .await
            .expect("worker body");
        assert_eq!(worker_body.as_ref(), rendered_service_worker());
        let worker_text = String::from_utf8_lossy(&worker_body);
        // API traffic is never cached; navigations fall back to the shell.
        assert!(worker_text.contains("startsWith(\"/api/\")"));
        assert!(worker_text.contains("caches.match(\"/\")"));
        // Scripts/styles are network-first with a cached fallback (0173).
        assert!(worker_text.contains("offline without a cached asset"));

        let manifest = site_manifest().await;
        assert_eq!(manifest.status(), axum::http::StatusCode::OK);
        let manifest_body = to_bytes(manifest.into_body(), usize::MAX)
            .await
            .expect("manifest body");
        assert_eq!(manifest_body.as_ref(), SITE_MANIFEST);
        let manifest_text = String::from_utf8_lossy(&manifest_body);
        assert!(manifest_text.contains("\"start_url\": \"/\""));
        assert!(manifest_text.contains("\"display\": \"standalone\""));
    }

    #[test]
    fn static_export_includes_worker_and_manifest() {
        let files = export_files();
        let names: Vec<&str> = files.iter().map(|(name, _)| name.as_str()).collect();
        assert!(names.contains(&"sw.js"), "{names:?}");
        assert!(names.contains(&"manifest.webmanifest"), "{names:?}");
        let worker = files
            .iter()
            .find(|(name, _)| name == "sw.js")
            .map(|(_, body)| *body)
            .expect("SW in export");
        assert_eq!(worker, rendered_service_worker());
    }

    #[test]
    fn chunk_revision_is_stable_for_same_content_and_changes_with_content() {
        // HDB-373/0173: a rebuild with a different chunk must yield a
        // different served SW (new cache name, old caches deleted on
        // activate), while the same content keeps the same revision.
        assert_eq!(chunk_revision(b"chunk-a"), chunk_revision(b"chunk-a"));
        assert_ne!(chunk_revision(b"chunk-a"), chunk_revision(b"chunk-b"));
        assert_ne!(chunk_revision(APP_JS), "");
    }

    #[test]
    fn served_service_worker_versions_its_cache_by_the_chunk_revision() {
        // The raw script carries the placeholder; served bytes never do,
        // and the cache name is the chunk revision, never a fixed v1.
        assert!(String::from_utf8_lossy(SERVICE_WORKER_JS)
            .contains(SERVICE_WORKER_REV_PLACEHOLDER));
        let served = String::from_utf8_lossy(rendered_service_worker());
        assert!(!served.contains(SERVICE_WORKER_REV_PLACEHOLDER), "{served}");
        assert!(
            served.contains(&format!(
                "hodei-boards-shell-{}",
                chunk_revision(APP_JS)
            )),
            "cache name must embed the chunk revision: {served}"
        );
        assert!(!served.contains("hodei-boards-shell-v1"), "{served}");
        // Activation deletes every cache that is not the current one.
        assert!(served.contains("name !== CACHE_NAME"));
    }
}
