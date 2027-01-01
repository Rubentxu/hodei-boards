//! HDB-423 (R14) team-server resumable initialization tests.
//!
//! Real binary and library runs over throwaway directories and
//! synthetic external secrets only; no real credential or data is
//! touched. Each acceptance criterion is exercised against the
//! actual initialization state machine and the composed server.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use hodei_boards::team_init::{
    execute_until, InitConfig, InitStep, DEFAULT_INITIAL_SECRET_TTL_SECONDS,
};

const INITIAL_SECRET: &str = "synthetic-initial-one-use-secret-hdb423";
const ADMIN_SECRET: &str = "synthetic-admin-local-secret-hdb423";
const OTHER_SECRET: &str = "synthetic-other-user-secret-hdb423";

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_dir(label: &str) -> PathBuf {
    let id = COUNTER.fetch_add(1, Ordering::Relaxed);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb423-{label}-{}-{id}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("create temp root");
    root
}

fn digest(value: &str) -> String {
    hodei_boards_backlog::locks::sha256_hex(value.as_bytes())
}

fn self_signed_pems(dir: &Path) -> (PathBuf, PathBuf) {
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    let output = Command::new("openssl")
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

fn write_text(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir parent");
    }
    std::fs::write(path, text).expect("write fixture");
}

struct Fixture {
    root: PathBuf,
    data_dir: PathBuf,
    initial_secret_file: PathBuf,
    admin_secret_file: PathBuf,
    cert: PathBuf,
    key: PathBuf,
}

fn fixture(label: &str) -> Fixture {
    let root = unique_dir(label);
    let data_dir = root.join("data");
    let initial_secret_file = root.join("secrets").join("initial.txt");
    let admin_secret_file = root.join("secrets").join("admin.txt");
    write_text(&initial_secret_file, &format!("{INITIAL_SECRET}\n"));
    write_text(&admin_secret_file, &format!("{ADMIN_SECRET}\n"));
    let (cert, key) = self_signed_pems(&root);
    Fixture {
        root,
        data_dir,
        initial_secret_file,
        admin_secret_file,
        cert,
        key,
    }
}

impl Fixture {
    fn config(&self) -> InitConfig {
        self.config_with_source("src-main")
    }

    fn config_with_source(&self, source: &str) -> InitConfig {
        InitConfig {
            data_dir: self.data_dir.clone(),
            account: "acme".to_string(),
            workspace: "core".to_string(),
            workspace_name: "Core".to_string(),
            project_id: "primary".to_string(),
            project_name: "Primary".to_string(),
            source: source.to_string(),
            initial_secret_file: self.initial_secret_file.clone(),
            admin_secret_file: self.admin_secret_file.clone(),
            initial_secret_ttl_seconds: DEFAULT_INITIAL_SECRET_TTL_SECONDS,
            tls_cert: self.cert.clone(),
            tls_key: self.key.clone(),
            json: false,
        }
    }

    fn init_args(&self, mode: &str) -> Vec<String> {
        vec![
            "serve-team".to_string(),
            mode.to_string(),
            "--json".to_string(),
            "--data-dir".to_string(),
            self.data_dir.to_string_lossy().into_owned(),
            "--account".to_string(),
            "acme".to_string(),
            "--workspace".to_string(),
            "core".to_string(),
            "--workspace-name".to_string(),
            "Core".to_string(),
            "--project-id".to_string(),
            "primary".to_string(),
            "--project-name".to_string(),
            "Primary".to_string(),
            "--source".to_string(),
            "src-main".to_string(),
            "--initial-secret-file".to_string(),
            self.initial_secret_file.to_string_lossy().into_owned(),
            "--admin-secret-file".to_string(),
            self.admin_secret_file.to_string_lossy().into_owned(),
            "--tls-cert".to_string(),
            self.cert.to_string_lossy().into_owned(),
            "--tls-key".to_string(),
            self.key.to_string_lossy().into_owned(),
        ]
    }
}

fn run_bin(args: &[String]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .args(args)
        .output()
        .expect("run hodei-boards binary")
}

fn init_bin(fixture: &Fixture) -> Output {
    run_bin(&fixture.init_args("--init"))
}

fn state_json(fixture: &Fixture) -> Value {
    let path = fixture.data_dir.join(".hodei-boards/init-state.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("state file")).expect("state json")
}

fn registry_json(fixture: &Fixture) -> Value {
    let path = fixture.data_dir.join(".hodei-boards/registry.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("registry file"))
        .expect("registry json")
}

fn initial_identity_json(fixture: &Fixture) -> Value {
    let path = fixture.data_dir.join(".hodei-boards/initial-identity.json");
    serde_json::from_str(&std::fs::read_to_string(path).expect("initial identity file"))
        .expect("initial identity json")
}

#[test]
fn plan_writes_nothing_and_init_creates_space_project_without_git() {
    let fixture = fixture("empty-init");
    std::fs::create_dir_all(&fixture.data_dir).expect("empty data dir");
    assert!(std::fs::read_dir(&fixture.data_dir).unwrap().next().is_none());

    let plan_out = run_bin(&fixture.init_args("--plan"));
    let plan_text = String::from_utf8_lossy(&plan_out.stdout);
    assert!(plan_out.status.success(), "plan on empty dir: {plan_text} {}", String::from_utf8_lossy(&plan_out.stderr));
    let plan_json: Value = serde_json::from_str(&plan_text).expect("plan json");
    assert_eq!(plan_json["state"], "empty");
    assert_eq!(plan_json["ready"], true);
    assert_eq!(plan_json["recoveryRequired"], false);
    assert!(
        std::fs::read_dir(&fixture.data_dir).unwrap().next().is_none(),
        "plan must not write a byte"
    );

    let out = init_bin(&fixture);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "init failed: stdout={stdout} stderr={stderr}");
    assert!(!stdout.contains(INITIAL_SECRET), "init must never emit the initial secret: {stdout}");
    assert!(!stdout.contains(ADMIN_SECRET), "init must never emit the admin secret: {stdout}");
    assert!(!stderr.contains(INITIAL_SECRET), "init stderr leaks no secret: {stderr}");
    let report: Value = serde_json::from_str(&stdout).expect("init report json");
    assert_eq!(report["state"], "initialized");
    assert_eq!(report["ready"], true);

    // First project corpus exists and Git was never required.
    let config = fixture.data_dir.join("backlog/config.yml");
    assert!(config.is_file(), "backlog/config.yml written");
    assert!(!fixture.data_dir.join(".git").exists(), "no Git repository created");

    // One workspace, one source and one project recorded.
    let registry = registry_json(&fixture);
    assert_eq!(registry["workspace"]["slug"], "core");
    assert_eq!(registry["workspace"]["name"], "Core");
    assert_eq!(registry["source"]["id"], "src-main");
    assert_eq!(registry["projects"].as_array().unwrap().len(), 1);
    assert_eq!(registry["projects"][0]["id"], "primary");
    assert_eq!(registry["projects"][0]["workspaceHrn"], registry["workspace"]["hrn"]);
    assert_eq!(registry["projects"][0]["ownerSource"], "src-main");

    // Digests only; the initial identity is unconsumed and expiring.
    let identities = std::fs::read_to_string(fixture.data_dir.join(".hodei-boards/identities.tsv"))
        .expect("identities");
    assert_eq!(identities.lines().filter(|l| !l.starts_with('#') && !l.is_empty()).count(), 2);
    assert!(identities.contains(&digest(INITIAL_SECRET)));
    assert!(identities.contains(&digest(ADMIN_SECRET)));
    assert!(!identities.contains(INITIAL_SECRET));
    assert!(!identities.contains(ADMIN_SECRET));
    let initial = initial_identity_json(&fixture);
    assert!(initial["usedAtUnix"].is_null());
    assert_eq!(initial["subject"], "hrn:hodei:iam:global:acme:User/owner");

    let state = state_json(&fixture);
    assert_eq!(state["ready"], true);
    assert_eq!(state["completedSteps"].as_array().unwrap().len(), 4);
    assert!(!state.to_string().contains(INITIAL_SECRET));

    let plan_after = run_bin(&fixture.init_args("--plan"));
    assert!(plan_after.status.success());
    let after_json: Value = serde_json::from_slice(&plan_after.stdout).expect("plan after json");
    assert_eq!(after_json["state"], "initialized");
    assert_eq!(after_json["ready"], true);
}

#[test]
fn two_concurrent_starts_create_single_identity_and_single_source() {
    let fixture = fixture("concurrent");
    std::fs::create_dir_all(&fixture.data_dir).expect("empty data dir");
    let args = arc_args(&fixture.init_args("--init"));
    let barrier = Arc::new(Barrier::new(3));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let args = Arc::clone(&args);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            run_bin(&args)
        }));
    }
    barrier.wait();
    for handle in handles {
        let out = handle.join().expect("join initializer");
        assert!(
            out.status.success(),
            "concurrent init failed: stdout={} stderr={}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let registry = registry_json(&fixture);
    assert_eq!(registry["source"]["id"], "src-main");
    assert_eq!(registry["projects"].as_array().unwrap().len(), 1);
    let identities = std::fs::read_to_string(fixture.data_dir.join(".hodei-boards/identities.tsv"))
        .expect("identities");
    let rows: Vec<&str> = identities
        .lines()
        .filter(|line| !line.starts_with('#') && !line.is_empty())
        .collect();
    assert_eq!(rows.len(), 2, "exactly one initial user and one admin: {rows:?}");
    assert_eq!(rows.iter().filter(|row| row.contains("\tuser\t")).count(), 1);
    let state = state_json(&fixture);
    assert_eq!(state["ready"], true);
    let steps = state["completedSteps"].as_array().unwrap();
    assert_eq!(steps.len(), 4);
    let mut unique = std::collections::BTreeSet::new();
    for step in steps {
        assert!(unique.insert(step.as_str().unwrap().to_string()), "duplicate step {step}");
    }
}

fn arc_args(args: &[String]) -> Arc<Vec<String>> {
    Arc::new(args.to_vec())
}

#[test]
fn interrupt_after_each_step_resumes_without_reemitting_credentials() {
    for halt in InitStep::ALL {
        let fixture = fixture(&format!("halt-{}", halt.id()));
        let config = fixture.config();
        let (first, artifacts_before) = if halt == InitStep::Store {
            let report = execute_until(&config, Some(halt)).expect("first pass");
            assert_eq!(report.state, "interrupted", "halt after {halt}");
            assert!(!report.ready);
            assert!(!fixture.data_dir.join(".hodei-boards/identities.tsv").exists());
            (report, None)
        } else {
            let report = execute_until(&config, Some(halt)).expect("first pass");
            assert_eq!(report.state, "interrupted", "halt after {halt}");
            assert!(!report.ready);
            let identities = std::fs::read(fixture.data_dir.join(".hodei-boards/identities.tsv")).ok();
            let initial = std::fs::read(fixture.data_dir.join(".hodei-boards/initial-identity.json")).ok();
            (report, Some((identities, initial)))
        };
        assert!(!first.ready);

        let second = execute_until(&config, None).expect("resume pass");
        assert_eq!(second.state, "initialized", "resume after {halt}");
        assert!(second.ready);
        assert!(second.steps.iter().all(|step| step.outcome == "already-done" || step.outcome == "executed"));
        for step in second.steps.iter().filter(|step| step.id <= halt) {
            assert_eq!(step.outcome, "already-done", "step {} must not rerun: {step:?}", step.id);
        }
        if let Some((identities, initial)) = artifacts_before {
            if let Some(identities) = identities {
                assert_eq!(
                    std::fs::read(fixture.data_dir.join(".hodei-boards/identities.tsv")).ok(),
                    Some(identities),
                    "resume must not rewrite credentials after {halt}"
                );
            }
            if let Some(initial) = initial {
                assert_eq!(
                    std::fs::read(fixture.data_dir.join(".hodei-boards/initial-identity.json")).ok(),
                    Some(initial),
                    "resume must not re-issue one-use metadata after {halt}"
                );
            }
        }
        assert_eq!(state_json(&fixture)["ready"], true);
        // Never emitted anywhere in managed state.
        for path in [
            ".hodei-boards/init-state.json",
            ".hodei-boards/identities.tsv",
            ".hodei-boards/policy.cedar",
            ".hodei-boards/registry.json",
            ".hodei-boards/initial-identity.json",
        ] {
            let text = std::fs::read_to_string(fixture.data_dir.join(path)).expect(path);
            assert!(!text.contains(INITIAL_SECRET), "{path} leaks initial secret");
            assert!(!text.contains(ADMIN_SECRET), "{path} leaks admin secret");
        }
    }

    // CLI resume after an interrupted store step also works and prints no secret.
    let fixture = fixture("halt-cli-resume");
    let config = fixture.config();
    let report = execute_until(&config, Some(InitStep::Store)).expect("halt store");
    assert_eq!(report.state, "interrupted");
    let out = init_bin(&fixture);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "CLI resume failed: {stdout} {stderr}");
    assert!(!stdout.contains(INITIAL_SECRET));
    assert!(!stdout.contains(ADMIN_SECRET));
    assert_eq!(state_json(&fixture)["ready"], true);
}

#[test]
fn unknown_or_foreign_partial_volume_requires_explicit_recovery() {
    // Foreign partial volume: existing backlog without managed state.
    let foreign = fixture("foreign-backlog");
    write_text(&foreign.data_dir.join("backlog/sentinel.txt"), "keep me\n");
    let out = init_bin(&foreign);
    assert!(!out.status.success(), "foreign backlog must refuse");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("recovery"), "names explicit recovery: {stderr}");
    assert_eq!(
        std::fs::read_to_string(foreign.data_dir.join("backlog/sentinel.txt")).unwrap(),
        "keep me\n"
    );
    assert!(!foreign.data_dir.join(".hodei-boards").exists(), "no state written");

    // Unknown managed state directory.
    let unknown = fixture("unknown-state");
    write_text(&unknown.data_dir.join(".hodei-boards/foreign.txt"), "foreign\n");
    let out = init_bin(&unknown);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("recovery"), "unknown state names recovery: {stderr}");
    assert_eq!(
        std::fs::read_to_string(unknown.data_dir.join(".hodei-boards/foreign.txt")).unwrap(),
        "foreign\n"
    );

    let plan_out = run_bin(&unknown.init_args("--plan"));
    assert!(!plan_out.status.success(), "blocked plan exits nonzero");
    let plan_json: Value = serde_json::from_slice(&plan_out.stdout).expect("blocked plan json");
    assert_eq!(plan_json["ready"], false);
    assert_eq!(plan_json["recoveryRequired"], true);

    // External secret changed on resume: never overwrite or reissue.
    let changed = fixture("changed-secret");
    let config = changed.config();
    execute_until(&config, Some(InitStep::Store)).expect("halt store");
    write_text(&changed.initial_secret_file, "different-secret-value\n");
    let error = execute_until(&config, None).expect_err("changed secret must refuse");
    assert!(error.recovery_required(), "typed recovery: {error}");
    assert!(error.to_string().contains("recovery"));
    assert!(!changed.data_dir.join(".hodei-boards/identities.tsv").exists());

    // Different account/source on the same volume: refuses untouched.
    let mismatch = fixture("mismatch-source");
    let mut config = mismatch.config();
    execute_until(&config, None).expect("init");
    let registry_before = std::fs::read(mismatch.data_dir.join(".hodei-boards/registry.json")).unwrap();
    config.source = "other-source".to_string();
    let error = execute_until(&config, None).expect_err("different source must refuse");
    assert!(error.recovery_required());
    assert!(error.to_string().contains("recovery"));
    assert_eq!(
        std::fs::read(mismatch.data_dir.join(".hodei-boards/registry.json")).unwrap(),
        registry_before
    );
}

struct ServerGuard {
    child: Child,
}

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind probe")
        .local_addr()
        .expect("probe addr")
        .port()
}

fn start_server(
    fixture: &Fixture,
    extra: &[(&str, String)],
) -> (ServerGuard, SocketAddr, SocketAddr) {
    let port = free_port();
    let admin_port = free_port();
    let mut args = vec![
        "serve-team".to_string(),
        "--data-dir".to_string(),
        fixture.data_dir.to_string_lossy().into_owned(),
        "--tls-cert".to_string(),
        fixture.cert.to_string_lossy().into_owned(),
        "--tls-key".to_string(),
        fixture.key.to_string_lossy().into_owned(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        port.to_string(),
        "--admin-host".to_string(),
        "127.0.0.1".to_string(),
        "--admin-port".to_string(),
        admin_port.to_string(),
        "--audit-file".to_string(),
        fixture.root.join("audit.jsonl").to_string_lossy().into_owned(),
    ];
    for (flag, value) in extra {
        args.push(flag.to_string());
        args.push(value.clone());
    }
    let child = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn serve-team");
    (
        ServerGuard { child },
        SocketAddr::new(IpAddr::from([127, 0, 0, 1]), port),
        SocketAddr::new(IpAddr::from([127, 0, 0, 1]), admin_port),
    )
}

async fn connect_retry(addr: SocketAddr) -> tokio::net::TcpStream {
    for _ in 0..300 {
        if let Ok(stream) = tokio::net::TcpStream::connect(addr).await {
            return stream;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("listener {addr} never accepted");
}

async fn https_get(
    addr: SocketAddr,
    cert_pem: &str,
    path: &str,
    token: Option<&str>,
) -> String {
    let mut roots = rustls::RootCertStore::empty();
    let certs: Vec<_> = rustls_pemfile::certs(&mut std::io::Cursor::new(cert_pem.as_bytes()))
        .collect::<Result<Vec<_>, _>>()
        .expect("parse test cert");
    let _ = roots.add_parsable_certificates(certs);
    let config = hodei_boards::tls_config::client_config(roots)
        .expect("TLS 1.2/1.3 with the central provider");
    let connector = tokio_rustls::TlsConnector::from(Arc::new(config));
    let stream = connect_retry(addr).await;
    let server_name = rustls::pki_types::ServerName::try_from("127.0.0.1").expect("server name");
    let mut tls = connector
        .connect(server_name, stream)
        .await
        .expect("TLS handshake");
    let mut request = format!("GET {path} HTTP/1.1\r\nhost: 127.0.0.1\r\nconnection: close\r\n");
    if let Some(token) = token {
        request.push_str(&format!("authorization: Bearer {token}\r\n"));
    }
    request.push_str("\r\n");
    tls.write_all(request.as_bytes()).await.expect("write request");
    let mut response = String::new();
    let _ = tls.read_to_string(&mut response).await;
    response
}

async fn http_get(addr: SocketAddr, path: &str, token: Option<&str>) -> String {
    let mut stream = connect_retry(addr).await;
    let mut request = format!("GET {path} HTTP/1.1\r\nhost: 127.0.0.1\r\nconnection: close\r\n");
    if let Some(token) = token {
        request.push_str(&format!("authorization: Bearer {token}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.expect("write request");
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response).await;
    String::from_utf8_lossy(&response).to_string()
}

async fn plain_http_against(addr: SocketAddr) -> String {
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect tls port");
    let request = "GET /healthz HTTP/1.1\r\nhost: 127.0.0.1\r\nconnection: close\r\n\r\n";
    let _ = stream.write_all(request.as_bytes()).await;
    let mut response = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut response)).await;
    String::from_utf8_lossy(&response).to_string()
}

#[tokio::test]
async fn managed_server_enforces_tls_local_admin_default_deny_and_one_use_secret() {
    let fixture = fixture("managed-serve");
    let out = init_bin(&fixture);
    assert!(out.status.success(), "init failed: {}", String::from_utf8_lossy(&out.stderr));
    let cert_pem = std::fs::read_to_string(&fixture.cert).expect("cert pem");

    // Non-loopback administration is refused before serving.
    let mut bad_args = fixture.init_args("--init");
    bad_args.clear();
    bad_args.extend([
        "serve-team".to_string(),
        "--data-dir".to_string(),
        fixture.data_dir.to_string_lossy().into_owned(),
        "--tls-cert".to_string(),
        fixture.cert.to_string_lossy().into_owned(),
        "--tls-key".to_string(),
        fixture.key.to_string_lossy().into_owned(),
        "--port".to_string(),
        free_port().to_string(),
        "--admin-host".to_string(),
        "0.0.0.0".to_string(),
        "--admin-port".to_string(),
        free_port().to_string(),
    ]);
    let bad = run_bin(&bad_args);
    assert!(!bad.status.success());
    assert!(
        String::from_utf8_lossy(&bad.stderr).contains("loopback"),
        "admin must stay local: {}",
        String::from_utf8_lossy(&bad.stderr)
    );

    let server = start_server(&fixture, &[]);
    let (guard, public_addr, admin_addr) = server;
    let health = https_get(public_addr, &cert_pem, "/healthz", None).await;
    assert!(health.starts_with("HTTP/1.1 200"), "TLS healthz: {health}");
    let plain = plain_http_against(public_addr).await;
    assert!(!plain.starts_with("HTTP/1.1 200"), "plain HTTP must not answer: {plain}");

    // First use of the one-use initial secret succeeds and is consumed.
    let first = https_get(public_addr, &cert_pem, "/api/tasks", Some(INITIAL_SECRET)).await;
    assert!(first.starts_with("HTTP/1.1 200"), "first initial use: {first}");
    let used = initial_identity_json(&fixture);
    assert!(used["usedAtUnix"].is_u64(), "consumption persisted: {used}");

    // Second use is refused.
    let second = https_get(public_addr, &cert_pem, "/api/tasks", Some(INITIAL_SECRET)).await;
    assert!(second.starts_with("HTTP/1.1 401"), "second initial use refused: {second}");
    // Admin token is not a public user credential.
    let admin_public = https_get(public_addr, &cert_pem, "/api/tasks", Some(ADMIN_SECRET)).await;
    assert!(
        admin_public.starts_with("HTTP/1.1 401"),
        "admin credential never authenticates public users: {admin_public}"
    );
    // Local administration lives on loopback only and its
    // credential-gated diagnostics answers only to the admin digest.
    let admin_probe = http_get(admin_addr, "/admin/healthz", None).await;
    assert!(admin_probe.starts_with("HTTP/1.1 200"), "loopback admin probe: {admin_probe}");
    let admin_ok = http_get(admin_addr, "/admin/diagnostics", Some(ADMIN_SECRET)).await;
    assert!(admin_ok.starts_with("HTTP/1.1 200"), "admin diagnostics: {admin_ok}");
    let admin_anonymous = http_get(admin_addr, "/admin/diagnostics", None).await;
    assert!(admin_anonymous.starts_with("HTTP/1.1 401"), "admin anonymous: {admin_anonymous}");
    let admin_user = http_get(admin_addr, "/admin/diagnostics", Some(INITIAL_SECRET)).await;
    assert!(admin_user.starts_with("HTTP/1.1 401"), "user token is not admin: {admin_user}");

    // Restart: consumption persists across processes.
    drop(guard);
    let (guard2, public2, _admin2) = start_server(&fixture, &[]);
    let health2 = https_get(public2, &cert_pem, "/healthz", None).await;
    assert!(health2.starts_with("HTTP/1.1 200"), "restarted healthz: {health2}");
    let after_restart = https_get(public2, &cert_pem, "/api/tasks", Some(INITIAL_SECRET)).await;
    assert!(
        after_restart.starts_with("HTTP/1.1 401"),
        "used secret stays refused after restart: {after_restart}"
    );
    drop(guard2);

    // Repeating the install does not reopen the consumed access.
    let used_before = initial_identity_json(&fixture)["usedAtUnix"].clone();
    let resume = init_bin(&fixture);
    assert!(resume.status.success(), "idempotent reinstall failed: {}", String::from_utf8_lossy(&resume.stderr));
    assert_eq!(initial_identity_json(&fixture)["usedAtUnix"], used_before);
    let (guard3, public3, _admin3) = start_server(&fixture, &[]);
    let health3 = https_get(public3, &cert_pem, "/healthz", None).await;
    assert!(health3.starts_with("HTTP/1.1 200"), "third healthz: {health3}");
    let reopened = https_get(public3, &cert_pem, "/api/tasks", Some(INITIAL_SECRET)).await;
    assert!(
        reopened.starts_with("HTTP/1.1 401"),
        "repeating install must not reopen access: {reopened}"
    );
    drop(guard3);
}

#[tokio::test]
async fn minimal_policy_denies_principals_other_than_the_initial_owner() {
    let fixture = fixture("default-deny");
    assert!(init_bin(&fixture).status.success());
    // Append a second account user to the identities fixture; the
    // minimal policy must still deny every action for it.
    let identities_path = fixture.data_dir.join(".hodei-boards/identities.tsv");
    let mut identities = std::fs::read_to_string(&identities_path).expect("identities");
    identities.push_str(&format!(
        "hrn:hodei:iam:global:acme:User/other\tacme\tuser\t{}\n",
        digest(OTHER_SECRET)
    ));
    std::fs::write(&identities_path, identities).expect("append user");
    let cert_pem = std::fs::read_to_string(&fixture.cert).expect("cert pem");
    let (guard, public_addr, _admin) = start_server(&fixture, &[]);
    let health = https_get(public_addr, &cert_pem, "/healthz", None).await;
    assert!(health.starts_with("HTTP/1.1 200"), "healthz: {health}");

    let denied = https_get(public_addr, &cert_pem, "/api/tasks", Some(OTHER_SECRET)).await;
    assert!(
        denied.starts_with("HTTP/1.1 403"),
        "unlisted principal denied by default: {denied}"
    );
    let denied_project = https_get(
        public_addr,
        &cert_pem,
        "/projects/acme/primary",
        Some(OTHER_SECRET),
    )
    .await;
    assert!(
        !denied_project.starts_with("HTTP/1.1 200"),
        "unlisted principal denied on project route: {denied_project}"
    );
    // The permitted initial owner still reads once.
    let owner = https_get(public_addr, &cert_pem, "/api/tasks", Some(INITIAL_SECRET)).await;
    assert!(owner.starts_with("HTTP/1.1 200"), "initial owner permitted: {owner}");
    drop(guard);
}

#[tokio::test]
async fn expired_initial_secret_is_rejected() {
    let fixture = fixture("expired");
    let mut config = fixture.config();
    config.initial_secret_ttl_seconds = 1;
    execute_until(&config, None).expect("init with 1s ttl");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let cert_pem = std::fs::read_to_string(&fixture.cert).expect("cert pem");
    let (guard, public_addr, _admin) = start_server(&fixture, &[]);
    let health = https_get(public_addr, &cert_pem, "/healthz", None).await;
    assert!(health.starts_with("HTTP/1.1 200"), "healthz: {health}");
    let expired = https_get(public_addr, &cert_pem, "/api/tasks", Some(INITIAL_SECRET)).await;
    assert!(
        expired.starts_with("HTTP/1.1 401"),
        "expired initial secret must not enter: {expired}"
    );
    let state = initial_identity_json(&fixture);
    assert!(
        state["usedAtUnix"].is_null(),
        "expired secret is rejected, not consumed: {state}"
    );
    drop(guard);
}
