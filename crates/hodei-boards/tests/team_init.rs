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
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tower::ServiceExt;

use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::team_init::{
    execute_until, InitConfig, InitStep, DEFAULT_INITIAL_SECRET_TTL_SECONDS,
};
use hodei_boards::team_server::{compose, parse_args};

const INITIAL_SECRET: &str = "synthetic-initial-one-use-secret-hdb423";
const ADMIN_SECRET: &str = "synthetic-admin-local-secret-hdb423";
const OTHER_SECRET: &str = "synthetic-other-user-secret-hdb423";
const DURABLE_SECRET: &str = "synthetic-durable-owner-secret-hdb423";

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

fn new_fixture(label: &str) -> Fixture {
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

fn append_durable_owner(fixture: &Fixture) {
    let path = fixture.data_dir.join(".hodei-boards/identities.tsv");
    let mut identities = std::fs::read_to_string(&path).expect("identities");
    identities.push_str(&format!(
        "hrn:hodei:iam:global:acme:User/owner\tacme\tuser\t{}\n",
        digest(DURABLE_SECRET)
    ));
    std::fs::write(&path, identities).expect("append durable owner");
}

fn explicit_args(fixture: &Fixture) -> Vec<String> {
    let state = fixture.data_dir.join(".hodei-boards");
    vec![
        "--project".to_string(),
        fixture.data_dir.to_string_lossy().into_owned(),
        "--account".to_string(),
        "acme".to_string(),
        "--source".to_string(),
        "src-main".to_string(),
        "--project-id".to_string(),
        "primary".to_string(),
        "--policy".to_string(),
        state.join("policy.cedar").to_string_lossy().into_owned(),
        "--identities".to_string(),
        state.join("identities.tsv").to_string_lossy().into_owned(),
        "--tls-cert".to_string(),
        fixture.cert.to_string_lossy().into_owned(),
        "--tls-key".to_string(),
        fixture.key.to_string_lossy().into_owned(),
    ]
}

fn reset_store_step_state(fixture: &Fixture) {
    let path = fixture.data_dir.join(".hodei-boards/init-state.json");
    let mut state = state_json(fixture);
    state["completedSteps"] = json!([]);
    state["ready"] = json!(false);
    std::fs::write(
        &path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&state).expect("state json")
        ),
    )
    .expect("rewrite state");
}

fn write_lock_owner(fixture: &Fixture, pid: u32, token: &str) {
    let dir = fixture.data_dir.join(".hodei-boards-init.lock");
    std::fs::create_dir_all(&dir).expect("lock dir");
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let owner = json!({
        "pid": pid,
        "token": token,
        "heartbeatAtUnixMs": now_ms,
    });
    std::fs::write(
        dir.join("owner.json"),
        format!(
            "{}\n",
            serde_json::to_string_pretty(&owner).expect("owner json")
        ),
    )
    .expect("write lock owner");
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
    let fixture = new_fixture("empty-init");
    std::fs::create_dir_all(&fixture.data_dir).expect("empty data dir");
    assert!(std::fs::read_dir(&fixture.data_dir)
        .unwrap()
        .next()
        .is_none());

    let plan_out = run_bin(&fixture.init_args("--plan"));
    let plan_text = String::from_utf8_lossy(&plan_out.stdout);
    assert!(
        plan_out.status.success(),
        "plan on empty dir: {plan_text} {}",
        String::from_utf8_lossy(&plan_out.stderr)
    );
    let plan_json: Value = serde_json::from_str(&plan_text).expect("plan json");
    assert_eq!(plan_json["state"], "empty");
    assert_eq!(plan_json["ready"], true);
    assert_eq!(plan_json["recoveryRequired"], false);
    assert!(
        std::fs::read_dir(&fixture.data_dir)
            .unwrap()
            .next()
            .is_none(),
        "plan must not write a byte"
    );

    let out = init_bin(&fixture);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "init failed: stdout={stdout} stderr={stderr}"
    );
    assert!(
        !stdout.contains(INITIAL_SECRET),
        "init must never emit the initial secret: {stdout}"
    );
    assert!(
        !stdout.contains(ADMIN_SECRET),
        "init must never emit the admin secret: {stdout}"
    );
    assert!(
        !stderr.contains(INITIAL_SECRET),
        "init stderr leaks no secret: {stderr}"
    );
    let report: Value = serde_json::from_str(&stdout).expect("init report json");
    assert_eq!(report["state"], "initialized");
    assert_eq!(report["ready"], true);

    // First project corpus exists and Git was never required.
    let config = fixture.data_dir.join("backlog/config.yml");
    assert!(config.is_file(), "backlog/config.yml written");
    assert!(
        !fixture.data_dir.join(".git").exists(),
        "no Git repository created"
    );

    // One workspace, one source and one project recorded.
    let registry = registry_json(&fixture);
    assert_eq!(registry["workspace"]["slug"], "core");
    assert_eq!(registry["workspace"]["name"], "Core");
    assert_eq!(registry["source"]["id"], "src-main");
    assert_eq!(registry["projects"].as_array().unwrap().len(), 1);
    assert_eq!(registry["projects"][0]["id"], "primary");
    assert_eq!(
        registry["projects"][0]["workspaceHrn"],
        registry["workspace"]["hrn"]
    );
    assert_eq!(registry["projects"][0]["ownerSource"], "src-main");

    // Digests only; the one-use initial secret is separate metadata
    // and never a durable user row; the admin digest is durable.
    let identities = std::fs::read_to_string(fixture.data_dir.join(".hodei-boards/identities.tsv"))
        .expect("identities");
    assert_eq!(
        identities
            .lines()
            .filter(|l| !l.starts_with('#') && !l.is_empty())
            .count(),
        1,
        "durable identities hold only the admin row: {identities}"
    );
    assert!(
        !identities.contains(&digest(INITIAL_SECRET)),
        "initial digest is not durable: {identities}"
    );
    assert!(identities.contains(&digest(ADMIN_SECRET)));
    assert!(!identities.contains(INITIAL_SECRET));
    assert!(!identities.contains(ADMIN_SECRET));
    let initial = initial_identity_json(&fixture);
    assert!(initial["usedAtUnix"].is_null());
    assert_eq!(initial["subject"], "hrn:hodei:iam:global:acme:User/owner");
    assert_eq!(initial["tokenDigest"], digest(INITIAL_SECRET));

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
    let fixture = new_fixture("concurrent");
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
    assert_eq!(
        rows.len(),
        1,
        "exactly one durable admin row; initial is one-use metadata: {rows:?}"
    );
    assert_eq!(
        rows.iter().filter(|row| row.contains("\tadmin\t")).count(),
        1
    );
    assert_eq!(
        rows.iter().filter(|row| row.contains("\tuser\t")).count(),
        0
    );
    assert!(!identities.contains(&digest(INITIAL_SECRET)));
    let state = state_json(&fixture);
    assert_eq!(state["ready"], true);
    let steps = state["completedSteps"].as_array().unwrap();
    assert_eq!(steps.len(), 4);
    let mut unique = std::collections::BTreeSet::new();
    for step in steps {
        assert!(
            unique.insert(step.as_str().unwrap().to_string()),
            "duplicate step {step}"
        );
    }
}

fn arc_args(args: &[String]) -> Arc<Vec<String>> {
    Arc::new(args.to_vec())
}

#[test]
fn interrupt_after_each_step_resumes_without_reemitting_credentials() {
    for halt in InitStep::ALL {
        let fixture = new_fixture(&format!("halt-{}", halt.id()));
        let config = fixture.config();
        let (first, artifacts_before) = if halt == InitStep::Store {
            let report = execute_until(&config, Some(halt)).expect("first pass");
            assert_eq!(report.state, "interrupted", "halt after {halt}");
            assert!(!report.ready);
            assert!(!fixture
                .data_dir
                .join(".hodei-boards/identities.tsv")
                .exists());
            (report, None)
        } else {
            let report = execute_until(&config, Some(halt)).expect("first pass");
            assert_eq!(report.state, "interrupted", "halt after {halt}");
            assert!(!report.ready);
            let identities =
                std::fs::read(fixture.data_dir.join(".hodei-boards/identities.tsv")).ok();
            let initial =
                std::fs::read(fixture.data_dir.join(".hodei-boards/initial-identity.json")).ok();
            (report, Some((identities, initial)))
        };
        assert!(!first.ready);

        let second = execute_until(&config, None).expect("resume pass");
        assert_eq!(second.state, "initialized", "resume after {halt}");
        assert!(second.ready);
        assert!(second
            .steps
            .iter()
            .all(|step| step.outcome == "already-done" || step.outcome == "executed"));
        for step in second.steps.iter().filter(|step| step.id <= halt) {
            assert_eq!(
                step.outcome, "already-done",
                "step {} must not rerun: {step:?}",
                step.id
            );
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
                    std::fs::read(fixture.data_dir.join(".hodei-boards/initial-identity.json"))
                        .ok(),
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
            assert!(
                !text.contains(INITIAL_SECRET),
                "{path} leaks initial secret"
            );
            assert!(!text.contains(ADMIN_SECRET), "{path} leaks admin secret");
        }
    }

    // CLI resume after an interrupted store step also works and prints no secret.
    let fixture = new_fixture("halt-cli-resume");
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
    let foreign = new_fixture("foreign-backlog");
    write_text(&foreign.data_dir.join("backlog/sentinel.txt"), "keep me\n");
    let out = init_bin(&foreign);
    assert!(!out.status.success(), "foreign backlog must refuse");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("recovery"),
        "names explicit recovery: {stderr}"
    );
    assert_eq!(
        std::fs::read_to_string(foreign.data_dir.join("backlog/sentinel.txt")).unwrap(),
        "keep me\n"
    );
    assert!(
        !foreign.data_dir.join(".hodei-boards").exists(),
        "no state written"
    );

    // Unknown managed state directory.
    let unknown = new_fixture("unknown-state");
    write_text(
        &unknown.data_dir.join(".hodei-boards/foreign.txt"),
        "foreign\n",
    );
    let out = init_bin(&unknown);
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("recovery"),
        "unknown state names recovery: {stderr}"
    );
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
    let changed = new_fixture("changed-secret");
    let config = changed.config();
    execute_until(&config, Some(InitStep::Store)).expect("halt store");
    write_text(&changed.initial_secret_file, "different-secret-value\n");
    let error = execute_until(&config, None).expect_err("changed secret must refuse");
    assert!(error.recovery_required(), "typed recovery: {error}");
    assert!(error.to_string().contains("recovery"));
    assert!(!changed
        .data_dir
        .join(".hodei-boards/identities.tsv")
        .exists());

    // Different account/source on the same volume: refuses untouched.
    let mismatch = new_fixture("mismatch-source");
    let mut config = mismatch.config();
    execute_until(&config, None).expect("init");
    let registry_before =
        std::fs::read(mismatch.data_dir.join(".hodei-boards/registry.json")).unwrap();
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
        fixture
            .root
            .join("audit.jsonl")
            .to_string_lossy()
            .into_owned(),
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

fn start_explicit_server(
    fixture: &Fixture,
    extra: &[(&str, String)],
) -> (ServerGuard, SocketAddr, SocketAddr) {
    let port = free_port();
    let admin_port = free_port();
    let mut args = vec!["serve-team".to_string()];
    args.extend(explicit_args(fixture));
    args.extend([
        "--host".to_string(),
        "127.0.0.1".to_string(),
        "--port".to_string(),
        port.to_string(),
        "--admin-host".to_string(),
        "127.0.0.1".to_string(),
        "--admin-port".to_string(),
        admin_port.to_string(),
        "--audit-file".to_string(),
        fixture
            .root
            .join("audit-explicit.jsonl")
            .to_string_lossy()
            .into_owned(),
    ]);
    for (flag, value) in extra {
        args.push(flag.to_string());
        args.push(value.clone());
    }
    let child = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn explicit serve-team");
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

async fn https_get(addr: SocketAddr, cert_pem: &str, path: &str, token: Option<&str>) -> String {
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
    tls.write_all(request.as_bytes())
        .await
        .expect("write request");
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
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write request");
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response).await;
    String::from_utf8_lossy(&response).to_string()
}

async fn plain_http_against(addr: SocketAddr) -> String {
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect tls port");
    let request = "GET /healthz HTTP/1.1\r\nhost: 127.0.0.1\r\nconnection: close\r\n\r\n";
    let _ = stream.write_all(request.as_bytes()).await;
    let mut response = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), stream.read_to_end(&mut response)).await;
    String::from_utf8_lossy(&response).to_string()
}

#[tokio::test]
async fn managed_server_enforces_tls_local_admin_default_deny_and_one_use_secret() {
    let fixture = new_fixture("managed-serve");
    let out = init_bin(&fixture);
    assert!(
        out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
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
    assert!(
        !plain.starts_with("HTTP/1.1 200"),
        "plain HTTP must not answer: {plain}"
    );

    // First use of the one-use initial secret succeeds and is consumed.
    let first = https_get(public_addr, &cert_pem, "/api/tasks", Some(INITIAL_SECRET)).await;
    assert!(
        first.starts_with("HTTP/1.1 200"),
        "first initial use: {first}"
    );
    let used = initial_identity_json(&fixture);
    assert!(used["usedAtUnix"].is_u64(), "consumption persisted: {used}");

    // Second use is refused.
    let second = https_get(public_addr, &cert_pem, "/api/tasks", Some(INITIAL_SECRET)).await;
    assert!(
        second.starts_with("HTTP/1.1 401"),
        "second initial use refused: {second}"
    );
    // Admin token is not a public user credential.
    let admin_public = https_get(public_addr, &cert_pem, "/api/tasks", Some(ADMIN_SECRET)).await;
    assert!(
        admin_public.starts_with("HTTP/1.1 401"),
        "admin credential never authenticates public users: {admin_public}"
    );
    // Local administration lives on loopback only and its
    // credential-gated diagnostics answers only to the admin digest.
    let admin_probe = http_get(admin_addr, "/admin/healthz", None).await;
    assert!(
        admin_probe.starts_with("HTTP/1.1 200"),
        "loopback admin probe: {admin_probe}"
    );
    let admin_ok = http_get(admin_addr, "/admin/diagnostics", Some(ADMIN_SECRET)).await;
    assert!(
        admin_ok.starts_with("HTTP/1.1 200"),
        "admin diagnostics: {admin_ok}"
    );
    let admin_anonymous = http_get(admin_addr, "/admin/diagnostics", None).await;
    assert!(
        admin_anonymous.starts_with("HTTP/1.1 401"),
        "admin anonymous: {admin_anonymous}"
    );
    let admin_user = http_get(admin_addr, "/admin/diagnostics", Some(INITIAL_SECRET)).await;
    assert!(
        admin_user.starts_with("HTTP/1.1 401"),
        "user token is not admin: {admin_user}"
    );

    // Restart: consumption persists across processes.
    drop(guard);
    let (guard2, public2, _admin2) = start_server(&fixture, &[]);
    let health2 = https_get(public2, &cert_pem, "/healthz", None).await;
    assert!(
        health2.starts_with("HTTP/1.1 200"),
        "restarted healthz: {health2}"
    );
    let after_restart = https_get(public2, &cert_pem, "/api/tasks", Some(INITIAL_SECRET)).await;
    assert!(
        after_restart.starts_with("HTTP/1.1 401"),
        "used secret stays refused after restart: {after_restart}"
    );
    drop(guard2);

    // Repeating the install does not reopen the consumed access.
    let used_before = initial_identity_json(&fixture)["usedAtUnix"].clone();
    let resume = init_bin(&fixture);
    assert!(
        resume.status.success(),
        "idempotent reinstall failed: {}",
        String::from_utf8_lossy(&resume.stderr)
    );
    assert_eq!(initial_identity_json(&fixture)["usedAtUnix"], used_before);
    let (guard3, public3, _admin3) = start_server(&fixture, &[]);
    let health3 = https_get(public3, &cert_pem, "/healthz", None).await;
    assert!(
        health3.starts_with("HTTP/1.1 200"),
        "third healthz: {health3}"
    );
    let reopened = https_get(public3, &cert_pem, "/api/tasks", Some(INITIAL_SECRET)).await;
    assert!(
        reopened.starts_with("HTTP/1.1 401"),
        "repeating install must not reopen access: {reopened}"
    );
    drop(guard3);
}

#[tokio::test]
async fn minimal_policy_denies_principals_other_than_the_initial_owner() {
    let fixture = new_fixture("default-deny");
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
    assert!(
        owner.starts_with("HTTP/1.1 200"),
        "initial owner permitted: {owner}"
    );
    drop(guard);
}

#[tokio::test]
async fn expired_initial_secret_is_rejected() {
    let fixture = new_fixture("expired");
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

#[tokio::test]
async fn explicit_mode_enforces_one_use_initial_secret_and_keeps_durable_users() {
    // Explicit flags over an unconsumed managed volume consume once.
    let fixture = new_fixture("explicit-one-use");
    assert!(init_bin(&fixture).status.success());
    append_durable_owner(&fixture);
    let cert_pem = std::fs::read_to_string(&fixture.cert).expect("cert pem");
    let (guard, public_addr, _admin) = start_explicit_server(&fixture, &[]);
    let health = https_get(public_addr, &cert_pem, "/healthz", None).await;
    assert!(
        health.starts_with("HTTP/1.1 200"),
        "explicit healthz: {health}"
    );
    let first = https_get(public_addr, &cert_pem, "/api/tasks", Some(INITIAL_SECRET)).await;
    assert!(
        first.starts_with("HTTP/1.1 200"),
        "explicit first initial use: {first}"
    );
    let second = https_get(public_addr, &cert_pem, "/api/tasks", Some(INITIAL_SECRET)).await;
    assert!(
        second.starts_with("HTTP/1.1 401"),
        "explicit mode must refuse a consumed initial secret: {second}"
    );
    let durable = https_get(public_addr, &cert_pem, "/api/tasks", Some(DURABLE_SECRET)).await;
    assert!(
        durable.starts_with("HTTP/1.1 200"),
        "durable credential must still work: {durable}"
    );
    drop(guard);

    // Reviewer reproduction: consume through --data-dir, then restart
    // with explicit flags over the same volume (no --data-dir).
    let consumed = new_fixture("explicit-consumed-repro");
    assert!(init_bin(&consumed).status.success());
    append_durable_owner(&consumed);
    let consumed_cert = std::fs::read_to_string(&consumed.cert).expect("cert pem");
    let (guard, public_addr, _admin) = start_server(&consumed, &[]);
    let health = https_get(public_addr, &consumed_cert, "/healthz", None).await;
    assert!(
        health.starts_with("HTTP/1.1 200"),
        "managed healthz: {health}"
    );
    let first = https_get(
        public_addr,
        &consumed_cert,
        "/api/tasks",
        Some(INITIAL_SECRET),
    )
    .await;
    assert!(
        first.starts_with("HTTP/1.1 200"),
        "managed first initial use: {first}"
    );
    assert!(
        initial_identity_json(&consumed)["usedAtUnix"].is_u64(),
        "managed use persists consumption"
    );
    drop(guard);
    let (guard, public_addr, _admin) = start_explicit_server(&consumed, &[]);
    let health = https_get(public_addr, &consumed_cert, "/healthz", None).await;
    assert!(
        health.starts_with("HTTP/1.1 200"),
        "explicit healthz over consumed volume: {health}"
    );
    let rejected = https_get(
        public_addr,
        &consumed_cert,
        "/api/tasks",
        Some(INITIAL_SECRET),
    )
    .await;
    assert!(
        rejected.starts_with("HTTP/1.1 401"),
        "explicit mode over consumed managed volume must reject initial secret: {rejected}"
    );
    let durable = https_get(
        public_addr,
        &consumed_cert,
        "/api/tasks",
        Some(DURABLE_SECRET),
    )
    .await;
    assert!(
        durable.starts_with("HTTP/1.1 200"),
        "durable credential works on explicit mode: {durable}"
    );
    drop(guard);

    // Expired initial secret in explicit mode: 401, not consumed.
    let expired = new_fixture("explicit-expired");
    let mut config = expired.config();
    config.initial_secret_ttl_seconds = 1;
    execute_until(&config, None).expect("init short ttl");
    append_durable_owner(&expired);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let expired_cert = std::fs::read_to_string(&expired.cert).expect("cert pem");
    let (guard, public_addr, _admin) = start_explicit_server(&expired, &[]);
    let health = https_get(public_addr, &expired_cert, "/healthz", None).await;
    assert!(
        health.starts_with("HTTP/1.1 200"),
        "expired explicit healthz: {health}"
    );
    let rejected = https_get(
        public_addr,
        &expired_cert,
        "/api/tasks",
        Some(INITIAL_SECRET),
    )
    .await;
    assert!(
        rejected.starts_with("HTTP/1.1 401"),
        "explicit mode must reject an expired initial secret: {rejected}"
    );
    let durable = https_get(
        public_addr,
        &expired_cert,
        "/api/tasks",
        Some(DURABLE_SECRET),
    )
    .await;
    assert!(
        durable.starts_with("HTTP/1.1 200"),
        "durable credential works when initial expired: {durable}"
    );
    assert!(
        initial_identity_json(&expired)["usedAtUnix"].is_null(),
        "expired initial secret is not consumed"
    );
    drop(guard);

    // Explicit mode detects managed state and enforces the gate.
    let parsed = parse_args(&explicit_args(&fixture)).expect("explicit parse");
    assert!(
        parsed.initial_identity.is_some(),
        "explicit flags over a managed volume detect one-use metadata"
    );
    // Managed --data-dir mode rejects a conflicting --policy-revision
    // instead of silently overriding the provisioned state.
    let managed_args = |revision: &str| {
        vec![
            "--data-dir".to_string(),
            fixture.data_dir.to_string_lossy().into_owned(),
            "--tls-cert".to_string(),
            fixture.cert.to_string_lossy().into_owned(),
            "--tls-key".to_string(),
            fixture.key.to_string_lossy().into_owned(),
            "--policy-revision".to_string(),
            revision.to_string(),
        ]
    };
    let error =
        parse_args(&managed_args("other-rev")).expect_err("conflicting policy revision must fail");
    assert!(
        error.contains("--policy-revision 'other-rev' conflicts with managed state 'team-1'"),
        "conflict error: {error}"
    );
    assert!(
        parse_args(&managed_args("team-1")).is_ok(),
        "matching policy revision is accepted"
    );
}

async fn mcp_post_initialize(
    fixture: &Fixture,
    token: &str,
    label: &str,
) -> (StatusCode, String, Vec<Value>) {
    let config = parse_args(&explicit_args(fixture)).expect("explicit parse");
    let audit = Arc::new(InMemoryAuditSink::new());
    let composition = compose(&config, audit).await.expect("compose explicit");
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-06-18",
            "capabilities": {},
            "clientInfo": {"name": label, "version": "0.1.0"}
        }
    });
    let request = Request::builder()
        .method("POST")
        .uri("/mcp/acme/primary")
        .header("host", "127.0.0.1:6420")
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("authorization", format!("Bearer {token}"))
        .body(Body::from(body.to_string()))
        .expect("request");
    let response = composition
        .public_router
        .clone()
        .oneshot(request)
        .await
        .expect("mcp response");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (
        status,
        String::from_utf8_lossy(&bytes).to_string(),
        composition.mcp_state.receipts(),
    )
}

#[tokio::test]
async fn mcp_explicit_mode_enforces_initial_one_use_and_expiry() {
    let fixture = new_fixture("mcp-explicit-one-use");
    assert!(init_bin(&fixture).status.success());
    append_durable_owner(&fixture);
    let (status, body, _receipts) = mcp_post_initialize(&fixture, INITIAL_SECRET, "first").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "first MCP initialize with the initial secret: {body}"
    );
    let (status, body, receipts) = mcp_post_initialize(&fixture, INITIAL_SECRET, "second").await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "second MCP use of the initial secret must be 401: {body}"
    );
    assert!(
        receipts
            .iter()
            .any(|entry| entry["outcome"] == "credential_used"),
        "MCP receipt records credential_used: {receipts:?}"
    );
    let (status, body, _receipts) = mcp_post_initialize(&fixture, DURABLE_SECRET, "durable").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "durable credential works on MCP: {body}"
    );

    let expired = new_fixture("mcp-explicit-expired");
    let mut config = expired.config();
    config.initial_secret_ttl_seconds = 1;
    execute_until(&config, None).expect("init short ttl");
    append_durable_owner(&expired);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let (status, body, receipts) = mcp_post_initialize(&expired, INITIAL_SECRET, "expired").await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "expired initial secret on MCP must be 401: {body}"
    );
    assert!(
        receipts
            .iter()
            .any(|entry| entry["outcome"] == "credential_expired"),
        "MCP receipt records credential_expired: {receipts:?}"
    );
    let (status, body, _receipts) =
        mcp_post_initialize(&expired, DURABLE_SECRET, "durable-expired").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "durable credential works when initial expired: {body}"
    );
}

#[test]
fn orphan_lock_from_dead_process_is_reaped_without_waiting_stale_window() {
    let fixture = new_fixture("orphan-lock");
    std::fs::create_dir_all(&fixture.data_dir).expect("data dir");
    let mut child = Command::new("sh")
        .arg("-c")
        .arg("exit 0")
        .spawn()
        .expect("spawn short-lived child");
    let dead_pid = child.id();
    let _ = child.wait();
    write_lock_owner(&fixture, dead_pid, "orphan-token");
    let started = Instant::now();
    let out = init_bin(&fixture);
    let elapsed = started.elapsed();
    assert!(
        out.status.success(),
        "init over dead-pid lock failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "orphan lock must not wait the stale window, took {elapsed:?}"
    );
    assert!(
        !fixture.data_dir.join(".hodei-boards-init.lock").exists(),
        "lock released after init"
    );
}

#[test]
fn live_foreign_lock_is_not_removed_and_recovers_when_owner_dies() {
    let fixture = new_fixture("foreign-lock");
    std::fs::create_dir_all(&fixture.data_dir).expect("data dir");
    let mut holder = Command::new("sleep")
        .arg("30")
        .spawn()
        .expect("spawn lock holder");
    write_lock_owner(&fixture, holder.id(), "foreign-live-token");
    let mut init = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .args(fixture.init_args("--init"))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn init");
    std::thread::sleep(Duration::from_millis(700));
    assert!(
        init.try_wait().expect("poll init").is_none(),
        "init must wait for a live foreign lock"
    );
    let owner_text =
        std::fs::read_to_string(fixture.data_dir.join(".hodei-boards-init.lock/owner.json"))
            .expect("foreign lock owner still present");
    let owner: Value = serde_json::from_str(&owner_text).expect("owner json");
    assert_eq!(
        owner["token"], "foreign-live-token",
        "foreign lock ownership must not be overwritten"
    );
    let _ = holder.kill();
    let _ = holder.wait();
    let killed = Instant::now();
    let out = init.wait_with_output().expect("wait init");
    let elapsed = killed.elapsed();
    assert!(
        out.status.success(),
        "init after holder death failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "dead holder lock must recover quickly, took {elapsed:?}"
    );
}

#[test]
fn resumes_cut_inside_store_step_when_owned_and_rejects_foreign_partial() {
    // Empty backlog directory without config.yml and matching init-state.
    let empty_partial = new_fixture("store-empty-backlog");
    let config = empty_partial.config();
    let first = execute_until(&config, Some(InitStep::Store)).expect("halt after store");
    assert_eq!(first.state, "interrupted");
    reset_store_step_state(&empty_partial);
    std::fs::remove_file(empty_partial.data_dir.join(".hodei-boards/registry.json"))
        .expect("remove registry");
    let backlog = empty_partial.data_dir.join("backlog");
    std::fs::remove_dir_all(&backlog).expect("clear backlog");
    std::fs::create_dir_all(&backlog).expect("empty backlog dir");
    let resumed = execute_until(&config, None).expect("resume empty partial backlog");
    assert!(resumed.ready);
    assert!(backlog.join("config.yml").is_file());
    assert!(empty_partial
        .data_dir
        .join(".hodei-boards/registry.json")
        .is_file());

    // Valid backlog corpus without registry manifest.
    let missing_registry = new_fixture("store-missing-registry");
    let config = missing_registry.config();
    let first = execute_until(&config, Some(InitStep::Store)).expect("halt after store");
    assert_eq!(first.state, "interrupted");
    reset_store_step_state(&missing_registry);
    std::fs::remove_file(
        missing_registry
            .data_dir
            .join(".hodei-boards/registry.json"),
    )
    .expect("remove registry");
    let resumed = execute_until(&config, None).expect("resume missing registry");
    assert!(resumed.ready);
    assert!(missing_registry
        .data_dir
        .join(".hodei-boards/registry.json")
        .is_file());
    let identities_before = std::fs::read(
        missing_registry
            .data_dir
            .join(".hodei-boards/identities.tsv"),
    )
    .expect("identities");
    let initial_before = std::fs::read(
        missing_registry
            .data_dir
            .join(".hodei-boards/initial-identity.json"),
    )
    .expect("initial metadata");
    let again = execute_until(&config, None).expect("idempotent resume");
    assert!(again.ready);
    assert_eq!(
        std::fs::read(
            missing_registry
                .data_dir
                .join(".hodei-boards/identities.tsv")
        )
        .expect("identities"),
        identities_before,
        "resume must not rewrite durable identities"
    );
    assert_eq!(
        std::fs::read(
            missing_registry
                .data_dir
                .join(".hodei-boards/initial-identity.json")
        )
        .expect("initial metadata"),
        initial_before,
        "resume must not reissue one-use metadata"
    );

    // Foreign content inside a partial backlog stays fail-closed.
    let foreign = new_fixture("store-foreign-backlog");
    let config = foreign.config();
    execute_until(&config, Some(InitStep::Store)).expect("halt after store");
    reset_store_step_state(&foreign);
    std::fs::remove_file(foreign.data_dir.join(".hodei-boards/registry.json"))
        .expect("remove registry");
    std::fs::remove_file(foreign.data_dir.join("backlog/config.yml")).expect("remove config");
    write_text(&foreign.data_dir.join("backlog/foreign.txt"), "foreign\n");
    let error = execute_until(&config, None).expect_err("foreign partial backlog must refuse");
    assert!(error.recovery_required());
    assert!(error.to_string().contains("recovery"));
    assert_eq!(
        std::fs::read_to_string(foreign.data_dir.join("backlog/foreign.txt")).unwrap(),
        "foreign\n"
    );
}
