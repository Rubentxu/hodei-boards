//! HDB-281 (KUBE-19) team-server composition tests.
//!
//! The composed process under test is the library composition:
//! the existing hosted router and the gated browser API merged on
//! one listener core, with administration on a separate router.
//! Two identities (alice, bob) in one account see only their
//! permitted records on BOTH surfaces; a third account (carol) is
//! cross-tenant denied; missing/invalid tokens and admin/user
//! credential confusion fail closed. Audit assertions read the one
//! sink composed into both surfaces. A real TLS socket round-trip
//! and binary-level fail-closed startup checks close the loop.
//! All identities and tokens are synthetic; no real secret exists.

use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::Router;
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::code_mode::DEFAULT_IMAGE;
use hodei_boards::code_mode_worker::WorkerSandboxExecutor;
use hodei_boards::team_server::{compose, compose_with_code_mode_worker, TeamConfig};
use hodei_boards_backlog::locks::sha256_hex;
use tower::ServiceExt;

const ALICE_TOKEN: &str = "alice-team-token-synthetic";
const BOB_TOKEN: &str = "bob-team-token-synthetic";
const CAROL_TOKEN: &str = "carol-team-token-synthetic";
const ADMIN_TOKEN: &str = "admin-team-token-synthetic";

const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:other:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:other:User/carol", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:other:WorkItem/TASK-1");
"#;

fn unique_dir(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "hdb281-team-{label}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ))
}

fn copy_fixture(label: &str) -> PathBuf {
    let source =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../compat/fixtures/hdb16-populated");
    let dest = unique_dir(label);
    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).expect("mkdir");
        for entry in std::fs::read_dir(from).expect("read_dir") {
            let entry = entry.expect("entry");
            let target = to.join(entry.file_name());
            if entry.path().is_dir() {
                copy_dir(&entry.path(), &target);
            } else {
                std::fs::copy(entry.path(), target).expect("copy file");
            }
        }
    }
    copy_dir(&source, &dest);
    dest
}

fn write_identities(path: &Path) {
    let line = |subject: &str, account: &str, kind: &str, token: &str| {
        format!(
            "{subject}\t{account}\t{kind}\t{}\n",
            sha256_hex(token.as_bytes())
        )
    };
    let text = format!(
        "{}{}{}{}",
        line(
            "hrn:hodei:iam:global:acme:User/alice",
            "acme",
            "user",
            ALICE_TOKEN
        ),
        line(
            "hrn:hodei:iam:global:acme:User/bob",
            "acme",
            "user",
            BOB_TOKEN
        ),
        line(
            "hrn:hodei:iam:global:other:User/carol",
            "other",
            "user",
            CAROL_TOKEN
        ),
        line(
            "hrn:hodei:iam:global:acme:ServiceAccount/admin",
            "acme",
            "admin",
            ADMIN_TOKEN
        ),
    );
    std::fs::write(path, text).expect("write identities");
}

fn self_signed_pems(dir: &Path) -> (PathBuf, PathBuf) {
    // Minted with the openssl CLI (same tool the evidence script
    // uses): a throwaway self-signed certificate for 127.0.0.1.
    // No certificate-generation dependency is carried for tests.
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    let output = std::process::Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-keyout",
            &key_path.to_string_lossy(),
            "-out",
            &cert_path.to_string_lossy(),
            "-days",
            "3650",
            "-nodes",
            "-subj",
            "/CN=127.0.0.1",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
            // End-entity shape: webpki rejects a CA certificate
            // presented as the server certificate.
            "-addext",
            "basicConstraints=critical,CA:FALSE",
            "-addext",
            "keyUsage=critical,digitalSignature,keyEncipherment",
            "-addext",
            "extendedKeyUsage=serverAuth",
        ])
        .output()
        .expect("openssl available for the loopback TLS test");
    assert!(
        output.status.success(),
        "openssl cert generation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    (cert_path, key_path)
}

struct Setup {
    config: TeamConfig,
    audit: Arc<InMemoryAuditSink>,
    _root: PathBuf,
}

fn setup(label: &str) -> Setup {
    let root = unique_dir(label);
    std::fs::create_dir_all(&root).expect("root");
    let project = copy_fixture(&format!("{label}-project"));
    let policy_path = root.join("policy.cedar");
    std::fs::write(&policy_path, POLICY).expect("write policy");
    let identities_path = root.join("identities.tsv");
    write_identities(&identities_path);
    let (cert_path, key_path) = self_signed_pems(&root);
    let config = TeamConfig {
        host: IpAddr::from([127, 0, 0, 1]),
        port: 6420,
        public_host: "127.0.0.1".to_string(),
        admin_host: IpAddr::from([127, 0, 0, 1]),
        admin_port: 6421,
        project,
        account: "acme".to_string(),
        source: "src-main".to_string(),
        project_id: "proj-main".to_string(),
        policy: policy_path,
        policy_revision: "test-rev1".to_string(),
        identities: identities_path,
        tls_cert: cert_path,
        tls_key: key_path,
        audit_file: None,
        code_mode: false,
        mcp_audience: String::new(),
        mcp_allowed_origins: Vec::new(),
    };
    Setup {
        config,
        audit: Arc::new(InMemoryAuditSink::new()),
        _root: root,
    }
}

async fn call(app: Router, method: &str, token: Option<&str>, uri: &str) -> (StatusCode, String) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("host", "127.0.0.1:6420");
    if let Some(token) = token {
        builder = builder.header("authorization", format!("Bearer {token}"));
    }
    let response = app
        .oneshot(builder.body(Body::empty()).expect("request"))
        .await
        .expect("response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&bytes).to_string())
}

/// AC1 (hosted API): each identity sees only its permitted record;
/// cross-account access is denied without revealing existence.
#[tokio::test]
async fn hosted_api_scopes_each_identity_to_permitted_records() {
    let setup = setup("hosted");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");
    let app = composition.public_router;

    let (status, body) = call(
        app.clone(),
        "GET",
        Some(ALICE_TOKEN),
        "/sources/acme/src-main/tasks",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "alice hosted list: {body}");
    assert!(body.contains("TASK-1"), "alice sees TASK-1: {body}");
    assert!(body.contains("Alpha"), "alice sees Alpha: {body}");
    assert!(
        !body.contains("TASK-2"),
        "alice must not see TASK-2: {body}"
    );
    assert!(!body.contains("Beta"), "alice must not see Beta: {body}");

    let (status, body) = call(
        app.clone(),
        "GET",
        Some(BOB_TOKEN),
        "/sources/acme/src-main/tasks",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "bob hosted list: {body}");
    assert!(body.contains("TASK-2"), "bob sees TASK-2: {body}");
    assert!(!body.contains("TASK-1"), "bob must not see TASK-1: {body}");
    assert!(!body.contains("Alpha"), "bob must not see Alpha: {body}");

    // Cross-account: existing and absent sources answer identically.
    let carol_existing = call(
        app.clone(),
        "GET",
        Some(CAROL_TOKEN),
        "/sources/acme/src-main/tasks",
    )
    .await;
    let carol_absent = call(
        app.clone(),
        "GET",
        Some(CAROL_TOKEN),
        "/sources/acme/missing/tasks",
    )
    .await;
    assert_eq!(carol_existing.0, StatusCode::FORBIDDEN);
    assert_eq!(carol_existing, carol_absent, "no existence oracle");

    // Single-record view: the work-item middleware denies before
    // the handler, identically for withheld and absent records.
    let alice_withheld = call(
        app.clone(),
        "GET",
        Some(ALICE_TOKEN),
        "/work-items/acme/TASK-2",
    )
    .await;
    let alice_absent = call(
        app.clone(),
        "GET",
        Some(ALICE_TOKEN),
        "/work-items/acme/TASK-99",
    )
    .await;
    assert_eq!(alice_withheld.0, StatusCode::FORBIDDEN);
    assert_eq!(
        alice_withheld, alice_absent,
        "no existence oracle on work items"
    );
    let (status, _) = call(
        app.clone(),
        "GET",
        Some(BOB_TOKEN),
        "/work-items/acme/TASK-1",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Project scope: permitted identities read it, carol does not.
    let (status, _) = call(
        app.clone(),
        "GET",
        Some(ALICE_TOKEN),
        "/projects/acme/proj-main",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(
        app.clone(),
        "GET",
        Some(CAROL_TOKEN),
        "/projects/acme/proj-main",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

/// AC1 (browser API): the gated compat API filters per identity
/// through the same evaluator; carol is tenant-mismatch denied.
#[tokio::test]
async fn browser_api_uses_same_authorization() {
    let setup = setup("browser");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");
    let app = composition.public_router;

    let (status, body) = call(app.clone(), "GET", Some(ALICE_TOKEN), "/api/tasks").await;
    assert_eq!(status, StatusCode::OK, "alice browser list: {body}");
    assert!(body.contains("TASK-1"), "alice browser sees TASK-1: {body}");
    assert!(
        !body.contains("Beta"),
        "alice browser must not see Beta: {body}"
    );

    let (status, body) = call(app.clone(), "GET", Some(BOB_TOKEN), "/api/tasks").await;
    assert_eq!(status, StatusCode::OK, "bob browser list: {body}");
    assert!(body.contains("TASK-2"), "bob browser sees TASK-2: {body}");
    assert!(
        !body.contains("TASK-1"),
        "bob browser must not see TASK-1: {body}"
    );
    assert!(
        !body.contains("Alpha"),
        "bob browser must not see Alpha: {body}"
    );

    // Single-record browser route denies the withheld record.
    let (status, body) = call(app.clone(), "GET", Some(BOB_TOKEN), "/api/tasks/TASK-1").await;
    assert_ne!(
        status,
        StatusCode::OK,
        "bob single TASK-1 must fail: {body}"
    );
    assert!(
        !body.contains("Alpha"),
        "bob single must not leak Alpha: {body}"
    );

    // Cross-tenant browser access is uniformly not found.
    let (status, body) = call(app.clone(), "GET", Some(CAROL_TOKEN), "/api/tasks").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "carol browser: {body}");
    assert!(!body.contains("Alpha"), "carol must not leak Alpha: {body}");
}

/// AC2 negatives on both surfaces: missing token, invalid token
/// and admin-as-user confusion fail closed; nothing falls back to
/// the unauthenticated local browser (every route demands auth).
#[tokio::test]
async fn missing_and_invalid_tokens_fail_closed_everywhere() {
    let setup = setup("negatives");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");
    let app = composition.public_router;

    for uri in [
        "/sources/acme/src-main/tasks",
        "/projects/acme/proj-main",
        "/api/tasks",
    ] {
        let (status, _) = call(app.clone(), "GET", None, uri).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "no token {uri}");
        let (status, _) = call(app.clone(), "GET", Some("mallory-forged"), uri).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "bad token {uri}");
        let (status, _) = call(app.clone(), "GET", Some(ADMIN_TOKEN), uri).await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "admin token is not a user {uri}"
        );
    }
}

/// AC1 audit: one sink records hosted-API and browser outcomes
/// for the same actors, and never carries a raw token.
#[tokio::test]
async fn shared_audit_sink_records_both_surfaces_without_secrets() {
    let setup = setup("audit");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");
    let app = composition.public_router;

    let _ = call(
        app.clone(),
        "GET",
        Some(ALICE_TOKEN),
        "/sources/acme/src-main/tasks",
    )
    .await;
    let _ = call(app.clone(), "GET", Some(ALICE_TOKEN), "/api/tasks").await;
    let _ = call(app.clone(), "GET", Some(BOB_TOKEN), "/api/tasks/TASK-1").await;
    let _ = call(app.clone(), "GET", None, "/api/tasks").await;

    let records = setup.audit.records();
    let rendered = format!("{records:?}");
    for token in [ALICE_TOKEN, BOB_TOKEN, CAROL_TOKEN, ADMIN_TOKEN] {
        assert!(
            !rendered.contains(token),
            "audit must never carry a raw token"
        );
    }
    assert!(
        records.iter().any(|r| r.actor.contains("User/alice")),
        "alice recorded: {records:?}"
    );
    assert!(
        records
            .iter()
            .any(|r| r.actor.contains("User/bob") && r.outcome.contains("denied")),
        "bob browser denial recorded: {records:?}"
    );
    assert!(
        records.iter().any(|r| r.actor == "unauthenticated"),
        "unauthenticated browser hit recorded: {records:?}"
    );
    assert!(
        records
            .iter()
            .all(|r| r.policy_revision.as_deref() != Some("")),
        "revisions stamped where the gate records: {records:?}"
    );
}

/// Administration is separated: only admin credentials read
/// diagnostics, user tokens never do, and the payload is counts
/// plus the bundle diagnostic (no tokens, subjects or policy text).
#[tokio::test]
async fn admin_surface_requires_admin_credentials_only() {
    let setup = setup("admin");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");
    let app = composition.admin_router;

    let (status, body) = call(app.clone(), "GET", None, "/admin/healthz").await;
    assert_eq!(status, StatusCode::OK, "admin health: {body}");
    assert!(body.contains("\"status\":\"ok\""), "{body}");

    let (status, _) = call(app.clone(), "GET", None, "/admin/diagnostics").await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "diagnostics needs admin token"
    );
    let (status, _) = call(app.clone(), "GET", Some(ALICE_TOKEN), "/admin/diagnostics").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "user token is not admin");
    let (status, _) = call(
        app.clone(),
        "GET",
        Some("mallory-forged"),
        "/admin/diagnostics",
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "forged token is not admin"
    );

    let (status, body) = call(app.clone(), "GET", Some(ADMIN_TOKEN), "/admin/diagnostics").await;
    assert_eq!(status, StatusCode::OK, "admin diagnostics: {body}");
    assert!(body.contains("test-rev1"), "diagnostic revision: {body}");
    assert!(body.contains("\"users\":3"), "identity counts: {body}");
    assert!(body.contains("\"admins\":1"), "identity counts: {body}");
    // The diagnostic names the declared schema (action names are
    // the public contract), never principals, tokens or policy text.
    for secret in [ALICE_TOKEN, BOB_TOKEN, ADMIN_TOKEN, "hrn:hodei:iam"] {
        assert!(
            !body.contains(secret),
            "diagnostics must not leak {secret}: {body}"
        );
    }
    assert!(
        !body.contains("User/alice"),
        "diagnostics carries no subjects: {body}"
    );
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind probe")
        .local_addr()
        .expect("probe addr")
        .port()
}

async fn https_get(
    addr: std::net::SocketAddr,
    cert_pem: &str,
    path: &str,
    token: Option<&str>,
) -> String {
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let provider = rustls::crypto::CryptoProvider::get_default()
        .expect("ring provider installed")
        .clone();
    let mut roots = rustls::RootCertStore::empty();
    let certs: Vec<_> = rustls_pemfile::certs(&mut std::io::Cursor::new(cert_pem.as_bytes()))
        .collect::<Result<Vec<_>, _>>()
        .expect("parse test cert");
    let _ = roots.add_parsable_certificates(certs);
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .expect("TLS 1.2/1.3 with the ring provider")
        .with_root_certificates(roots)
        .with_no_client_auth();
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    // The serve future binds inside the spawned task; retry until
    // the listener accepts (bounded, loopback only).
    let mut stream = None;
    for _ in 0..100 {
        if let Ok(connected) = tokio::net::TcpStream::connect(addr).await {
            stream = Some(connected);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let stream = stream.expect("connect to the composed TLS listener");
    let server_name = rustls::pki_types::ServerName::try_from("127.0.0.1").expect("server name");
    let mut tls = connector
        .connect(server_name, stream)
        .await
        .expect("TLS handshake with the composed cert");
    let mut request = format!("GET {path} HTTP/1.1\r\nhost: 127.0.0.1\r\nconnection: close\r\n");
    if let Some(token) = token {
        request.push_str(&format!("authorization: Bearer {token}\r\n"));
    }
    request.push_str("\r\n");
    tls.write_all(request.as_bytes())
        .await
        .expect("write request");
    let mut response = String::new();
    tls.read_to_string(&mut response)
        .await
        .expect("read response");
    response
}

/// AC1 over a real socket: the composed router serves HTTPS with
/// the configured certificate; alice reads her browser record,
/// anonymous callers are refused. Plain HTTP never answers here
/// (the TLS listener is the only public listener).
#[tokio::test]
async fn tls_socket_serves_composed_router() {
    let setup = setup("tls");
    let cert_pem = std::fs::read_to_string(&setup.config.tls_cert).expect("read cert pem");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");

    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let tls_config = axum_server::tls_rustls::RustlsConfig::from_pem_file(
        setup.config.tls_cert.clone(),
        setup.config.tls_key.clone(),
    )
    .await
    .expect("server TLS config from generated PEM");

    let port = free_port();
    let addr = std::net::SocketAddr::new(IpAddr::from([127, 0, 0, 1]), port);
    let handle = axum_server::Handle::new();
    // bind_rustls binds the listener at construction, so the port
    // accepts before the serve future is spawned.
    let bound = axum_server::bind_rustls(addr, tls_config).handle(handle.clone());
    let server = tokio::spawn(async move {
        bound
            .serve(composition.public_router.into_make_service())
            .await
    });

    let health = https_get(addr, &cert_pem, "/healthz", None).await;
    assert!(
        health.starts_with("HTTP/1.1 200"),
        "healthz over TLS: {health}"
    );

    let alice = https_get(addr, &cert_pem, "/api/tasks", Some(ALICE_TOKEN)).await;
    assert!(alice.starts_with("HTTP/1.1 200"), "alice over TLS: {alice}");
    assert!(
        alice.contains("Alpha"),
        "alice TLS body carries Alpha: {alice}"
    );

    let anonymous = https_get(addr, &cert_pem, "/api/tasks", None).await;
    assert!(
        anonymous.starts_with("HTTP/1.1 401"),
        "anonymous over TLS refused: {anonymous}"
    );
    assert!(
        !anonymous.contains("Alpha"),
        "refusal leaks nothing: {anonymous}"
    );

    handle.shutdown();
    let _ = server.await;
}

/// AC2 (process): without TLS keys, without identities, or with a
/// non-loopback admin bind the binary exits nonzero and never
/// prints a listening line (no local-browser fallback).
#[test]
fn binary_refuses_to_start_without_keys_or_loopback_admin() {
    let setup = setup("binary");
    let bin = env!("CARGO_BIN_EXE_hodei-boards");
    let base = |extra: &[(&str, &str)]| -> Vec<String> {
        let mut args = vec![
            "serve-team".to_string(),
            "--project".to_string(),
            setup.config.project.to_string_lossy().into_owned(),
            "--account".to_string(),
            "acme".to_string(),
            "--source".to_string(),
            "src-main".to_string(),
            "--project-id".to_string(),
            "proj-main".to_string(),
            "--policy".to_string(),
            setup.config.policy.to_string_lossy().into_owned(),
            "--identities".to_string(),
            setup.config.identities.to_string_lossy().into_owned(),
            "--tls-cert".to_string(),
            setup.config.tls_cert.to_string_lossy().into_owned(),
            "--tls-key".to_string(),
            setup.config.tls_key.to_string_lossy().into_owned(),
        ];
        for (flag, value) in extra {
            args.push(flag.to_string());
            args.push(value.to_string());
        }
        args
    };
    let run = |args: &[String]| {
        std::process::Command::new(bin)
            .args(args)
            .output()
            .expect("run binary")
    };

    let out = run(&base(&[("--tls-cert", "/nonexistent/team-cert.pem")]));
    // base() appended a second --tls-cert; last value wins in the
    // parser, and the missing file must refuse startup.
    assert!(!out.status.success(), "missing TLS cert must fail: {out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stderr.contains("TLS certificate"),
        "reason on stderr: {stderr}"
    );
    assert!(
        !stdout.contains("listening"),
        "never listens degraded: {stdout}"
    );

    let out = run(&base(&[("--admin-host", "0.0.0.0")]));
    assert!(
        !out.status.success(),
        "non-loopback admin must fail: {out:?}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("loopback"), "loopback reason: {stderr}");

    let mut no_identities = base(&[]);
    let pos = no_identities
        .iter()
        .position(|a| a == "--identities")
        .expect("flag");
    no_identities[pos + 1] = unique_dir("binary-noid")
        .join("absent.tsv")
        .to_string_lossy()
        .into_owned();
    let out = run(&no_identities);
    assert!(
        !out.status.success(),
        "missing identities must fail: {out:?}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("identities"), "identities reason: {stderr}");

    let out = run(&["serve-team".to_string(), "--help".to_string()]);
    assert!(out.status.success(), "help exits zero: {out:?}");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("serve-team"),
        "help names the command: {stdout}"
    );
}

/// The browser Host guard must accept the HTTP/2 `:authority`
/// (request URI authority, no Host header) for allowlisted names
/// and keep rejecting foreign authorities (HDB-281 TLS listener
/// speaks h2; browsers send no Host header there).
#[tokio::test]
async fn browser_guard_accepts_uri_authority_and_rejects_foreign() {
    let setup = setup("authority");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");
    let app = composition.public_router;

    let call_authority = |app: Router, uri: &'static str| async move {
        let request = Request::builder()
            .method("GET")
            .uri(uri)
            .header("authorization", format!("Bearer {ALICE_TOKEN}"))
            .body(Body::empty())
            .expect("request without Host header");
        let response = app.oneshot(request).await.expect("response");
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        (status, String::from_utf8_lossy(&bytes).to_string())
    };

    let (status, body) = call_authority(app.clone(), "http://127.0.0.1:6420/api/tasks").await;
    assert_eq!(status, StatusCode::OK, "URI authority allowlisted: {body}");
    assert!(
        body.contains("Alpha"),
        "alice via authority sees Alpha: {body}"
    );

    let (status, body) = call_authority(app.clone(), "http://evil.example:6420/api/tasks").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "foreign authority refused");
    assert!(
        !body.contains("Alpha"),
        "foreign authority leaks nothing: {body}"
    );
}

/// HDB-289 (AC2): with `--code-mode` requested but the worker
/// environment unverifiable (no podman at the configured path),
/// the team profile stays disabled, the server still composes,
/// and the admin diagnostics say exactly why. Without the flag
/// the profile reports `not_requested` and no worker is spawned.
#[tokio::test]
async fn code_mode_profile_stays_disabled_and_says_so_when_unverified() {
    // Requested but unverifiable.
    let mut disabled_setup = setup("hdb289-disabled");
    disabled_setup.config.code_mode = true;
    let audit_dyn: Arc<dyn hodei_boards::audit::AuditSink> = disabled_setup.audit.clone();
    let worker = WorkerSandboxExecutor::with_runtime(
        env!("CARGO_BIN_EXE_hodei-boards"),
        "/nonexistent-hdb289/podman",
        DEFAULT_IMAGE,
    );
    let composition = compose_with_code_mode_worker(&disabled_setup.config, audit_dyn, worker)
        .await
        .expect("composition still succeeds with the profile disabled");
    assert!(!composition.code_mode_profile.enabled);
    assert!(composition.code_mode_profile.requested);
    assert_eq!(
        composition.code_mode_profile.reasons,
        vec!["podman_missing".to_string()]
    );
    let (status, body) = call(
        composition.admin_router.clone(),
        "GET",
        Some(ADMIN_TOKEN),
        "/admin/diagnostics",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("\"codeMode\""), "{body}");
    assert!(body.contains("\"enabled\":false"), "{body}");
    assert!(body.contains("podman_missing"), "{body}");
    assert!(!body.contains(ALICE_TOKEN), "diagnostics leak: {body}");

    // Not requested: disabled by construction, no worker spawned.
    let setup = setup("hdb289-off");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition without code mode");
    assert!(!composition.code_mode_profile.enabled);
    assert!(!composition.code_mode_profile.requested);
    assert_eq!(
        composition.code_mode_profile.reasons,
        vec!["not_requested".to_string()]
    );
    let (status, body) = call(
        composition.admin_router.clone(),
        "GET",
        Some(ADMIN_TOKEN),
        "/admin/diagnostics",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("not_requested"), "{body}");
}

/// HDB-289 (AC2 positive branch): when `--code-mode` is requested
/// and the separate worker's environment verifies ready (real
/// rootless Podman + pinned image on this host), the composed
/// profile is enabled and the diagnostics say so with the quotas.
/// Prints NOT_RUN and returns when no verified environment exists.
#[tokio::test]
async fn code_mode_profile_enabled_when_worker_verifies() {
    let worker = WorkerSandboxExecutor::with_runtime(
        env!("CARGO_BIN_EXE_hodei-boards"),
        "podman",
        DEFAULT_IMAGE,
    );
    if !worker.team_profile(true).enabled {
        eprintln!("NOT_RUN: team worker environment unavailable locally");
        return;
    }
    let mut enabled_setup = setup("hdb289-enabled");
    enabled_setup.config.code_mode = true;
    let audit_dyn: Arc<dyn hodei_boards::audit::AuditSink> = enabled_setup.audit.clone();
    let composition = compose_with_code_mode_worker(&enabled_setup.config, audit_dyn, worker)
        .await
        .expect("composition with verified worker");
    assert!(composition.code_mode_profile.enabled, "{:?}", composition.code_mode_profile);
    assert!(composition.code_mode_profile.ready);
    assert_eq!(composition.code_mode_profile.quotas.max_concurrent, 2);
    let (status, body) = call(
        composition.admin_router.clone(),
        "GET",
        Some(ADMIN_TOKEN),
        "/admin/diagnostics",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.contains("\"enabled\":true"), "{body}");
    assert!(body.contains("\"maxConcurrent\":2"), "{body}");
    assert!(!body.contains(ALICE_TOKEN), "diagnostics leak: {body}");
    eprintln!("AC2-ENABLED profile=enabled maxConcurrent=2");
}
