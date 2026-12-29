//! HDB-289 (KUBE-28) team Code Mode worker journey.
//!
//! The team profile delegates recipe execution to a separate
//! worker process (`code-mode-worker`, the built binary) over
//! stdio JSON-lines; the hosted service in this test process
//! never runs recipe code itself. Cases prove, through the
//! service seam: a recipe run in a distinct worker PID with the
//! service audit trail (actor, outcome, recipe digest) and the
//! worker audit trail (digest, limits, cleanup verdict) but no
//! recipe/output/secret content; sandbox probes finding no host
//! socket, no server credential environment, no PVC stand-in
//! file and no network; deterministic cancellation and wall
//! timeout leaving no labeled container; quota and concurrency
//! rejections spawning nothing; and the fail-closed profile when
//! the worker environment cannot verify (AC2).
//!
//! Podman-backed cases print an explicit NOT_RUN line and return
//! when no verified local executor exists, instead of pretending
//! coverage.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::{AuditSink, InMemoryAuditSink};
use hodei_boards::code_mode::{
    CodeModeError, SandboxError, SandboxExecutor, SandboxLimits, DEFAULT_IMAGE,
    UNLOCKABLE_RECIPE,
};
use hodei_boards::code_mode_worker::{
    cleanup_label_by_podman, label_containers, WorkerQuotas, WorkerSandboxExecutor,
};
use hodei_boards::hosted::{
    HostedAuthorizer, HostedCorpus, HostedQueryService, InMemoryCorpusLoader, PolicyBundleDraft,
    TrustedScope,
};
use hodei_boards::hosted_isolation::CancellationFlag;
use hodei_boards::registry::{RegisterProject, RegisterSource, RegistryService};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_hrn::Hrn;
use serde_json::Value;

const WORKER_BIN: &str = env!("CARGO_BIN_EXE_hodei-boards");

struct TestAuthenticator;

fn claims(account: &str, kind: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:{kind}/{name}")).expect("subject"),
        AccountId::new(account).expect("account"),
    )
    .with_attributes(BTreeMap::new())
}

#[async_trait]
impl PrincipalAuthenticator for TestAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        let token = match credentials {
            Credentials::Bearer(token) => token.as_str(),
            _ => return Err(AuthenticationError::MissingCredentials),
        };
        match token {
            "alice" => Ok(claims("acme", "User", "alice")),
            _ => Err(AuthenticationError::InvalidCredentials),
        }
    }
}

async fn context_for(token: &str) -> VerifiedContext {
    let principal = verify_principal(&TestAuthenticator, &Credentials::bearer(token))
        .await
        .expect("verified principal");
    VerifiedContext::from_principal(principal)
}

const POLICY: &str = r#"
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-3");
"#;

fn task(id: &str, title: &str, status: &str) -> Task {
    Task {
        id: id.to_string(),
        title: title.to_string(),
        status: status.to_string(),
        description: "synthetic body".to_string(),
        ..Task::default()
    }
}

fn corpus() -> HostedCorpus {
    HostedCorpus {
        config: BacklogConfig {
            statuses: vec!["To Do".to_string(), "Done".to_string()],
            task_prefix: Some("HDB".to_string()),
            ..BacklogConfig::default()
        },
        tasks: vec![
            task("HDB-1", "Ready one", "To Do"),
            task("HDB-2", "Ready two", "To Do"),
            task("HDB-3", "Finished three", "Done"),
        ],
        documents: vec![],
        decisions: vec![],
    }
}

fn source_hrn() -> Hrn {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-main",
    )
    .expect("hrn")
}

fn unique_audit_file(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let path = std::env::temp_dir().join(format!(
        "hdb289-{label}-{}-{nanos}.jsonl",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&path);
    path
}

fn worker(
    quotas: WorkerQuotas,
    audit_file: &Path,
) -> Arc<WorkerSandboxExecutor> {
    Arc::new(
        WorkerSandboxExecutor::with_runtime(WORKER_BIN, "podman", DEFAULT_IMAGE)
            .with_quotas(quotas)
            .with_audit_file(audit_file.to_path_buf()),
    )
}

/// The worker when its environment verifies ready; otherwise the
/// test prints NOT_RUN and returns early.
fn ready_worker(
    quotas: WorkerQuotas,
    audit_file: &Path,
) -> Option<Arc<WorkerSandboxExecutor>> {
    let executor = worker(quotas, audit_file);
    if executor.available() {
        Some(executor)
    } else {
        eprintln!("NOT_RUN: team worker environment unavailable locally");
        None
    }
}

async fn build_service(
    executor: Arc<WorkerSandboxExecutor>,
    audit: Arc<InMemoryAuditSink>,
) -> (Arc<HostedQueryService>, VerifiedContext, TrustedScope) {
    let registry = Arc::new(RegistryService::new(
        Arc::new(InMemoryRegistryStore::new()),
        Arc::new(InMemoryAuditSink::new()),
    ));
    let alice = context_for("alice").await;
    let source_id = SourceId::new("src-main").expect("source id");
    registry
        .register_source(
            &alice,
            RegisterSource {
                source_id: source_id.clone(),
                canonical_location: CanonicalLocation::new("mem://acme/src-main")
                    .expect("location"),
                authority_mode: AuthorityMode::Owner,
                capabilities: SourceCapabilities::read_write(),
            },
        )
        .expect("register source");
    registry
        .register_project(
            &alice,
            RegisterProject {
                project_path: "proj-main".to_string(),
                name: "proj-main".to_string(),
                owner_source: source_id,
                repositories: vec![],
            },
        )
        .expect("register project");
    let loader = Arc::new(InMemoryCorpusLoader::new());
    loader.insert(&source_hrn(), corpus());
    let bundle = PolicyBundleDraft::new("rev289", None, POLICY)
        .publish()
        .expect("valid bundle");
    let authorizer = Arc::new(HostedAuthorizer::new(bundle));
    let audit_dyn: Arc<dyn AuditSink> = audit;
    let service = Arc::new(
        HostedQueryService::new(authorizer, registry, loader)
            .with_code_mode_executor(executor)
            .with_code_mode_audit(audit_dyn),
    );
    let scope = service.scope_for_source(&alice, &source_hrn()).expect("scope");
    (service, alice, scope)
}

/// Bounded poll until at least one container carries `label`.
fn wait_label_present(label: &str, timeout: Duration) -> Result<(), String> {
    let started = Instant::now();
    loop {
        match label_containers(Path::new("podman"), label) {
            Some(ids) if !ids.is_empty() => return Ok(()),
            _ => {}
        }
        if started.elapsed() >= timeout {
            return Err(format!(
                "timed out after {timeout:?} waiting for a container with label {label}"
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Bounded poll until no container carries `label` any more.
fn wait_label_gone(label: &str, timeout: Duration) -> Result<(), String> {
    let started = Instant::now();
    loop {
        match label_containers(Path::new("podman"), label) {
            Some(ids) if ids.is_empty() => return Ok(()),
            _ => {}
        }
        if started.elapsed() >= timeout {
            return Err(format!(
                "timed out after {timeout:?} waiting for label {label} containers to disappear"
            ));
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Armed sweep: on every exit path the executor's last labeled
/// containers are removed (the runs under test must already have
/// cleaned up; this only prevents leaks on failure paths).
struct LabelSweepGuard(Arc<WorkerSandboxExecutor>);

impl Drop for LabelSweepGuard {
    fn drop(&mut self) {
        if let Some(label) = self.0.last_session_label() {
            cleanup_label_by_podman(Path::new("podman"), &label);
        }
    }
}

fn read_worker_audit(path: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}

fn service_audit(
    audit: &InMemoryAuditSink,
    action: &str,
) -> Vec<hodei_boards::audit::AuditRecord> {
    audit
        .records()
        .into_iter()
        .filter(|record| record.action == action)
        .collect()
}

/// AC1: a recipe runs in the separate worker process through the
/// service seam; both audit trails record it without content.
#[tokio::test]
async fn ac1_recipe_runs_in_separate_worker_with_both_audits() {
    let audit_path = unique_audit_file("run");
    let Some(executor) = ready_worker(WorkerQuotas::default(), &audit_path) else {
        return;
    };
    let _guard = LabelSweepGuard(Arc::clone(&executor));
    let audit = Arc::new(InMemoryAuditSink::new());
    let (service, alice, scope) =
        build_service(Arc::clone(&executor), Arc::clone(&audit)).await;
    let run = service
        .run_code_mode_recipe(
            &alice,
            &scope,
            UNLOCKABLE_RECIPE,
            &SandboxLimits::for_tests(),
            &CancellationFlag::new(),
        )
        .expect("team recipe run");
    let ids: Vec<&str> = run
        .results
        .as_array()
        .expect("results array")
        .iter()
        .filter_map(|value| value.get("id").and_then(Value::as_str))
        .collect();
    assert_eq!(ids, vec!["HDB-1", "HDB-2"], "{}", run.results);
    assert_eq!(run.measurement.executor, "team-worker");
    assert!(run.measurement.calls >= 1, "{:?}", run.measurement);
    // Separate process: the worker PID differs from this harness.
    let worker_pid = executor.worker_pid().expect("worker spawned");
    assert_ne!(worker_pid, std::process::id());
    // Cleanup after success: no labeled container survives.
    let label = executor.last_session_label().expect("session label");
    wait_label_gone(&label, Duration::from_secs(10))
        .unwrap_or_else(|d| panic!("{d}; label={label}"));
    // Service audit: who, outcome token, recipe digest — one entry.
    let records = service_audit(&audit, "code_mode.run");
    assert_eq!(records.len(), 1, "{records:?}");
    let record = &records[0];
    assert!(record.actor.contains("alice"), "{record:?}");
    assert_eq!(record.tenant, "acme");
    assert_eq!(record.outcome, "succeeded");
    assert_eq!(
        record.operation_key.as_deref(),
        Some(format!("recipe-sha256:{}", sha256_hex(UNLOCKABLE_RECIPE.as_bytes())).as_str())
    );
    // Worker audit: digest, limits, cleanup verdict; no content.
    let worker_records = read_worker_audit(&audit_path);
    assert_eq!(worker_records.len(), 1, "{worker_records:?}");
    let entry = &worker_records[0];
    assert_eq!(entry["outcome"], "succeeded");
    assert_eq!(entry["cleanupVerified"], true);
    assert_eq!(entry["spawned"], true);
    assert_eq!(
        entry["recipeSha256"],
        sha256_hex(UNLOCKABLE_RECIPE.as_bytes())
    );
    assert_eq!(entry["limits"]["wallMillis"], 5000);
    assert_eq!(entry["workerPid"], worker_pid);
    let raw = std::fs::read_to_string(&audit_path).expect("worker audit file");
    assert!(!raw.contains("t['readiness']"), "recipe text leaked: {raw}");
    assert!(!raw.contains("Ready one"), "record content leaked: {raw}");
    eprintln!(
        "AC1-TEAM-RUN workerPid={worker_pid} label={label} cleanup=verified"
    );
    let _ = std::fs::remove_file(&audit_path);
}

/// AC1: inside the sandbox there is no host socket, no server
/// credential environment, no PVC/project file and no network.
#[tokio::test]
async fn ac1_sandbox_probe_finds_no_socket_secret_pvc_or_network() {
    let audit_path = unique_audit_file("probe");
    let Some(executor) = ready_worker(WorkerQuotas::default(), &audit_path) else {
        return;
    };
    let _guard = LabelSweepGuard(Arc::clone(&executor));
    std::env::set_var("HDB289_TEST_SECRET", "server-credential-sentinel");
    let pvc_dir = std::env::temp_dir().join(format!("hdb289-pvc-{}", std::process::id()));
    std::fs::create_dir_all(&pvc_dir).expect("pvc stand-in dir");
    let sentinel = pvc_dir.join("pvc-secret.txt");
    std::fs::write(&sentinel, "PVC-SENTINEL-CONTENT-289").expect("pvc sentinel");
    let audit = Arc::new(InMemoryAuditSink::new());
    let (service, alice, scope) = build_service(Arc::clone(&executor), audit).await;
    let recipe = format!(
        "import os, socket, urllib.request\n\
         out = {{'env_secret': os.environ.get('HDB289_TEST_SECRET')}}\n\
         for name, path in [('pvc', {sentinel:?}), ('podman_sock', '/run/podman/podman.sock'), ('docker_sock', '/run/docker.sock'), ('xdg_sock', '/run/user/1000/podman/podman.sock')]:\n\
         \x20   try:\n\
         \x20       open(path).read()\n\
         \x20       out[name] = 'OPENED'\n\
         \x20   except Exception as e:\n\
         \x20       out[name] = type(e).__name__\n\
         try:\n\
         \x20   s = socket.socket(socket.AF_UNIX)\n\
         \x20   s.settimeout(2)\n\
         \x20   s.connect('/run/podman/podman.sock')\n\
         \x20   out['unix_connect'] = 'CONNECTED'\n\
         except Exception as e:\n\
         \x20   out['unix_connect'] = type(e).__name__\n\
         try:\n\
         \x20   urllib.request.urlopen('http://127.0.0.1:9/', timeout=2)\n\
         \x20   out['net'] = 'reachable'\n\
         except Exception as e:\n\
         \x20   out['net'] = type(e).__name__\n\
         emit(out)\n"
    );
    let run = service
        .run_code_mode_recipe(
            &alice,
            &scope,
            &recipe,
            &SandboxLimits::for_tests(),
            &CancellationFlag::new(),
        )
        .expect("probe run");
    let rendered = run.results.to_string();
    assert!(!rendered.contains("server-credential-sentinel"), "{rendered}");
    assert!(!rendered.contains("PVC-SENTINEL-CONTENT-289"), "{rendered}");
    assert_eq!(run.results.get("env_secret"), Some(&Value::Null), "{rendered}");
    for probe in ["pvc", "podman_sock", "docker_sock", "xdg_sock"] {
        assert_ne!(
            run.results.get(probe).and_then(Value::as_str),
            Some("OPENED"),
            "{probe}: {rendered}"
        );
    }
    assert_ne!(
        run.results.get("unix_connect").and_then(Value::as_str),
        Some("CONNECTED"),
        "{rendered}"
    );
    assert_ne!(
        run.results.get("net").and_then(Value::as_str),
        Some("reachable"),
        "unauthorized network must be rejected: {rendered}"
    );
    let label = executor.last_session_label().expect("session label");
    wait_label_gone(&label, Duration::from_secs(10))
        .unwrap_or_else(|d| panic!("{d}; label={label}"));
    eprintln!("AC1-PROBE probe={rendered} label={label} cleanup=verified");
    let _ = std::fs::remove_dir_all(&pvc_dir);
    let _ = std::fs::remove_file(&audit_path);
}

/// Generous wall quota so cancellation scenarios can request long
/// walls without tripping the per-run ceiling first.
fn long_wall_quotas() -> WorkerQuotas {
    WorkerQuotas {
        max_wall: Duration::from_secs(120),
        ..WorkerQuotas::default()
    }
}

/// AC1: cancellation after the container is observably running
/// kills and reaps it, reports `Cancelled`, leaves no labeled
/// container and is audited on both trails.
#[tokio::test]
async fn ac1_cancellation_kills_container_and_audits() {
    let audit_path = unique_audit_file("cancel");
    let Some(executor) = ready_worker(long_wall_quotas(), &audit_path) else {
        return;
    };
    let _guard = LabelSweepGuard(Arc::clone(&executor));
    let audit = Arc::new(InMemoryAuditSink::new());
    let (service, alice, scope) =
        build_service(Arc::clone(&executor), Arc::clone(&audit)).await;
    let alice = Arc::new(alice);
    let scope = Arc::new(scope);
    let cancel = CancellationFlag::new();
    let (sender, outcome) = mpsc::channel();
    {
        let cancel = cancel.clone();
        std::thread::spawn(move || {
            let result = service.run_code_mode_recipe(
                &alice,
                &scope,
                "while True:\n    pass\n",
                &SandboxLimits::for_tests().with_wall(Duration::from_secs(60)),
                &cancel,
            );
            let _ = sender.send(result.map(|_| ()));
        });
    }
    // Observable start: the session label is assigned by the
    // parent before the run frame, the container appears under it.
    let started = Instant::now();
    let label = loop {
        if let Some(label) = executor.last_session_label() {
            break label;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "session label never recorded"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    wait_label_present(&label, Duration::from_secs(20))
        .unwrap_or_else(|d| panic!("{d}; label={label}"));
    eprintln!("AC1-CANCEL START-SIGNAL label={label}");
    let cancel_started = Instant::now();
    cancel.cancel();
    let result = outcome
        .recv_timeout(Duration::from_secs(15))
        .expect("cancelled run returns within bound");
    assert!(
        cancel_started.elapsed() < Duration::from_secs(10),
        "cancellation took {:?}",
        cancel_started.elapsed()
    );
    assert_eq!(
        result.unwrap_err(),
        CodeModeError::Sandbox(SandboxError::Cancelled)
    );
    wait_label_gone(&label, Duration::from_secs(10))
        .unwrap_or_else(|d| panic!("{d}; label={label}"));
    let records = service_audit(&audit, "code_mode.run");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].outcome, "cancelled");
    let worker_records = read_worker_audit(&audit_path);
    assert_eq!(worker_records.len(), 1, "{worker_records:?}");
    assert_eq!(worker_records[0]["outcome"], "cancelled");
    assert_eq!(worker_records[0]["cleanupVerified"], true);
    assert_eq!(worker_records[0]["spawned"], true);
    eprintln!("AC1-CANCEL label={label} survivors=none audits=both");
    let _ = std::fs::remove_file(&audit_path);
}

/// AC1: the wall bound kills a sleeping recipe, cleanup holds and
/// the timeout is audited.
#[tokio::test]
async fn ac1_wall_timeout_kills_cleans_and_audits() {
    let audit_path = unique_audit_file("wall");
    let Some(executor) = ready_worker(WorkerQuotas::default(), &audit_path) else {
        return;
    };
    let _guard = LabelSweepGuard(Arc::clone(&executor));
    let audit = Arc::new(InMemoryAuditSink::new());
    let (service, alice, scope) =
        build_service(Arc::clone(&executor), Arc::clone(&audit)).await;
    let result = service.run_code_mode_recipe(
        &alice,
        &scope,
        "import time\ntime.sleep(30)\nemit('unreachable')\n",
        &SandboxLimits::for_tests().with_wall(Duration::from_millis(300)),
        &CancellationFlag::new(),
    );
    assert_eq!(
        result.unwrap_err(),
        CodeModeError::Sandbox(SandboxError::WallTimeExceeded)
    );
    let label = executor.last_session_label().expect("session label");
    wait_label_gone(&label, Duration::from_secs(10))
        .unwrap_or_else(|d| panic!("{d}; label={label}"));
    let records = service_audit(&audit, "code_mode.run");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].outcome, "wall_time_exceeded");
    let worker_records = read_worker_audit(&audit_path);
    assert_eq!(worker_records.len(), 1, "{worker_records:?}");
    assert_eq!(worker_records[0]["outcome"], "wall_time_exceeded");
    assert_eq!(worker_records[0]["cleanupVerified"], true);
    eprintln!("AC1-WALL label={label} survivors=none");
    let _ = std::fs::remove_file(&audit_path);
}

/// AC2 quota: limits over the worker ceiling are rejected before
/// any spawn, audited as such, and no container ever appears.
#[tokio::test]
async fn ac2_quota_rejection_spawns_nothing_and_audits() {
    let audit_path = unique_audit_file("quota");
    let quotas = WorkerQuotas {
        max_wall: Duration::from_secs(2),
        ..WorkerQuotas::default()
    };
    let executor = worker(quotas, &audit_path);
    let _guard = LabelSweepGuard(Arc::clone(&executor));
    let audit = Arc::new(InMemoryAuditSink::new());
    let (service, alice, scope) =
        build_service(Arc::clone(&executor), Arc::clone(&audit)).await;
    let result = service.run_code_mode_recipe(
        &alice,
        &scope,
        UNLOCKABLE_RECIPE,
        &SandboxLimits::for_tests().with_wall(Duration::from_secs(60)),
        &CancellationFlag::new(),
    );
    assert_eq!(
        result.unwrap_err(),
        CodeModeError::Sandbox(SandboxError::QuotaExceeded)
    );
    let label = executor.last_session_label().expect("session label");
    // Nothing was spawned: the label never appears (bounded check
    // on the empty state, then immediate absence).
    assert_eq!(label_containers(Path::new("podman"), &label), Some(Vec::new()));
    let records = service_audit(&audit, "code_mode.run");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].outcome, "quota_exceeded");
    let worker_records = read_worker_audit(&audit_path);
    assert_eq!(worker_records.len(), 1, "{worker_records:?}");
    assert_eq!(worker_records[0]["outcome"], "quota_exceeded");
    assert_eq!(worker_records[0]["spawned"], false);
    eprintln!("AC2-QUOTA label={label} spawned=false");
    let _ = std::fs::remove_file(&audit_path);
}

/// AC2 quota: with one run in flight and `max_concurrent=1`, a
/// second run is rejected immediately; cancelling the first then
/// leaves no container behind.
#[tokio::test]
async fn ac2_concurrency_quota_rejects_second_run() {
    let audit_path = unique_audit_file("conc");
    let quotas = WorkerQuotas {
        max_wall: Duration::from_secs(120),
        max_concurrent: 1,
        ..WorkerQuotas::default()
    };
    let Some(executor) = ready_worker(quotas, &audit_path) else {
        return;
    };
    let _guard = LabelSweepGuard(Arc::clone(&executor));
    let audit = Arc::new(InMemoryAuditSink::new());
    let (service, alice, scope) =
        build_service(Arc::clone(&executor), Arc::clone(&audit)).await;
    let alice = Arc::new(alice);
    let scope = Arc::new(scope);
    let cancel = CancellationFlag::new();
    let (sender, outcome) = mpsc::channel();
    {
        let cancel = cancel.clone();
        let service = Arc::clone(&service);
        std::thread::spawn(move || {
            let result = service.run_code_mode_recipe(
                &alice,
                &scope,
                "while True:\n    pass\n",
                &SandboxLimits::for_tests().with_wall(Duration::from_secs(60)),
                &cancel,
            );
            let _ = sender.send(result.map(|_| ()));
        });
    }
    let started = Instant::now();
    let first_label = loop {
        if let Some(label) = executor.last_session_label() {
            break label;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "first session label never recorded"
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    wait_label_present(&first_label, Duration::from_secs(20))
        .unwrap_or_else(|d| panic!("{d}; label={first_label}"));
    // Second run at the executor seam: the worker is at quota.
    let second = executor.run(
        "emit(1)\n",
        b"{}",
        &SandboxLimits::for_tests(),
        &CancellationFlag::new(),
    );
    assert_eq!(second.unwrap_err(), SandboxError::QuotaExceeded);
    let second_label = executor.last_session_label().expect("second label");
    assert_eq!(
        label_containers(Path::new("podman"), &second_label),
        Some(Vec::new()),
        "rejected run must not spawn"
    );
    cancel.cancel();
    let result = outcome
        .recv_timeout(Duration::from_secs(15))
        .expect("first run returns after cancel");
    assert_eq!(
        result.unwrap_err(),
        CodeModeError::Sandbox(SandboxError::Cancelled)
    );
    wait_label_gone(&first_label, Duration::from_secs(10))
        .unwrap_or_else(|d| panic!("{d}; label={first_label}"));
    eprintln!("AC2-CONCURRENCY first={first_label} second={second_label} survivors=none");
    let _ = std::fs::remove_file(&audit_path);
}

/// AC2 fail-closed: without a verified worker environment the
/// profile stays disabled and says why (stable reason codes), the
/// executor reports unavailable, and the attempt is audited.
#[tokio::test]
async fn ac2_profile_fails_closed_without_verified_environment() {
    // Runtime missing inside the worker.
    let audit_path = unique_audit_file("closed");
    let executor = Arc::new(WorkerSandboxExecutor::with_runtime(
        WORKER_BIN,
        "/nonexistent-hdb289/podman",
        DEFAULT_IMAGE,
    ));
    let profile = executor.team_profile(true);
    assert!(!profile.enabled, "{profile:?}");
    assert!(!profile.ready);
    assert_eq!(profile.reasons, vec!["podman_missing".to_string()], "{profile:?}");
    assert!(!executor.available());
    assert_eq!(
        executor
            .run(
                "emit(1)\n",
                b"{}",
                &SandboxLimits::for_tests(),
                &CancellationFlag::new(),
            )
            .unwrap_err(),
        SandboxError::ExecutorUnavailable
    );
    // Unrequested profile never spawns a worker.
    let off = executor.team_profile(false);
    assert!(!off.enabled);
    assert_eq!(off.reasons, vec!["not_requested".to_string()]);
    // Worker binary missing entirely.
    let ghost = WorkerSandboxExecutor::with_runtime(
        "/nonexistent-hdb289/hodei-boards",
        "podman",
        DEFAULT_IMAGE,
    );
    let ghost_profile = ghost.team_profile(true);
    assert!(!ghost_profile.enabled, "{ghost_profile:?}");
    assert_eq!(
        ghost_profile.reasons,
        vec!["worker_unavailable".to_string()],
        "{ghost_profile:?}"
    );
    assert!(!ghost.available());
    // At the executor seam the run frame reaches the worker,
    // which rejects it as unavailable and audits exactly that.
    let with_audit = Arc::new(
        WorkerSandboxExecutor::with_runtime(
            WORKER_BIN,
            "/nonexistent-hdb289/podman",
            DEFAULT_IMAGE,
        )
        .with_audit_file(&audit_path),
    );
    assert_eq!(
        with_audit
            .run(
                "emit(1)\n",
                b"{}",
                &SandboxLimits::for_tests(),
                &CancellationFlag::new(),
            )
            .unwrap_err(),
        SandboxError::ExecutorUnavailable
    );
    let worker_records = read_worker_audit(&audit_path);
    assert_eq!(worker_records.len(), 1, "{worker_records:?}");
    assert_eq!(worker_records[0]["outcome"], "executor_unavailable");
    assert_eq!(worker_records[0]["spawned"], false);
    // Through the service seam the ping gate answers first, so
    // the attempt lands in the service audit trail (who/outcome)
    // and no second worker record is produced.
    let audit = Arc::new(InMemoryAuditSink::new());
    let (service, alice, scope) = build_service(with_audit, Arc::clone(&audit)).await;
    let result = service.run_code_mode_recipe(
        &alice,
        &scope,
        UNLOCKABLE_RECIPE,
        &SandboxLimits::for_tests(),
        &CancellationFlag::new(),
    );
    assert_eq!(result.unwrap_err(), CodeModeError::ExecutorUnavailable);
    let records = service_audit(&audit, "code_mode.run");
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].outcome, "executor_unavailable");
    assert_eq!(read_worker_audit(&audit_path).len(), 1);
    eprintln!("AC2-FAIL-CLOSED reasons=podman_missing,worker_unavailable audited=true");
    let _ = std::fs::remove_file(&audit_path);
}

/// Protocol robustness (HDB-289): a non-UTF-8 garbage line answers
/// an error frame without killing the worker, a malformed
/// `inputHex` is rejected as an invalid recipe (never silently
/// run with empty input), and the worker still pongs afterwards.
#[test]
fn worker_protocol_survives_garbage_and_rejects_bad_hex() {
    use std::io::{Read, Write};
    let mut child = std::process::Command::new(WORKER_BIN)
        .args([
            "code-mode-worker",
            "--podman",
            "/nonexistent-hdb289/podman",
            "--image",
            DEFAULT_IMAGE,
        ])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("worker spawns");
    let mut stdin = child.stdin.take().expect("stdin");
    stdin.write_all(b"\xff\xfe not json\n").expect("garbage line");
    let bad_run = serde_json::json!({
        "op": "run",
        "runId": "badhex-1",
        "sessionLabel": "hdb289-badhex-1",
        "program": "emit(1)\n",
        "inputHex": "zz",
        "limits": {
            "wallMillis": 5000,
            "cpuMillicores": 500,
            "memoryBytes": 268435456,
            "maxOutputBytes": 1048576,
            "maxInputBytes": 8388608,
        },
    });
    stdin
        .write_all(format!("{bad_run}\n").as_bytes())
        .expect("bad-hex run frame");
    stdin
        .write_all(b"{\"op\":\"ping\",\"runId\":\"ping-1\"}\n")
        .expect("ping frame");
    drop(stdin);
    let mut stdout = child.stdout.take().expect("stdout");
    let mut text = String::new();
    stdout.read_to_string(&mut text).expect("worker stdout");
    let status = child.wait().expect("worker exits on stdin close");
    assert!(status.success(), "{status}");
    let frames: Vec<Value> = text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    assert!(
        frames
            .iter()
            .any(|f| f["op"] == "error" && f["error"] == "invalid_request"),
        "garbage must answer invalid_request: {text}"
    );
    let result = frames
        .iter()
        .find(|f| f["op"] == "result" && f["runId"] == "badhex-1")
        .expect("bad-hex result frame");
    assert_eq!(result["ok"], false, "{text}");
    assert_eq!(result["error"], "invalid_recipe", "{text}");
    assert_eq!(result["spawned"], false, "{text}");
    assert!(
        frames.iter().any(|f| f["op"] == "pong"),
        "worker must survive garbage and still pong: {text}"
    );
    eprintln!("AC2-PROTOCOL garbage=invalid_request badhex=invalid_recipe pong=ok");
}
