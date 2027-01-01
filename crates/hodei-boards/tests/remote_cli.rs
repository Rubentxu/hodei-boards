//! HDB-287 (KUBE-23) authenticated remote CLI tests.
//!
//! The library flow runs against the composed team server over a
//! real TLS socket (loopback, ephemeral openssl certificate) with
//! an in-memory credential store; the binary flow spawns the real
//! `serve-team` process and drives the real client binary through
//! login, profile switch, create, revision re-read and logout,
//! plus the fail-closed negatives: no network and a forged token
//! must produce typed `REMOTE_*` errors and never write into the
//! local project in the working directory. All tokens are
//! synthetic; no real secret exists.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::interfaces::remote_cli::{
    fetch_discovery, login, logout, resolve_client, select_profile, use_profile, CredentialRef,
    LoginRequest, RemoteClient, RemoteProfile, MAX_RESPONSE_BYTES,
};
use hodei_boards::team_server::{compose, TeamConfig};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::{CredentialError, CredentialStore, CREDENTIAL_SERVICE};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ALICE_TOKEN: &str = "alice-team-token-synthetic";
const ADMIN_TOKEN: &str = "admin-team-token-synthetic";

// TASK-13 is the next id after the populated fixture (TASK-1, 2,
// 10, 12 active); TASK-14/15 permits keep the test honest if the
// allocator ever skips.
const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-13");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-13");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-14");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-14");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-15");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-15");
"#;

fn unique_dir(label: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "hdb287-remote-{label}-{}-{}",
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
        "{}{}",
        line(
            "hrn:hodei:iam:global:acme:User/alice",
            "acme",
            "user",
            ALICE_TOKEN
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

struct Setup {
    config: TeamConfig,
    audit: Arc<InMemoryAuditSink>,
    root: PathBuf,
    cert: PathBuf,
}

/// Same permits as [`POLICY`] but for the second serve-team
/// instance's project (`proj-b`), so the binary flow can switch
/// between two distinguishable servers/projects.
const POLICY_B: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-b");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-13");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-13");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-14");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-14");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-15");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-15");
"#;

fn setup(label: &str) -> Setup {
    setup_with_project(label, "proj-main", POLICY)
}

fn setup_with_project(label: &str, project_id: &str, policy: &str) -> Setup {
    let root = unique_dir(label);
    std::fs::create_dir_all(&root).expect("root");
    let project = copy_fixture(&format!("{label}-project"));
    let policy_path = root.join("policy.cedar");
    std::fs::write(&policy_path, policy).expect("write policy");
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
        project_id: project_id.to_string(),
        policy: policy_path,
        policy_revision: "test-rev1".to_string(),
        identities: identities_path,
        tls_cert: cert_path.clone(),
        tls_key: key_path,
        audit_file: None,
        code_mode: false,
        mcp_audience: String::new(),
        mcp_allowed_origins: Vec::new(),
        initial_identity: None,
    };
    Setup {
        config,
        audit: Arc::new(InMemoryAuditSink::new()),
        root,
        cert: cert_path,
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .expect("bind probe")
        .local_addr()
        .expect("probe addr")
        .port()
}

#[derive(Default)]
struct MemoryStore {
    entries: Mutex<HashMap<(String, String), String>>,
}

impl MemoryStore {
    fn get_entry(&self, account: &str) -> Option<String> {
        self.entries
            .lock()
            .expect("store lock")
            .get(&(CREDENTIAL_SERVICE.to_string(), account.to_string()))
            .cloned()
    }
}

impl CredentialStore for MemoryStore {
    fn get(&self, service: &str, account: &str) -> Result<Option<String>, CredentialError> {
        Ok(self
            .entries
            .lock()
            .expect("store lock")
            .get(&(service.to_string(), account.to_string()))
            .cloned())
    }

    fn store(
        &self,
        service: &str,
        account: &str,
        _label: &str,
        secret: &str,
    ) -> Result<(), CredentialError> {
        self.entries.lock().expect("store lock").insert(
            (service.to_string(), account.to_string()),
            secret.to_string(),
        );
        Ok(())
    }

    fn forget(&self, service: &str, account: &str) -> Result<(), CredentialError> {
        self.entries
            .lock()
            .expect("store lock")
            .remove(&(service.to_string(), account.to_string()));
        Ok(())
    }
}

fn marker_project(label: &str) -> PathBuf {
    let dir = unique_dir(label);
    std::fs::create_dir_all(&dir).expect("marker dir");
    std::fs::write(
        dir.join("marker.txt"),
        "local project must stay untouched\n",
    )
    .expect("marker file");
    dir
}

fn assert_marker_unchanged(dir: &Path) {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("read marker dir")
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec!["marker.txt".to_string()], "local dir changed");
    assert_eq!(
        std::fs::read_to_string(dir.join("marker.txt")).expect("read marker"),
        "local project must stay untouched\n"
    );
}

/// True when the served project corpus holds a task carrying
/// `title` (in its file name or contents); used to prove writes
/// land on the selected server/project and nowhere else.
fn project_contains_title(project: &Path, title: &str) -> bool {
    let tasks = project.join("backlog").join("tasks");
    let Ok(entries) = std::fs::read_dir(&tasks) else {
        return false;
    };
    for entry in entries.flatten() {
        if !entry.path().is_file() {
            continue;
        }
        if entry.file_name().to_string_lossy().contains(title) {
            return true;
        }
        if let Ok(text) = std::fs::read_to_string(entry.path()) {
            if text.contains(title) {
                return true;
            }
        }
    }
    false
}

async fn https_get(
    addr: std::net::SocketAddr,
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

fn login_request(server: String, cert: &Path, token: &str) -> LoginRequest {
    LoginRequest {
        name: "team-a".to_string(),
        server,
        account: "acme".to_string(),
        source: "src-main".to_string(),
        project_id: "proj-main".to_string(),
        ca_cert: Some(cert.to_string_lossy().into_owned()),
        credential: CredentialRef::Store,
        token: token.to_string(),
        allow_origin_change: false,
    }
}

/// AC1/AC2 at library level over a real TLS socket: login stores
/// the token only in the credential store (the profiles file holds
/// the digest), create then re-read shows the same revision, a
/// forged login persists nothing, logout forgets and deselects,
/// and a dead server fails typed without touching a local dir.
#[tokio::test]
async fn library_flow_login_create_reread_logout_and_fail_closed() {
    let setup = setup("library");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");
    let port = free_port();
    let addr = std::net::SocketAddr::new(IpAddr::from([127, 0, 0, 1]), port);
    let tls_config = axum_server::tls_rustls::RustlsConfig::from_config(
        hodei_boards::tls_config::server_config_from_pem_files(
            &setup.config.tls_cert,
            &setup.config.tls_key,
        )
        .expect("server TLS config"),
    );
    let handle = axum_server::Handle::new();
    let bound = axum_server::bind_rustls(addr, tls_config).handle(handle.clone());
    let server_task = tokio::spawn(async move {
        bound
            .serve(composition.public_router.into_make_service())
            .await
    });
    let server_url = format!("https://127.0.0.1:{port}");
    let cert_pem = std::fs::read_to_string(&setup.cert).expect("cert pem");

    // The composed server names its protocol version (N); client
    // negotiation accepts it (unit-tested legacy absence is N-1).
    let probe = https_get(
        addr,
        &cert_pem,
        "/projects/acme/proj-main",
        Some(ALICE_TOKEN),
    )
    .await;
    assert!(probe.starts_with("HTTP/1.1 200"), "probe: {probe}");
    assert!(
        probe
            .to_ascii_lowercase()
            .contains("x-hodei-boards-protocol: 1"),
        "protocol header: {probe}"
    );

    let store = MemoryStore::default();
    let profiles_path = setup.root.join("remote-profiles.json");
    let marker = marker_project("library-marker");

    // Forged credential: typed refusal, nothing persisted.
    let forged = login(
        &store,
        &profiles_path,
        login_request(server_url.clone(), &setup.cert, "mallory-forged"),
    )
    .await
    .expect_err("forged login must fail");
    assert_eq!(forged.code(), "REMOTE_UNAUTHENTICATED");
    assert!(!profiles_path.exists(), "failed login persists nothing");
    assert_marker_unchanged(&marker);

    // Real login: token only in the store, digest in the file.
    let profile = login(
        &store,
        &profiles_path,
        login_request(server_url.clone(), &setup.cert, ALICE_TOKEN),
    )
    .await
    .expect("login");
    assert_eq!(profile.name, "team-a");
    assert_eq!(
        store.get_entry("remote/team-a").as_deref(),
        Some(ALICE_TOKEN)
    );
    let file_text = std::fs::read_to_string(&profiles_path).expect("profiles file");
    assert!(!file_text.contains(ALICE_TOKEN), "no raw token on disk");
    assert!(file_text.contains(&sha256_hex(ALICE_TOKEN.as_bytes())));

    // Write, then re-read the revision.
    let file =
        hodei_boards::interfaces::remote_cli::load_profiles(&profiles_path).expect("load profiles");
    assert_eq!(
        select_profile(&file, None).expect("selected").name,
        "team-a"
    );
    let client = resolve_client(&store, &file, None).expect("client");
    let created = client
        .create_task("Remote library task", Some("written over TLS"))
        .await
        .expect("remote create");
    let created_id = created["id"].as_str().expect("created id").to_string();
    let created_revision = created["revision"].clone();
    let viewed = client.view_task(&created_id).await.expect("remote view");
    assert_eq!(viewed["id"], created["id"]);
    assert_eq!(viewed["title"], "Remote library task");
    assert_eq!(
        viewed["revision"], created_revision,
        "re-read revision must match the created revision"
    );
    assert!(created_revision.is_string(), "revision present: {created}");
    let _ = use_profile(&profiles_path, "team-a").expect("reselect visible");

    // Logout forgets the credential and clears the selection.
    let logged_out = logout(&store, &profiles_path, None).expect("logout");
    assert_eq!(logged_out.name, "team-a");
    assert_eq!(store.get_entry("remote/team-a"), None);
    let file = hodei_boards::interfaces::remote_cli::load_profiles(&profiles_path)
        .expect("load after logout");
    let error = select_profile(&file, None).expect_err("session closed");
    assert_eq!(error.code(), "REMOTE_NO_PROFILE");

    // Dead server: typed network error, local marker untouched.
    let dead_port = free_port();
    let dead_profile = RemoteProfile {
        name: "dead".to_string(),
        server: format!("https://127.0.0.1:{dead_port}"),
        account: "acme".to_string(),
        source: "src-main".to_string(),
        project_id: "proj-main".to_string(),
        ca_cert: Some(setup.cert.to_string_lossy().into_owned()),
        token_digest: sha256_hex(ALICE_TOKEN.as_bytes()),
        credential: CredentialRef::Store,
    };
    let dead_client = hodei_boards::interfaces::remote_cli::RemoteClient::with_token(
        dead_profile,
        ALICE_TOKEN.to_string(),
    )
    .expect("dead client");
    let error = dead_client
        .create_task("must never land locally", None)
        .await
        .expect_err("dead server must fail");
    assert_eq!(error.code(), "REMOTE_NETWORK");
    assert!(!error.to_string().contains(ALICE_TOKEN));
    assert_marker_unchanged(&marker);

    handle.shutdown();
    let _ = server_task.await;
}

struct ServerGuard(Child);

impl Drop for ServerGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run_client(
    bin: &str,
    profiles: &Path,
    token_env_value: &str,
    cwd: &Path,
    args: &[&str],
) -> (bool, String, String) {
    let output = Command::new(bin)
        .args(args)
        .current_dir(cwd)
        .env("HODEI_BOARDS_REMOTE_PROFILES", profiles)
        .env("HDB287_E2E_TOKEN", token_env_value)
        .env_remove("HODEI_BOARDS_REMOTE_TOKEN")
        .env("BACKLOG_CWD", cwd)
        .output()
        .expect("run client binary");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.split_whitespace()
        .find_map(|part| part.strip_prefix(&format!("{key}=")))
}

/// AC1/AC2 at binary level: real `serve-team` process, real client
/// processes. Login (env-backed token, nothing raw on disk),
/// visible profile switch, create + revision re-read, a forged
/// token fails typed with the local project in the working
/// directory untouched, then logout closes the session, and a
/// dead server (stopped serve-team) fails with REMOTE_NETWORK.
#[test]
fn binary_flow_against_real_serve_team() {
    let setup = setup("binary");
    let bin = env!("CARGO_BIN_EXE_hodei-boards");
    let port = free_port();
    let admin_port = free_port();
    let server_url = format!("https://127.0.0.1:{port}");
    let child = Command::new(bin)
        .args([
            "serve-team",
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            "--admin-host",
            "127.0.0.1",
            "--admin-port",
            &admin_port.to_string(),
            "--project",
            &setup.config.project.to_string_lossy(),
            "--account",
            "acme",
            "--source",
            "src-main",
            "--project-id",
            "proj-main",
            "--policy",
            &setup.config.policy.to_string_lossy(),
            "--policy-revision",
            "test-rev1",
            "--identities",
            &setup.config.identities.to_string_lossy(),
            "--tls-cert",
            &setup.config.tls_cert.to_string_lossy(),
            "--tls-key",
            &setup.config.tls_key.to_string_lossy(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn serve-team");
    let mut guard = ServerGuard(child);
    // Bounded wait for the TLS listener to accept.
    let mut ready = false;
    for _ in 0..200 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            ready = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(ready, "serve-team never listened on {port}");

    // Second, distinguishable server: other port, other project
    // (`proj-b`), own corpus/policy/identities/certificates.
    let setup_b = setup_with_project("binary-b", "proj-b", POLICY_B);
    let port_b = free_port();
    let admin_port_b = free_port();
    let server_b_url = format!("https://127.0.0.1:{port_b}");
    let child_b = Command::new(bin)
        .args([
            "serve-team",
            "--host",
            "127.0.0.1",
            "--port",
            &port_b.to_string(),
            "--admin-host",
            "127.0.0.1",
            "--admin-port",
            &admin_port_b.to_string(),
            "--project",
            &setup_b.config.project.to_string_lossy(),
            "--account",
            "acme",
            "--source",
            "src-main",
            "--project-id",
            "proj-b",
            "--policy",
            &setup_b.config.policy.to_string_lossy(),
            "--policy-revision",
            "test-rev1",
            "--identities",
            &setup_b.config.identities.to_string_lossy(),
            "--tls-cert",
            &setup_b.config.tls_cert.to_string_lossy(),
            "--tls-key",
            &setup_b.config.tls_key.to_string_lossy(),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn second serve-team");
    let _guard_b = ServerGuard(child_b);
    let mut ready_b = false;
    for _ in 0..200 {
        if std::net::TcpStream::connect(("127.0.0.1", port_b)).is_ok() {
            ready_b = true;
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(ready_b, "second serve-team never listened on {port_b}");

    let profiles = setup.root.join("remote-profiles.json");
    let marker = marker_project("binary-marker");
    let run = |token: &str, args: &[&str]| {
        let (ok, stdout, stderr) = run_client(bin, &profiles, token, &marker, args);
        let combined = format!("{stdout}{stderr}");
        assert!(
            !combined.contains(ALICE_TOKEN),
            "client output must never carry the raw token: {combined}"
        );
        (ok, stdout, stderr)
    };
    let login_args = |name: &str| -> Vec<String> {
        vec![
            "remote".into(),
            "login".into(),
            "--profile".into(),
            name.into(),
            "--server".into(),
            server_url.clone(),
            "--account".into(),
            "acme".into(),
            "--source".into(),
            "src-main".into(),
            "--project".into(),
            "proj-main".into(),
            "--ca-cert".into(),
            setup.cert.to_string_lossy().into_owned(),
            "--token-env".into(),
            "HDB287_E2E_TOKEN".into(),
        ]
    };

    let (ok, stdout, stderr) = run(
        ALICE_TOKEN,
        &login_args("team-a")
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    );
    assert!(ok, "login team-a: {stdout} {stderr}");
    assert!(stdout.contains("profile=team-a"), "visible login: {stdout}");
    assert!(stdout.contains("tokenDigest="), "digest shown: {stdout}");
    let file_text = std::fs::read_to_string(&profiles).expect("profiles file");
    assert!(!file_text.contains(ALICE_TOKEN), "no raw token on disk");

    let (ok, stdout, _) = run(
        ALICE_TOKEN,
        &[
            "remote",
            "login",
            "--profile",
            "team-b",
            "--server",
            &server_b_url,
            "--account",
            "acme",
            "--source",
            "src-main",
            "--project",
            "proj-b",
            "--ca-cert",
            &setup_b.cert.to_string_lossy(),
            "--token-env",
            "HDB287_E2E_TOKEN",
        ],
    );
    assert!(ok, "login team-b: {stdout}");

    // Write and re-read on the second server/project before
    // switching back (team-b is the current selection now).
    let (ok, stdout, stderr) = run(
        ALICE_TOKEN,
        &[
            "remote",
            "task",
            "create",
            "--title",
            "Remote binary task B",
        ],
    );
    assert!(ok, "remote create on server B: {stdout} {stderr}");
    assert!(
        stdout.contains("profile=team-b"),
        "selection visible on B: {stdout}"
    );
    assert!(
        stdout.contains(&format!("server={server_b_url}")),
        "server B visible: {stdout}"
    );
    let id_b = field(&stdout, "id").expect("created id on B").to_string();
    let revision_b = field(&stdout, "revision")
        .expect("created revision on B")
        .to_string();
    assert_ne!(revision_b, "?", "revision must be present on B");
    let (ok, stdout, stderr) = run(ALICE_TOKEN, &["remote", "task", "view", &id_b]);
    assert!(ok, "remote view on B: {stdout} {stderr}");
    assert_eq!(
        field(&stdout, "revision"),
        Some(revision_b.as_str()),
        "re-read revision on B: {stdout}"
    );
    assert!(
        stdout.contains("title=Remote binary task B"),
        "B title re-read: {stdout}"
    );

    let (ok, stdout, _) = run(ALICE_TOKEN, &["remote", "use", "team-a"]);
    assert!(
        ok && stdout.contains("profile=team-a"),
        "switch visible: {stdout}"
    );
    let (ok, stdout, _) = run(ALICE_TOKEN, &["remote", "current"]);
    assert!(
        ok && stdout.contains("server=https://127.0.0.1"),
        "current: {stdout}"
    );

    let (ok, stdout, stderr) = run(
        ALICE_TOKEN,
        &[
            "remote",
            "task",
            "create",
            "--title",
            "Remote binary task A",
        ],
    );
    assert!(ok, "remote create: {stdout} {stderr}");
    assert!(
        stdout.contains("profile=team-a"),
        "selection visible: {stdout}"
    );
    let created_id = field(&stdout, "id").expect("created id").to_string();
    let created_revision = field(&stdout, "revision")
        .expect("created revision")
        .to_string();
    assert_ne!(created_revision, "?", "revision must be present");
    assert_marker_unchanged(&marker);

    let (ok, stdout, stderr) = run(ALICE_TOKEN, &["remote", "task", "view", &created_id]);
    assert!(ok, "remote view: {stdout} {stderr}");
    assert_eq!(
        field(&stdout, "revision"),
        Some(created_revision.as_str()),
        "re-read revision: {stdout}"
    );

    // Server/project isolation: each write landed only in the
    // selected server's corpus.
    assert!(
        project_contains_title(&setup.config.project, "Remote binary task A"),
        "task A must land on server A"
    );
    assert!(
        project_contains_title(&setup_b.config.project, "Remote binary task B"),
        "task B must land on server B"
    );
    assert!(
        !project_contains_title(&setup.config.project, "Remote binary task B"),
        "task B must not land on server A"
    );
    assert!(
        !project_contains_title(&setup_b.config.project, "Remote binary task A"),
        "task A must not land on server B"
    );

    // Forged token over the same profile: typed refusal, no local write.
    let (ok, _stdout, stderr) = run(
        "mallory-forged",
        &["remote", "task", "create", "--title", "must not land"],
    );
    assert!(!ok, "forged token must fail");
    assert!(stderr.contains("REMOTE_UNAUTHENTICATED"), "typed: {stderr}");
    assert_marker_unchanged(&marker);

    // Logout closes the session; everything remote then fails closed.
    let (ok, stdout, stderr) = run(ALICE_TOKEN, &["remote", "logout"]);
    assert!(ok, "logout: {stdout} {stderr}");
    assert!(stdout.contains("logged out"), "{stdout}");
    let (ok, _stdout, stderr) = run(ALICE_TOKEN, &["remote", "current"]);
    assert!(
        !ok && stderr.contains("REMOTE_NO_PROFILE"),
        "closed: {stderr}"
    );
    let (ok, _stdout, stderr) = run(
        ALICE_TOKEN,
        &["remote", "task", "create", "--title", "must not land"],
    );
    assert!(
        !ok && stderr.contains("REMOTE_NO_PROFILE"),
        "closed create: {stderr}"
    );
    assert_marker_unchanged(&marker);

    // Dead server (AC2 binary negative): reselect the env-backed
    // profile, stop serve-team, and prove create fails typed with
    // REMOTE_NETWORK and no local write.
    let (ok, stdout, stderr) = run(ALICE_TOKEN, &["remote", "use", "team-a"]);
    assert!(
        ok && stdout.contains("profile=team-a"),
        "reselect for dead-server check: {stdout} {stderr}"
    );
    let _ = guard.0.kill();
    let _ = guard.0.wait();
    let (ok, _stdout, stderr) = run(
        ALICE_TOKEN,
        &["remote", "task", "create", "--title", "must not land"],
    );
    assert!(!ok, "dead server must fail");
    assert!(
        stderr.contains("REMOTE_NETWORK"),
        "typed network error: {stderr}"
    );
    assert_marker_unchanged(&marker);
}

/// Oversized-response negative (memory review): a hostile loopback
/// server answers the probe with more than `MAX_RESPONSE_BYTES`.
/// The capped read must fail typed (`REMOTE_SERVER_ERROR`, limit
/// named) instead of buffering without bound, and nothing may be
/// written locally.
#[tokio::test]
async fn oversized_response_from_hostile_server_fails_closed() {
    use std::io::{Read as _, Write as _};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind hostile listener");
    let port = listener.local_addr().expect("hostile addr").port();
    let server = std::thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
        // Drain the probe request head (best effort, bounded).
        let mut sink = [0u8; 8192];
        let mut got: Vec<u8> = Vec::new();
        loop {
            match stream.read(&mut sink) {
                Ok(0) | Err(_) => break,
                Ok(count) => {
                    got.extend_from_slice(&sink[..count]);
                    if got.len() >= 8192 || got.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
            }
        }
        let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n";
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        // Stream more than the cap from a reused buffer; the client
        // drops the socket at the cap, so a write here fails and
        // this thread ends.
        let filler = [b'x'; 8192];
        let total = MAX_RESPONSE_BYTES as usize + filler.len();
        let mut sent = 0usize;
        while sent < total {
            let count = filler.len().min(total - sent);
            if stream.write_all(&filler[..count]).is_err() {
                break;
            }
            sent += count;
        }
        let _ = stream.shutdown(std::net::Shutdown::Both);
    });

    let marker = marker_project("oversized-marker");
    let profile = RemoteProfile {
        name: "hostile".to_string(),
        server: format!("http://127.0.0.1:{port}"),
        account: "acme".to_string(),
        source: "src-main".to_string(),
        project_id: "proj-main".to_string(),
        ca_cert: None,
        token_digest: sha256_hex(ALICE_TOKEN.as_bytes()),
        credential: CredentialRef::Store,
    };
    let client =
        RemoteClient::with_token(profile, ALICE_TOKEN.to_string()).expect("hostile client");
    let error = client
        .create_task("must never land locally", None)
        .await
        .expect_err("oversized response must fail closed");
    assert_eq!(error.code(), "REMOTE_SERVER_ERROR", "{error}");
    assert!(error.to_string().contains("exceeds"), "{error}");
    assert!(
        !error.to_string().contains(ALICE_TOKEN),
        "errors never carry the token"
    );
    assert_marker_unchanged(&marker);
    server.join().expect("hostile server thread");
}

/// Hostile-echo negatives (review): a loopback server that echoes
/// the presented token in a malformed protocol header, in an error
/// body behind invalid-UTF-8 headers, and that answers chunked
/// with an extreme size. Every failure must be typed, panic-free,
/// free of the raw token, and must not write locally.
#[tokio::test]
async fn hostile_echo_invalid_utf8_and_extreme_chunk_never_leak_or_panic() {
    use std::io::{Read as _, Write as _};

    // Response 1: malformed protocol header echoing the token.
    let first: Vec<u8> = format!(
        "HTTP/1.1 200 OK\r\nx-hodei-boards-protocol: banana-{ALICE_TOKEN}\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}"
    )
    .into_bytes();
    // Response 2: invalid UTF-8 header bytes, 401 body echoing token.
    let mut second: Vec<u8> = b"HTTP/1.1 401 Unauthorized\r\nx-junk: ".to_vec();
    second.extend_from_slice(&[0xff, 0xfe, 0x80]);
    second.extend_from_slice(b"\r\nconnection: close\r\n\r\n");
    second.extend_from_slice(format!("denied token={ALICE_TOKEN}").as_bytes());
    // Response 3: chunked with extreme declared size.
    let third: Vec<u8> =
        b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\nffffffffffffffff\r\nxxxx\r\n0\r\n\r\n"
            .to_vec();
    let responses = [first, second, third];

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind hostile listener");
    let port = listener.local_addr().expect("hostile addr").port();
    let server = std::thread::spawn(move || {
        for response in &responses {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
            // Drain the probe request head (best effort, bounded).
            let mut sink = [0u8; 8192];
            let mut got: Vec<u8> = Vec::new();
            loop {
                match stream.read(&mut sink) {
                    Ok(0) | Err(_) => break,
                    Ok(count) => {
                        got.extend_from_slice(&sink[..count]);
                        if got.len() >= 8192 || got.windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                }
            }
            let _ = stream.write_all(response);
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
    });

    let marker = marker_project("echo-marker");
    let profile = RemoteProfile {
        name: "hostile-echo".to_string(),
        server: format!("http://127.0.0.1:{port}"),
        account: "acme".to_string(),
        source: "src-main".to_string(),
        project_id: "proj-main".to_string(),
        ca_cert: None,
        token_digest: sha256_hex(ALICE_TOKEN.as_bytes()),
        credential: CredentialRef::Store,
    };
    let client =
        RemoteClient::with_token(profile, ALICE_TOKEN.to_string()).expect("hostile client");

    let error = client
        .view_task("TASK-1")
        .await
        .expect_err("malformed echoed header must fail");
    assert_eq!(error.code(), "REMOTE_PROTOCOL_INCOMPATIBLE", "{error}");
    assert!(
        !error.to_string().contains(ALICE_TOKEN),
        "token must never reach errors: {error}"
    );
    assert!(error.to_string().contains("[redacted]"), "{error}");
    assert_marker_unchanged(&marker);

    let error = client
        .view_task("TASK-1")
        .await
        .expect_err("401 echo must fail without panic");
    assert_eq!(error.code(), "REMOTE_UNAUTHENTICATED", "{error}");
    assert!(
        !error.to_string().contains(ALICE_TOKEN),
        "token must never reach errors: {error}"
    );
    assert_marker_unchanged(&marker);

    let error = client
        .view_task("TASK-1")
        .await
        .expect_err("extreme chunk size must fail without panic");
    assert_eq!(error.code(), "REMOTE_SERVER_ERROR", "{error}");
    assert!(
        !error.to_string().contains(ALICE_TOKEN),
        "token must never reach errors: {error}"
    );
    assert_marker_unchanged(&marker);

    server.join().expect("hostile server thread");
}

/// HDB-356 both-ends check, negative side: the production
/// client (central `tls_config` provider) rejects a server
/// whose certificate does not anchor in the profile CA bundle.
/// The login fails typed `REMOTE_TLS` and persists nothing;
/// the valid-anchor positive side is the library flow above.
#[tokio::test]
async fn login_with_untrusted_ca_fails_closed_remote_tls() {
    let setup = setup("untrusted-ca");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");
    let port = free_port();
    let addr = std::net::SocketAddr::new(IpAddr::from([127, 0, 0, 1]), port);
    let tls_config = axum_server::tls_rustls::RustlsConfig::from_config(
        hodei_boards::tls_config::server_config_from_pem_files(
            &setup.config.tls_cert,
            &setup.config.tls_key,
        )
        .expect("server TLS config"),
    );
    let handle = axum_server::Handle::new();
    let bound = axum_server::bind_rustls(addr, tls_config).handle(handle.clone());
    let server_task = tokio::spawn(async move {
        bound
            .serve(composition.public_router.into_make_service())
            .await
    });
    let server_url = format!("https://127.0.0.1:{port}");

    // The serve future binds inside the spawned task; wait
    // (bounded, loopback only) until the listener accepts, as
    // the https_get probe does, so the login below is the
    // first real TLS attempt and not a startup race.
    let mut listening = false;
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            listening = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(listening, "composed TLS listener never accepted");

    // A different self-signed cert as the profile CA: valid PEM,
    // wrong anchor for this server.
    let other_dir = unique_dir("untrusted-ca-other");
    std::fs::create_dir_all(&other_dir).expect("other dir");
    let (other_cert, _other_key) = self_signed_pems(&other_dir);

    let store = MemoryStore::default();
    let profiles_path = setup.root.join("remote-profiles.json");
    let rejected = login(
        &store,
        &profiles_path,
        login_request(server_url, &other_cert, ALICE_TOKEN),
    )
    .await
    .expect_err("untrusted CA must fail the TLS handshake");
    assert_eq!(rejected.code(), "REMOTE_TLS", "rejection: {rejected:?}");
    assert!(!profiles_path.exists(), "failed login persists nothing");

    handle.shutdown();
    let _ = server_task.await;
}

/// N-1 live: the same composed contract WITHOUT the additive
/// protocol header (a response middleware strips it, simulating
/// a pre-HDB-287 `serve-team`). Login, create, revision re-read
/// and logout must succeed against the legacy contract.
#[tokio::test]
async fn legacy_server_without_protocol_header_serves_full_flow() {
    let setup = setup("legacy");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");
    let router = composition.public_router.layer(axum::middleware::from_fn(
        |request: axum::extract::Request, next: axum::middleware::Next| async move {
            let mut response = next.run(request).await;
            response
                .headers_mut()
                .remove(hodei_boards::team_server::PROTOCOL_HEADER);
            response
        },
    ));
    let port = free_port();
    let addr = std::net::SocketAddr::new(IpAddr::from([127, 0, 0, 1]), port);
    let tls_config = axum_server::tls_rustls::RustlsConfig::from_config(
        hodei_boards::tls_config::server_config_from_pem_files(
            &setup.config.tls_cert,
            &setup.config.tls_key,
        )
        .expect("server TLS config"),
    );
    let handle = axum_server::Handle::new();
    let bound = axum_server::bind_rustls(addr, tls_config).handle(handle.clone());
    let server_task = tokio::spawn(async move { bound.serve(router.into_make_service()).await });
    let server_url = format!("https://127.0.0.1:{port}");
    let cert_pem = std::fs::read_to_string(&setup.cert).expect("cert pem");

    // The legacy server answers 200 and sends no protocol header.
    let probe = https_get(
        addr,
        &cert_pem,
        "/projects/acme/proj-main",
        Some(ALICE_TOKEN),
    )
    .await;
    assert!(probe.starts_with("HTTP/1.1 200"), "legacy probe: {probe}");
    assert!(
        !probe
            .to_ascii_lowercase()
            .contains("x-hodei-boards-protocol"),
        "legacy server must send no protocol header: {probe}"
    );

    let store = MemoryStore::default();
    let profiles_path = setup.root.join("remote-profiles.json");
    let profile = login(
        &store,
        &profiles_path,
        login_request(server_url, &setup.cert, ALICE_TOKEN),
    )
    .await
    .expect("legacy login");
    assert_eq!(profile.name, "team-a");
    let file =
        hodei_boards::interfaces::remote_cli::load_profiles(&profiles_path).expect("load profiles");
    let client = resolve_client(&store, &file, None).expect("legacy client");
    let created = client
        .create_task("Legacy header task", None)
        .await
        .expect("legacy create");
    let created_id = created["id"].as_str().expect("created id").to_string();
    let viewed = client.view_task(&created_id).await.expect("legacy view");
    assert_eq!(viewed["id"], created["id"]);
    assert_eq!(
        viewed["revision"], created["revision"],
        "legacy re-read revision"
    );

    let logged_out = logout(&store, &profiles_path, None).expect("legacy logout");
    assert_eq!(logged_out.name, "team-a");
    assert_eq!(store.get_entry("remote/team-a"), None);

    handle.shutdown();
    let _ = server_task.await;
}

/// Spawns the composed team router over TLS on a free loopback
/// port and returns its base URL plus the shutdown handle.
async fn spawn_composed(
    setup: &Setup,
    router: axum::Router,
) -> (String, std::net::SocketAddr, axum_server::Handle) {
    let port = free_port();
    let addr = std::net::SocketAddr::new(IpAddr::from([127, 0, 0, 1]), port);
    let tls_config = axum_server::tls_rustls::RustlsConfig::from_config(
        hodei_boards::tls_config::server_config_from_pem_files(
            &setup.config.tls_cert,
            &setup.config.tls_key,
        )
        .expect("server TLS config"),
    );
    let handle = axum_server::Handle::new();
    let bound = axum_server::bind_rustls(addr, tls_config).handle(handle.clone());
    tokio::spawn(async move { bound.serve(router.into_make_service()).await });
    // The serve future binds inside the spawned task; wait
    // (bounded, loopback only) until the listener accepts.
    for _ in 0..100 {
        if tokio::net::TcpStream::connect(addr).await.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    (format!("https://127.0.0.1:{port}"), addr, handle)
}

fn response_body(response: &str) -> &str {
    response.split("\r\n\r\n").nth(1).unwrap_or(response)
}

/// AC3 live: the discovery document answers anonymously with
/// versions and surfaces only — no account, project or source is
/// enumerated — and after presenting the team credential it
/// names exactly the served space the caller is authorized for.
/// An invalid credential establishes no identity and still
/// enumerates nothing.
#[tokio::test]
async fn discovery_document_hides_spaces_until_authenticated() {
    let setup = setup("discovery-spaces");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");
    let (server_url, addr, handle) = spawn_composed(&setup, composition.public_router).await;
    let cert_pem = std::fs::read_to_string(&setup.cert).expect("cert pem");

    let anonymous = https_get(addr, &cert_pem, "/.well-known/hodei-boards", None).await;
    assert!(
        anonymous.starts_with("HTTP/1.1 200"),
        "anonymous discovery: {anonymous}"
    );
    let body = response_body(&anonymous);
    assert!(
        body.contains("\"authenticated\":false"),
        "anonymous body: {body}"
    );
    assert!(body.contains("\"spaces\":[]"), "anonymous body: {body}");
    assert!(
        body.contains("\"protocolVersion\":1"),
        "anonymous body: {body}"
    );
    for private in ["acme", "proj-main", "src-main"] {
        assert!(
            !body.contains(private),
            "anonymous discovery must not enumerate {private}: {body}"
        );
    }

    let authenticated = https_get(
        addr,
        &cert_pem,
        "/.well-known/hodei-boards",
        Some(ALICE_TOKEN),
    )
    .await;
    let body = response_body(&authenticated);
    assert!(
        body.contains("\"authenticated\":true"),
        "authenticated body: {body}"
    );
    assert!(
        body.contains("\"project\":\"proj-main\""),
        "authenticated body: {body}"
    );
    assert!(
        body.contains("\"source\":\"src-main\""),
        "authenticated body: {body}"
    );

    let forged = https_get(
        addr,
        &cert_pem,
        "/.well-known/hodei-boards",
        Some("forged-token"),
    )
    .await;
    let body = response_body(&forged);
    assert!(
        body.contains("\"authenticated\":false"),
        "forged body: {body}"
    );
    assert!(body.contains("\"spaces\":[]"), "forged body: {body}");

    // The Rust client reads the same contract end to end.
    let anonymous_doc = fetch_discovery(
        &server_url,
        Some(setup.cert.to_str().expect("cert path")),
        None,
    )
    .await
    .expect("anonymous client discovery");
    let document = anonymous_doc.document().expect("document offered");
    assert!(!document.authenticated);
    assert!(document.spaces.is_empty());
    let authenticated_doc = fetch_discovery(
        &server_url,
        Some(setup.cert.to_str().expect("cert path")),
        Some(ALICE_TOKEN),
    )
    .await
    .expect("authenticated client discovery");
    let document = authenticated_doc.document().expect("document offered");
    assert!(document.authenticated);
    assert!(document.serves("acme", "proj-main", "src-main"));

    handle.shutdown();
}

/// Plan/N-1 live: a pre-discovery server answers 404 at the
/// discovery path (and sends no protocol header). Login must
/// keep the explicit probe contract: discover reports legacy,
/// login and a task round-trip still succeed.
#[tokio::test]
async fn legacy_server_without_discovery_falls_back_to_explicit_login() {
    let setup = setup("legacy-no-discovery");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");
    let router = composition.public_router.layer(axum::middleware::from_fn(
        |request: axum::extract::Request, next: axum::middleware::Next| async move {
            if request.uri().path() == "/.well-known/hodei-boards" {
                return axum::http::StatusCode::NOT_FOUND.into_response();
            }
            let mut response = next.run(request).await;
            response
                .headers_mut()
                .remove(hodei_boards::team_server::PROTOCOL_HEADER);
            response
        },
    ));
    use axum::response::IntoResponse as _;
    let (server_url, addr, handle) = spawn_composed(&setup, router).await;
    let cert_pem = std::fs::read_to_string(&setup.cert).expect("cert pem");

    let missing = https_get(addr, &cert_pem, "/.well-known/hodei-boards", None).await;
    assert!(
        missing.starts_with("HTTP/1.1 404"),
        "legacy discovery must 404: {missing}"
    );

    let outcome = fetch_discovery(
        &server_url,
        Some(setup.cert.to_str().expect("cert path")),
        None,
    )
    .await
    .expect("legacy discovery fetch");
    assert!(
        outcome.is_legacy(),
        "pre-discovery server must read as legacy"
    );

    let store = MemoryStore::default();
    let profiles_path = setup.root.join("remote-profiles.json");
    let profile = login(
        &store,
        &profiles_path,
        login_request(server_url, &setup.cert, ALICE_TOKEN),
    )
    .await
    .expect("legacy explicit login");
    assert_eq!(profile.name, "team-a");
    let file =
        hodei_boards::interfaces::remote_cli::load_profiles(&profiles_path).expect("load profiles");
    let client = resolve_client(&store, &file, None).expect("legacy client");
    let created = client
        .create_task("Legacy discovery task", None)
        .await
        .expect("legacy create");
    let viewed = client
        .view_task(created["id"].as_str().expect("created id"))
        .await
        .expect("legacy view");
    assert_eq!(viewed["revision"], created["revision"]);

    handle.shutdown();
}

/// P431 onboarding journey at binary level (HDB-387): anonymous
/// discovery enumerates nothing, login registers the profile,
/// authenticated discovery names only the authorized space, an
/// unapproved repointing is refused without touching the valid
/// profile, an approved repointing to a second server keeps the
/// first profile recoverable, and `restore-previous` brings it
/// back (and forth again). Two composed TLS servers serve the
/// same destination triple on different ports/certificates.
/// Multi-thread runtime: the journey drives the client binary
/// with blocking process waits, and a current-thread runtime
/// would starve the composed servers' handshake tasks.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn binary_discovery_login_and_restore_previous_journey() {
    let setup = setup("journey");
    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");
    let (server_url, _addr, handle) = spawn_composed(&setup, composition.public_router).await;
    let setup_b = setup_with_project("journey-b", "proj-main", POLICY);
    let composition_b = compose(&setup_b.config, setup_b.audit.clone())
        .await
        .expect("second composition");
    let (server_b_url, _addr_b, handle_b) =
        spawn_composed(&setup_b, composition_b.public_router).await;

    let bin = env!("CARGO_BIN_EXE_hodei-boards");
    let profiles = setup.root.join("remote-profiles.json");
    let marker = marker_project("journey-marker");
    let run = |args: &[&str]| {
        let (ok, stdout, stderr) = run_client(bin, &profiles, ALICE_TOKEN, &marker, args);
        let combined = format!("{stdout}{stderr}");
        assert!(
            !combined.contains(ALICE_TOKEN),
            "client output must never carry the raw token: {combined}"
        );
        (ok, stdout, stderr)
    };
    let cert = setup.cert.to_string_lossy();
    let cert_b = setup_b.cert.to_string_lossy();

    // 1. Anonymous discovery: versions and surfaces, no spaces.
    let (ok, stdout, stderr) = run(&[
        "remote",
        "discover",
        "--server",
        &server_url,
        "--ca-cert",
        &cert,
    ]);
    assert!(ok, "anonymous discover: {stdout} {stderr}");
    assert!(
        stdout.contains("authenticated=false"),
        "anonymous: {stdout}"
    );
    assert!(stdout.contains("spaces none"), "anonymous spaces: {stdout}");
    assert!(
        !stdout.contains("proj-main"),
        "anonymous must not enumerate: {stdout}"
    );
    let (ok, stdout, stderr) = run(&[
        "remote",
        "discover",
        "--server",
        &server_url,
        "--ca-cert",
        &cert,
        "--json",
    ]);
    assert!(
        ok && stdout.contains("\"spaces\":[]"),
        "anonymous json: {stdout} {stderr}"
    );

    // 2. Login (env-backed) and authenticated discovery.
    let (ok, stdout, stderr) = run(&[
        "remote",
        "login",
        "--profile",
        "team-a",
        "--server",
        &server_url,
        "--account",
        "acme",
        "--source",
        "src-main",
        "--project",
        "proj-main",
        "--ca-cert",
        &cert,
        "--token-env",
        "HDB287_E2E_TOKEN",
    ]);
    assert!(ok, "login: {stdout} {stderr}");
    let (ok, stdout, stderr) = run(&["remote", "discover", "--profile", "team-a"]);
    assert!(ok, "authenticated discover: {stdout} {stderr}");
    assert!(
        stdout.contains("authenticated=true"),
        "authenticated: {stdout}"
    );
    assert!(
        stdout.contains("space account=acme project=proj-main source=src-main"),
        "authorized space only: {stdout}"
    );

    // 3. Unapproved repointing to a different project on the same
    // server is refused before any substitution of the valid
    // profile.
    let (ok, _stdout, stderr) = run(&[
        "remote",
        "login",
        "--profile",
        "team-a",
        "--server",
        &server_url,
        "--account",
        "acme",
        "--source",
        "src-main",
        "--project",
        "proj-other",
        "--ca-cert",
        &cert,
        "--token-env",
        "HDB287_E2E_TOKEN",
    ]);
    assert!(!ok, "unapproved repointing must fail");
    assert!(
        stderr.contains("REMOTE_INVALID_PROFILE") && stderr.contains("--allow-origin-change"),
        "typed origin guard: {stderr}"
    );
    let (ok, stdout, stderr) = run(&["remote", "current"]);
    assert!(
        ok && stdout.contains("project=proj-main"),
        "valid profile kept: {stdout} {stderr}"
    );

    // 4. Approved repointing to the second server succeeds and
    // keeps the first profile as recoverable previous.
    let (ok, stdout, stderr) = run(&[
        "remote",
        "login",
        "--profile",
        "team-a",
        "--server",
        &server_b_url,
        "--account",
        "acme",
        "--source",
        "src-main",
        "--project",
        "proj-main",
        "--ca-cert",
        &cert_b,
        "--token-env",
        "HDB287_E2E_TOKEN",
        "--allow-origin-change",
    ]);
    assert!(ok, "approved repointing: {stdout} {stderr}");
    assert!(
        stdout.contains(&format!("server={server_b_url}")),
        "new server: {stdout}"
    );
    let (ok, stdout, stderr) = run(&["remote", "profiles"]);
    assert!(ok, "profiles: {stdout} {stderr}");
    assert!(
        stdout.contains(&format!("previous profile=team-a server={server_url}")),
        "previous kept: {stdout}"
    );

    // 5. Restore-previous recovers the first server/profile and
    // the client works against it again; restoring once more
    // swaps back.
    let (ok, stdout, stderr) = run(&["remote", "restore-previous"]);
    assert!(ok, "restore previous: {stdout} {stderr}");
    assert!(
        stdout.contains(&format!("server={server_url}")),
        "restored: {stdout}"
    );
    let (ok, stdout, stderr) = run(&["remote", "current"]);
    assert!(
        ok && stdout.contains("project=proj-main"),
        "restored current: {stdout} {stderr}"
    );
    let (ok, _stdout, stderr) = run(&["remote", "task", "list"]);
    assert!(ok, "remote works after restore: {stderr}");
    let (ok, stdout, stderr) = run(&["remote", "restore-previous"]);
    assert!(ok, "restore again: {stdout} {stderr}");
    assert!(
        stdout.contains(&format!("server={server_b_url}")),
        "swapped back: {stdout}"
    );

    assert_marker_unchanged(&marker);
    handle.shutdown();
    handle_b.shutdown();
}

/// Destination-mismatch live (HDB-387): asking for the served
/// account/project under a different source passes the project
/// probe (which never names a source) and authenticates against
/// discovery, but the authenticated document names only the
/// served space, so login fails typed
/// `REMOTE_DESTINATION_MISMATCH` and persists nothing: the valid
/// profile and its stored credential stay exactly as the first
/// login left them. The mismatched attempt presents Bob's
/// distinct credential (a second authorized user), so its
/// absence from the store is observable; the origin change is
/// explicitly approved so the pre-probe guard cannot mask the
/// discovery branch.
#[tokio::test]
async fn login_with_unserved_source_fails_destination_mismatch() {
    const BOB_TOKEN: &str = "bob-team-token-synthetic";
    let setup = setup("mismatch-source");
    // Second authorized user of the served account: identity line
    // plus the permits the project probe and discovery require.
    let mut identities =
        std::fs::read_to_string(&setup.config.identities).expect("read identities");
    identities.push_str(&format!(
        "hrn:hodei:iam:global:acme:User/bob\tacme\tuser\t{}\n",
        sha256_hex(BOB_TOKEN.as_bytes())
    ));
    std::fs::write(&setup.config.identities, identities).expect("write identities");
    let mut policy = std::fs::read_to_string(&setup.config.policy).expect("read policy");
    policy.push_str("permit(principal == Iam::User::\"hrn:hodei:iam:global:acme:User/bob\", action == Boards::Action::\"ReadProject\", resource == Boards::Project::\"hrn:hodei:boards:global:acme:Project/proj-main\");\n");
    policy.push_str("permit(principal == Iam::User::\"hrn:hodei:iam:global:acme:User/bob\", action == Boards::Action::\"ReadSource\", resource == Boards::BacklogSource::\"hrn:hodei:boards:global:acme:BacklogSource/src-main\");\n");
    std::fs::write(&setup.config.policy, policy).expect("write policy");

    let composition = compose(&setup.config, setup.audit.clone())
        .await
        .expect("composition");
    let (server_url, _addr, handle) = spawn_composed(&setup, composition.public_router).await;

    let store = MemoryStore::default();
    let profiles_path = setup.root.join("remote-profiles.json");
    let profile = login(
        &store,
        &profiles_path,
        login_request(server_url.clone(), &setup.cert, ALICE_TOKEN),
    )
    .await
    .expect("valid login");
    assert_eq!(profile.source, "src-main");
    let file_before = std::fs::read_to_string(&profiles_path).expect("profiles before");
    assert_eq!(
        store.get_entry("remote/team-a").as_deref(),
        Some(ALICE_TOKEN)
    );

    let mut mismatched = login_request(server_url, &setup.cert, BOB_TOKEN);
    mismatched.source = "src-other".to_string();
    mismatched.allow_origin_change = true;
    let error = login(&store, &profiles_path, mismatched)
        .await
        .expect_err("unserved source must fail destination discovery");
    assert_eq!(error.code(), "REMOTE_DESTINATION_MISMATCH", "{error}");
    assert!(
        !error.to_string().contains(BOB_TOKEN),
        "typed error must not carry the token"
    );

    // Nothing persisted: profile file bytes, main credential slot
    // and the (still empty) backup slot are untouched.
    assert_eq!(
        std::fs::read_to_string(&profiles_path).expect("profiles after"),
        file_before
    );
    assert_eq!(
        store.get_entry("remote/team-a").as_deref(),
        Some(ALICE_TOKEN)
    );
    assert_eq!(store.get_entry("remote/team-a#previous"), None);

    handle.shutdown();
}
