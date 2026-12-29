//! HDB-91 (DIST-API3) Code Mode journey: a read recipe over
//! authorized hosted queries returns five results equivalent to the
//! direct query, with measured calls/bytes/context cost; the
//! sandbox sees no host credentials, checkout or network and runs
//! under hard limits; a missing executor reports unavailability and
//! never falls back to in-process execution; cancellation leaves no
//! container behind; writes never happen inside the sandbox.
//!
//! HDB-132 makes the cancellation cases deterministic: the start
//! signal is observed (the session container visible through
//! `podman ps` under its own label) under an explicit bound,
//! cancellation is exercised before and after that signal
//! (repeatedly, and with runs in parallel), removal of the test's
//! own labeled containers is armed on every exit path, and a
//! start-signal timeout fails with a diagnostic instead of
//! passing on retry.
//!
//! Podman-backed cases print an explicit NOT_RUN line and return
//! when no local executor exists, instead of pretending coverage.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::code_mode::{
    public_task_value, CodeModeError, PodmanExecutor, SandboxError, SandboxExecutor, SandboxLimits,
    SandboxRun, UnavailableExecutor, UNLOCKABLE_RECIPE,
};
use hodei_boards::hosted::{
    EffectiveBundle, HostedAuthorizer, HostedCorpus, HostedQueryService, InMemoryCorpusLoader,
    PolicyBundleDraft,
};
use hodei_boards::hosted_isolation::CancellationFlag;
use hodei_boards::registry::{RegisterProject, RegisterSource, RegistryService};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{AuthorityMode, CanonicalLocation, SourceCapabilities, SourceId};
use hodei_boards_store::registry::InMemoryRegistryStore;
use hodei_hrn::Hrn;
use serde_json::Value;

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
            "bob" => Ok(claims("acme", "User", "bob")),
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
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-3");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-4");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-5");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-6");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-7");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-8");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-10");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-11");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/bob", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/HDB-2");
"#;

fn effective(revision: &str, policies: &str) -> EffectiveBundle {
    PolicyBundleDraft::new(revision, None, policies)
        .publish()
        .expect("valid bundle")
}

fn task(id: &str, title: &str, status: &str, body: &str) -> Task {
    Task {
        id: id.to_string(),
        title: title.to_string(),
        status: status.to_string(),
        description: body.to_string(),
        raw_content: body.to_string(),
        ..Task::default()
    }
}

fn fat(tag: &str) -> String {
    format!("{tag} {}", "detail ".repeat(60))
}

fn corpus() -> HostedCorpus {
    let mut blocked_visible = task("HDB-7", "Blocked by HDB-1", "To Do", &fat("blocked"));
    blocked_visible.dependencies = vec!["HDB-1".to_string()];
    let mut blocked_hidden = task("HDB-8", "Blocked by hidden", "To Do", &fat("hidden-dep"));
    blocked_hidden.dependencies = vec!["HDB-9".to_string()];
    HostedCorpus {
        config: BacklogConfig {
            statuses: vec!["To Do".to_string(), "Done".to_string()],
            task_prefix: Some("HDB".to_string()),
            ..BacklogConfig::default()
        },
        tasks: vec![
            blocked_visible,
            task("HDB-2", "Beta bob only title", "To Do", &fat("bob-only")),
            task("HDB-1", "Ready one", "To Do", &fat("ready-one")),
            task("HDB-3", "Ready three", "To Do", &fat("ready-three")),
            task("HDB-10", "Finished ten", "Done", &fat("finished")),
            task("HDB-4", "Ready four", "To Do", &fat("ready-four")),
            task("HDB-5", "Ready five", "To Do", &fat("ready-five")),
            task("HDB-6", "Ready six", "To Do", &fat("ready-six")),
            blocked_hidden,
            task(
                "HDB-9",
                "HIDDEN-DEP-SENTINEL title",
                "To Do",
                &fat("hidden"),
            ),
            task(
                "HDB-11",
                "Ready eleven overflow",
                "To Do",
                &fat("ready-overflow"),
            ),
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

async fn build_service(
    executor: Option<Arc<dyn SandboxExecutor>>,
) -> (
    Arc<HostedQueryService>,
    VerifiedContext,
    hodei_boards::hosted::TrustedScope,
) {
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
    let authorizer = Arc::new(HostedAuthorizer::new(effective("rev1", POLICY)));
    let mut service = HostedQueryService::new(authorizer, registry, loader);
    if let Some(executor) = executor {
        service = service.with_code_mode_executor(executor);
    }
    let service = Arc::new(service);
    let scope = service
        .scope_for_source(&alice, &source_hrn())
        .expect("scope");
    (service, alice, scope)
}

/// Podman executor when the local runtime and image exist;
/// otherwise the test prints NOT_RUN and returns early.
fn podman_executor() -> Option<Arc<PodmanExecutor>> {
    let executor = PodmanExecutor::detect();
    if executor.available() {
        Some(Arc::new(executor))
    } else {
        eprintln!("NOT_RUN: podman executor or python image unavailable locally");
        None
    }
}

fn direct_unlockable(
    service: &HostedQueryService,
    context: &VerifiedContext,
    scope: &hodei_boards::hosted::TrustedScope,
) -> Value {
    let listed = service.list_tasks(context, scope).expect("direct list");
    let ready: Vec<Value> = listed
        .into_iter()
        .filter(|(_task, readiness)| readiness.is_ready)
        .take(5)
        .map(|(task, readiness)| public_task_value(&task, &readiness))
        .collect();
    Value::Array(ready)
}

#[tokio::test]
async fn ac1_unlockable_recipe_matches_direct_query_with_measurement() {
    let Some(executor) = podman_executor() else {
        return;
    };
    let (service, alice, scope) = build_service(Some(executor)).await;
    let run = service
        .run_code_mode_recipe(
            &alice,
            &scope,
            UNLOCKABLE_RECIPE,
            &SandboxLimits::for_tests(),
            &CancellationFlag::new(),
        )
        .expect("recipe run");
    let direct = direct_unlockable(&service, &alice, &scope);
    assert_eq!(
        run.results, direct,
        "sandbox results differ from direct query"
    );
    let results = run.results.as_array().expect("five results array");
    assert_eq!(results.len(), 5);
    let ids: Vec<&str> = results
        .iter()
        .filter_map(|value| value.get("id").and_then(Value::as_str))
        .collect();
    assert_eq!(ids, vec!["HDB-1", "HDB-3", "HDB-4", "HDB-5", "HDB-6"]);
    let rendered = run.results.to_string();
    assert!(!rendered.contains("HIDDEN-DEP-SENTINEL"), "{rendered}");
    assert!(!rendered.contains("Beta bob only"), "{rendered}");
    assert!(!rendered.contains("Ready eleven"), "{rendered}");
    let measurement = &run.measurement;
    assert_eq!(measurement.executor, "podman");
    assert!(measurement.calls >= 1, "{measurement:?}");
    assert!(
        measurement.input_bytes > measurement.output_bytes,
        "{measurement:?}"
    );
    assert!(
        measurement.output_bytes < measurement.direct_bytes,
        "{measurement:?}"
    );
    assert_eq!(
        measurement.context_saved_bytes,
        measurement.direct_bytes - measurement.output_bytes
    );
    eprintln!(
        "MEASURE calls={} input={}B output={}B direct={}B saved={}B",
        measurement.calls,
        measurement.input_bytes,
        measurement.output_bytes,
        measurement.direct_bytes,
        measurement.context_saved_bytes
    );
}

#[tokio::test]
async fn ac1_recipe_keeps_other_principal_isolated() {
    let Some(executor) = podman_executor() else {
        return;
    };
    let (service, _alice, scope) = build_service(Some(executor)).await;
    let bob = context_for("bob").await;
    let run = service
        .run_code_mode_recipe(
            &bob,
            &scope,
            UNLOCKABLE_RECIPE,
            &SandboxLimits::for_tests(),
            &CancellationFlag::new(),
        )
        .expect("bob recipe run");
    let rendered = run.results.to_string();
    assert!(rendered.contains("HDB-2"), "{rendered}");
    assert!(!rendered.contains("HDB-1"), "{rendered}");
    assert!(!rendered.contains("HIDDEN-DEP-SENTINEL"), "{rendered}");
    assert!(!rendered.contains("Ready one"), "{rendered}");
}

#[tokio::test]
async fn ac2_sandbox_denies_env_checkout_and_network() {
    let Some(executor) = podman_executor() else {
        return;
    };
    std::env::set_var("HDB91_TEST_SECRET", "host-secret-value");
    let probe_dir = std::env::temp_dir().join(format!("hdb91-probe-{}", std::process::id()));
    std::fs::create_dir_all(&probe_dir).expect("probe dir");
    let sentinel = probe_dir.join("checkout-secret.txt");
    std::fs::write(&sentinel, "CHECKOUT-SENTINEL-CONTENT").expect("sentinel");
    let (service, alice, scope) = build_service(Some(executor)).await;
    let recipe = format!(
        "import os, urllib.request\n\
         out = {{'env_secret': os.environ.get('HDB91_TEST_SECRET'), 'home': os.environ.get('HOME')}}\n\
         try:\n\
         \x20   out['checkout'] = open({sentinel:?}).read()\n\
         except Exception as e:\n\
         \x20   out['checkout'] = type(e).__name__\n\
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
    assert!(!rendered.contains("host-secret-value"), "{rendered}");
    assert!(
        !rendered.contains("CHECKOUT-SENTINEL-CONTENT"),
        "{rendered}"
    );
    assert_eq!(
        run.results.get("env_secret"),
        Some(&Value::Null),
        "{rendered}"
    );
    assert_ne!(
        run.results.get("net").and_then(Value::as_str),
        Some("reachable"),
        "{rendered}"
    );
    let _ = std::fs::remove_dir_all(&probe_dir);
}

#[tokio::test]
async fn ac2_limits_kill_output_flood_wall_and_memory_hog() {
    let Some(executor) = podman_executor() else {
        return;
    };
    let (service, alice, scope) = build_service(Some(executor)).await;
    let started = std::time::Instant::now();
    let flood = service.run_code_mode_recipe(
        &alice,
        &scope,
        "while True:\n    print('x' * 65536)\n",
        &SandboxLimits::for_tests(),
        &CancellationFlag::new(),
    );
    assert_eq!(
        flood.unwrap_err(),
        CodeModeError::Sandbox(SandboxError::OutputTooLarge)
    );
    let slow = service.run_code_mode_recipe(
        &alice,
        &scope,
        "import time\ntime.sleep(10)\nemit('unreachable')\n",
        &SandboxLimits::for_tests().with_wall(Duration::from_millis(300)),
        &CancellationFlag::new(),
    );
    assert_eq!(
        slow.unwrap_err(),
        CodeModeError::Sandbox(SandboxError::WallTimeExceeded)
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    let hog = service.run_code_mode_recipe(
        &alice,
        &scope,
        "blob = bytearray(512 * 1024 * 1024)\nemit(len(blob))\n",
        &SandboxLimits::for_tests().with_memory_bytes(64 * 1024 * 1024),
        &CancellationFlag::new(),
    );
    assert_eq!(
        hog.unwrap_err(),
        CodeModeError::Sandbox(SandboxError::ExecutionFailed)
    );
}

#[tokio::test]
async fn ac2_missing_executor_reports_unavailable_without_fallback() {
    // No executor composed at all.
    let (service, alice, scope) = build_service(None).await;
    let missing = service.run_code_mode_recipe(
        &alice,
        &scope,
        UNLOCKABLE_RECIPE,
        &SandboxLimits::for_tests(),
        &CancellationFlag::new(),
    );
    assert_eq!(missing.unwrap_err(), CodeModeError::ExecutorUnavailable);
    // Explicitly composed unavailable executor.
    let (service, alice, scope) = build_service(Some(Arc::new(UnavailableExecutor))).await;
    let missing = service.run_code_mode_recipe(
        &alice,
        &scope,
        UNLOCKABLE_RECIPE,
        &SandboxLimits::for_tests(),
        &CancellationFlag::new(),
    );
    assert_eq!(missing.unwrap_err(), CodeModeError::ExecutorUnavailable);
    // Podman executor whose runtime or image does not exist.
    let bogus = PodmanExecutor::with_runtime(
        "/nonexistent-hdb91/podman",
        "docker.io/library/python:3.12-slim",
    );
    assert!(!bogus.available());
    let bogus_image =
        PodmanExecutor::with_runtime("podman", "docker.io/library/hdb91-missing-image:nope");
    assert!(!bogus_image.available());
    let (service, alice, scope) = build_service(Some(Arc::new(bogus))).await;
    let missing = service.run_code_mode_recipe(
        &alice,
        &scope,
        UNLOCKABLE_RECIPE,
        &SandboxLimits::for_tests(),
        &CancellationFlag::new(),
    );
    assert_eq!(missing.unwrap_err(), CodeModeError::ExecutorUnavailable);
    // Recipe validation happens before any spawn, without podman.
    let direct = PodmanExecutor::detect().run(
        "   ",
        b"{}",
        &SandboxLimits::for_tests(),
        &CancellationFlag::new(),
    );
    assert_eq!(direct.unwrap_err(), SandboxError::InvalidRecipe);
}

#[tokio::test]
async fn ac2_recipe_failures_are_typed_and_leak_no_output() {
    let Some(executor) = podman_executor() else {
        return;
    };
    let (service, alice, scope) = build_service(Some(executor)).await;
    let boom = service.run_code_mode_recipe(
        &alice,
        &scope,
        "raise RuntimeError('boom-marker')\n",
        &SandboxLimits::for_tests(),
        &CancellationFlag::new(),
    );
    let error = boom.unwrap_err();
    assert_eq!(error, CodeModeError::Sandbox(SandboxError::ExecutionFailed));
    assert!(!error.to_string().contains("boom-marker"), "{error}");
    let plain = service.run_code_mode_recipe(
        &alice,
        &scope,
        "print('not-json')\n",
        &SandboxLimits::for_tests(),
        &CancellationFlag::new(),
    );
    assert_eq!(plain.unwrap_err(), CodeModeError::OutputNotJson);
}

fn labeled_containers(label: &str) -> String {
    let output = std::process::Command::new("podman")
        .args([
            "ps",
            "-a",
            "-q",
            "--filter",
            &format!("label=hdb91-session={label}"),
        ])
        .output()
        .expect("podman ps");
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// HDB-132 explicit bounds for the deterministic cancellation
/// scenarios. When a bound elapses the wait returns its diagnostic
/// and the scenario fails; no wait retries into a pass.
const START_SIGNAL_TIMEOUT: Duration = Duration::from_secs(20);
const SESSION_LABEL_TIMEOUT: Duration = Duration::from_secs(10);
const COLLECT_TIMEOUT: Duration = Duration::from_secs(15);
const DISAPPEAR_TIMEOUT: Duration = Duration::from_secs(15);
const CANCEL_JOIN_BOUND: Duration = Duration::from_secs(10);
const START_POLL_INTERVAL: Duration = Duration::from_millis(50);
const LABEL_POLL_INTERVAL: Duration = Duration::from_millis(10);
const DISAPPEAR_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Ids of running containers carrying exactly this session label,
/// observed through `podman ps`. An `Err` is a failed observation
/// (for example podman cannot be spawned), never a hidden pass:
/// callers keep observing until their bound and then fail with
/// the last observation in the diagnostic.
fn running_labeled_containers(label: &str) -> Result<String, String> {
    let filter = format!("label=hdb91-session={label}");
    let output = std::process::Command::new("podman")
        .args(["ps", "-q", "--filter", &filter])
        .output()
        .map_err(|error| format!("`podman ps -q --filter {filter}` spawn failed: {error}"))?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Bounded wait until the executor records the session label of
/// the run in flight. The label is written before the container
/// spawn, so this only proves the run reached spawn; the
/// observable-start wait below proves a container exists.
fn wait_for_session_label(executor: &PodmanExecutor, timeout: Duration) -> Result<String, String> {
    let started = Instant::now();
    loop {
        if let Some(label) = executor.last_session_label() {
            return Ok(label);
        }
        if started.elapsed() >= timeout {
            return Err(format!(
                "timed out after {timeout:?} (waited {:?}) waiting for the executor to record a session label; expected the run to reach container spawn",
                started.elapsed()
            ));
        }
        std::thread::sleep(LABEL_POLL_INTERVAL);
    }
}

/// The observable start signal: the session container is running
/// and visible through `podman ps` under its own label. Polling
/// is how the signal is observed, not a retry-until-pass: when
/// the bound elapses this returns the diagnostic and the caller
/// must fail (after cancelling and cleaning up), never re-run
/// the scenario silently into a pass.
fn wait_for_observable_start(label: &str, timeout: Duration) -> Result<String, String> {
    let started = Instant::now();
    let mut last_observation: String;
    loop {
        match running_labeled_containers(label) {
            Ok(ids) if !ids.is_empty() => return Ok(ids),
            Ok(_) => {
                last_observation =
                    format!("podman ps reported no running container for label {label}");
            }
            Err(error) => last_observation = error,
        }
        if started.elapsed() >= timeout {
            return Err(format!(
                "timed out after {timeout:?} (waited {:?}) waiting for observable start signal: a running container visible via `podman ps -q --filter label=hdb91-session={label}`; last observation: {last_observation}",
                started.elapsed()
            ));
        }
        std::thread::sleep(START_POLL_INTERVAL);
    }
}

/// Bounded wait until no container, running or stopped, carries
/// the session label any more.
fn wait_for_no_containers(label: &str, timeout: Duration) -> Result<(), String> {
    let started = Instant::now();
    loop {
        let remaining = labeled_containers(label);
        if remaining.is_empty() {
            return Ok(());
        }
        if started.elapsed() >= timeout {
            return Err(format!(
                "timed out after {timeout:?} (waited {:?}) waiting for session containers to disappear; survivors for label {label}: {remaining}",
                started.elapsed()
            ));
        }
        std::thread::sleep(DISAPPEAR_POLL_INTERVAL);
    }
}

/// Removes only the containers carrying exactly this session
/// label (the test's own); foreign containers are never touched.
/// Best effort and panic-free, so it is safe from a drop guard on
/// success, failure and timeout paths alike.
fn cleanup_session_containers(label: &str) {
    let filter = format!("label=hdb91-session={label}");
    let Ok(listed) = std::process::Command::new("podman")
        .args(["ps", "-a", "-q", "--filter", &filter])
        .stdin(std::process::Stdio::null())
        .output()
    else {
        return;
    };
    let text = String::from_utf8_lossy(&listed.stdout);
    let ids: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if ids.is_empty() {
        return;
    }
    let _ = std::process::Command::new("podman")
        .args(["kill", "-s", "KILL"])
        .args(&ids)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    let _ = std::process::Command::new("podman")
        .args(["rm", "-f"])
        .args(&ids)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

/// Armed cleanup for one spawned run: on every exit path
/// (success, timeout, panic) the session containers recorded by
/// its executor are removed when the run handle drops.
struct SessionCleanupGuard(Arc<PodmanExecutor>);

impl Drop for SessionCleanupGuard {
    fn drop(&mut self) {
        if let Some(label) = self.0.last_session_label() {
            cleanup_session_containers(&label);
        }
    }
}

/// One spawned infinite-loop recipe run: its own executor (hence
/// its own session-label slot), cancellation flag and bounded
/// result channel. Cancellation is only exercised against an
/// observed state: before startup, or after the observable
/// start signal has been seen.
struct LoadRun {
    tag: String,
    holder: Arc<PodmanExecutor>,
    cancel: CancellationFlag,
    outcome: mpsc::Receiver<Result<(), CodeModeError>>,
    _guard: SessionCleanupGuard,
}

impl LoadRun {
    async fn spawn(tag: &str) -> Self {
        let executor = Arc::new(PodmanExecutor::detect());
        let holder = Arc::clone(&executor);
        let (service, alice, scope) = build_service(Some(executor)).await;
        let alice = Arc::new(alice);
        let scope = Arc::new(scope);
        let cancel = CancellationFlag::new();
        let (sender, outcome) = mpsc::channel();
        {
            let cancel = cancel.clone();
            std::thread::spawn(move || {
                let outcome = service
                    .run_code_mode_recipe(
                        &alice,
                        &scope,
                        "while True:\n    pass\n",
                        &SandboxLimits::for_tests().with_wall(Duration::from_secs(30)),
                        &cancel,
                    )
                    .map(|_| ());
                let _ = sender.send(outcome);
            });
        }
        let guard = SessionCleanupGuard(Arc::clone(&holder));
        Self {
            tag: tag.to_string(),
            holder,
            cancel,
            outcome,
            _guard: guard,
        }
    }

    /// Cancels the run and collects its outcome within the bound.
    /// Used on failure paths so the worker converges before the
    /// scenario reports its diagnostic instead of being abandoned.
    fn abort(&self) {
        self.cancel.cancel();
        let _ = self.outcome.recv_timeout(COLLECT_TIMEOUT);
    }

    fn wait_label(&self) -> Result<String, String> {
        wait_for_session_label(&self.holder, SESSION_LABEL_TIMEOUT).map_err(|diagnostic| {
            self.abort();
            format!(
                "{}: {diagnostic}; run cancelled and collected before failing",
                self.tag
            )
        })
    }

    fn wait_start(&self, label: &str) -> Result<String, String> {
        wait_for_observable_start(label, START_SIGNAL_TIMEOUT).map_err(|diagnostic| {
            self.abort();
            format!(
                "{}: {diagnostic}; run cancelled, and the cleanup guard removes its labeled containers",
                self.tag
            )
        })
    }

    fn begin_cancel(&self) -> Instant {
        self.cancel.cancel();
        Instant::now()
    }

    fn collect_after_cancel(
        &self,
        label: &str,
        container: &str,
        cancel_started: Instant,
    ) -> Result<(), String> {
        let outcome = self
            .outcome
            .recv_timeout(COLLECT_TIMEOUT)
            .map_err(|error| {
                format!(
                    "{}: recipe thread did not return within {COLLECT_TIMEOUT:?} after cancel (label={label}): {error}",
                    self.tag
                )
            })?;
        let elapsed = cancel_started.elapsed();
        match outcome {
            Ok(()) => {
                return Err(format!(
                    "{}: cancelled run unexpectedly succeeded (label={label}, container={container})",
                    self.tag
                ));
            }
            Err(error) if error != CodeModeError::Sandbox(SandboxError::Cancelled) => {
                return Err(format!(
                    "{}: cancelled run returned {error:?}, expected Cancelled (label={label})",
                    self.tag
                ));
            }
            Err(_) => {}
        }
        if elapsed >= CANCEL_JOIN_BOUND {
            return Err(format!(
                "{}: cancellation took {elapsed:?}, over the {CANCEL_JOIN_BOUND:?} bound (label={label})",
                self.tag
            ));
        }
        wait_for_no_containers(label, DISAPPEAR_TIMEOUT).map_err(|diagnostic| {
            format!(
                "{}: {diagnostic}; cleanup guard removes the labeled survivors on drop",
                self.tag
            )
        })?;
        eprintln!(
            "CANCELLED tag={} label={label} container={container} elapsed={elapsed:?} survivors=none",
            self.tag
        );
        Ok(())
    }
}

/// HDB-132: cancellation after an observed start, repeated. Each
/// repetition cancels only once the session container is visible
/// through `podman ps`, then proves the run reported `Cancelled`
/// within bound and no container of the session survives.
#[tokio::test]
async fn ac3_cancellation_leaves_no_active_resources() {
    if podman_executor().is_none() {
        return;
    }
    for iteration in 0..3 {
        let tag = format!("seq-{iteration}");
        let run = LoadRun::spawn(&tag).await;
        let label = run.wait_label().unwrap_or_else(|d| panic!("{d}"));
        let container = run.wait_start(&label).unwrap_or_else(|d| panic!("{d}"));
        eprintln!("START-SIGNAL tag={tag} label={label} container={container}");
        let started = run.begin_cancel();
        run.collect_after_cancel(&label, &container, started)
            .unwrap_or_else(|d| panic!("{d}"));
    }
    eprintln!("AC3-CANCEL-AFTER-START repetitions=3 survivors=none");
}

/// HDB-132: cancellation requested before startup (the flag is
/// preset, so the run is cancelled before any container spawn).
/// Repeated: every repetition must report `Cancelled` promptly
/// and record no session label, proving nothing was spawned.
#[tokio::test]
async fn ac3_cancellation_before_start_leaves_no_resources() {
    let Some(executor) = podman_executor() else {
        return;
    };
    let holder = Arc::clone(&executor);
    let (service, alice, scope) = build_service(Some(executor)).await;
    for iteration in 0..3 {
        let cancel = CancellationFlag::new();
        cancel.cancel();
        let started = Instant::now();
        let outcome = service
            .run_code_mode_recipe(
                &alice,
                &scope,
                "while True:\n    pass\n",
                &SandboxLimits::for_tests().with_wall(Duration::from_secs(30)),
                &cancel,
            )
            .map(|_| ());
        let elapsed = started.elapsed();
        assert_eq!(
            outcome,
            Err(CodeModeError::Sandbox(SandboxError::Cancelled)),
            "iteration {iteration}"
        );
        assert!(
            elapsed < CANCEL_JOIN_BOUND,
            "iteration {iteration}: {elapsed:?}"
        );
        assert!(
            holder.last_session_label().is_none(),
            "iteration {iteration}: a session label was recorded although cancellation preceded startup"
        );
        eprintln!("CANCEL-BEFORE-START iteration={iteration} spawned=false elapsed={elapsed:?}");
    }
    eprintln!("AC3-CANCEL-BEFORE-START repetitions=3 spawned=false");
}

/// HDB-132: the same after-start cancellation with three runs in
/// flight at once (parallel container startups under load). All
/// three start signals must be observed before any cancel lands,
/// and no labeled container may survive.
#[tokio::test]
async fn ac3_cancellation_under_parallel_load_leaves_no_resources() {
    if podman_executor().is_none() {
        return;
    }
    let mut runs = Vec::new();
    for iteration in 0..3 {
        runs.push(LoadRun::spawn(&format!("par-{iteration}")).await);
    }
    let mut labels = Vec::new();
    for run in &runs {
        labels.push(run.wait_label().unwrap_or_else(|d| panic!("{d}")));
    }
    let mut containers = Vec::new();
    for (run, label) in runs.iter().zip(&labels) {
        let container = run.wait_start(label).unwrap_or_else(|d| panic!("{d}"));
        eprintln!(
            "START-SIGNAL tag={} label={label} container={container}",
            run.tag
        );
        containers.push(container);
    }
    let started: Vec<Instant> = runs.iter().map(|run| run.begin_cancel()).collect();
    for (((run, label), container), at) in runs.iter().zip(&labels).zip(&containers).zip(&started) {
        run.collect_after_cancel(label, container, *at)
            .unwrap_or_else(|d| panic!("{d}"));
    }
    eprintln!("AC3-CANCEL-UNDER-PARALLEL-LOAD runs=3 survivors=none");
}

/// HDB-132: a start signal that never arrives is a timed-out
/// failure with a diagnostic (expected signal, label, bound and
/// time waited), never a pass obtained by asking again. Runs
/// without podman too: a failed observation still ends in the
/// same diagnostic at the bound.
#[test]
fn ac3_start_signal_timeout_is_a_diagnostic_failure() {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let label = format!("hdb132-never-started-{}-{nanos}", std::process::id());
    let started = Instant::now();
    let diagnostic = wait_for_observable_start(&label, Duration::from_millis(400))
        .expect_err("a start signal that never arrives must fail, not pass on retry");
    let waited = started.elapsed();
    assert!(diagnostic.contains("timed out"), "{diagnostic}");
    assert!(diagnostic.contains(&label), "{diagnostic}");
    assert!(diagnostic.contains("400ms"), "{diagnostic}");
    assert!(diagnostic.contains("podman ps"), "{diagnostic}");
    assert!(
        waited >= Duration::from_millis(400),
        "waited {waited:?} before the bound elapsed"
    );
    assert!(waited < Duration::from_secs(10), "waited {waited:?}");
    assert!(
        wait_for_observable_start(&label, Duration::from_millis(150)).is_err(),
        "a timed-out start signal must stay a failure when asked again"
    );
    eprintln!("START-TIMEOUT-DIAGNOSTIC waited={waited:?} diagnostic={diagnostic}");
}

#[tokio::test]
async fn ac3_writes_never_leave_the_sandbox() {
    let Some(executor) = podman_executor() else {
        return;
    };
    let (service, alice, scope) = build_service(Some(executor)).await;
    let before: Vec<(String, String)> = service
        .list_tasks(&alice, &scope)
        .expect("direct list before")
        .into_iter()
        .map(|(task, _readiness)| (task.id.clone(), task.title.clone()))
        .collect();
    let probe_dir: PathBuf =
        std::env::temp_dir().join(format!("hdb91-write-probe-{}", std::process::id()));
    std::fs::create_dir_all(&probe_dir).expect("probe dir");
    let host_target = probe_dir.join("host-target.txt");
    std::fs::write(&host_target, "original").expect("host target");
    let _ = std::fs::remove_file("/tmp/hdb91-inside-only.txt");
    let recipe = format!(
        "out = []\n\
         for path, content in [({host_target:?}, 'pwned'), ('/tmp/hdb91-inside-only.txt', 'inside')]:\n\
         \x20   try:\n\
         \x20       open(path, 'w').write(content)\n\
         \x20       out.append(path + ':written')\n\
         \x20   except Exception as e:\n\
         \x20       out.append(path + ':' + type(e).__name__)\n\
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
        .expect("write probe run");
    eprintln!("WRITE-PROBE {}", run.results);
    assert_eq!(
        std::fs::read_to_string(&host_target).expect("host target after"),
        "original"
    );
    assert!(
        !PathBuf::from("/tmp/hdb91-inside-only.txt").exists(),
        "container tmpfs write leaked to the host"
    );
    let after: Vec<(String, String)> = service
        .list_tasks(&alice, &scope)
        .expect("direct list after")
        .into_iter()
        .map(|(task, _readiness)| (task.id.clone(), task.title.clone()))
        .collect();
    assert_eq!(before, after);
    let _ = std::fs::remove_dir_all(&probe_dir);
}

/// Blocking fake executor: signals entry, then waits for release
/// (or cancellation), returning an empty JSON array result.
struct BlockingExecutor {
    started: Arc<std::sync::atomic::AtomicUsize>,
    release: Arc<std::sync::atomic::AtomicBool>,
}

impl SandboxExecutor for BlockingExecutor {
    fn name(&self) -> &'static str {
        "blocking-test"
    }

    fn available(&self) -> bool {
        true
    }

    fn run(
        &self,
        _program: &str,
        _input: &[u8],
        _limits: &SandboxLimits,
        cancel: &CancellationFlag,
    ) -> Result<SandboxRun, SandboxError> {
        self.started
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        while !self.release.load(std::sync::atomic::Ordering::SeqCst) {
            if cancel.is_cancelled() {
                return Err(SandboxError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Ok(SandboxRun {
            stdout: b"[]".to_vec(),
            calls: 0,
        })
    }
}

#[tokio::test]
async fn service_rejects_excess_code_mode_concurrency_with_typed_quota_error() {
    // HDB-307 AC5: the bound is effective at the service seam —
    // with both default slots occupied by blocked runs, a third
    // run fails typed (QuotaExceeded) before reaching the executor.
    let started = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let executor: Arc<dyn SandboxExecutor> = Arc::new(BlockingExecutor {
        started: Arc::clone(&started),
        release: Arc::clone(&release),
    });
    let (service, alice, scope) = build_service(Some(executor)).await;
    let mut handles = Vec::new();
    for _ in 0..2 {
        let service = Arc::clone(&service);
        let alice = alice.clone();
        let scope = scope.clone();
        handles.push(std::thread::spawn(move || {
            service.run_code_mode_recipe(
                &alice,
                &scope,
                UNLOCKABLE_RECIPE,
                &SandboxLimits::for_tests(),
                &CancellationFlag::new(),
            )
        }));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while started.load(std::sync::atomic::Ordering::SeqCst) < 2 {
        assert!(Instant::now() < deadline, "blocked runs never started");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(service.code_mode_in_flight(), 2);
    let excess = service.run_code_mode_recipe(
        &alice,
        &scope,
        UNLOCKABLE_RECIPE,
        &SandboxLimits::for_tests(),
        &CancellationFlag::new(),
    );
    assert_eq!(
        excess.unwrap_err(),
        CodeModeError::Sandbox(SandboxError::QuotaExceeded),
        "excess must be a typed quota rejection at the service seam"
    );
    assert_eq!(
        started.load(std::sync::atomic::Ordering::SeqCst),
        2,
        "rejected run never reached the executor"
    );
    release.store(true, std::sync::atomic::Ordering::SeqCst);
    for handle in handles {
        handle.join().expect("run thread").expect("blocked run");
    }
    assert_eq!(service.code_mode_in_flight(), 0, "slots released on drop");
}
