//! HDB-91 (DIST-API3) Code Mode journey: a read recipe over
//! authorized hosted queries returns five results equivalent to the
//! direct query, with measured calls/bytes/context cost; the
//! sandbox sees no host credentials, checkout or network and runs
//! under hard limits; a missing executor reports unavailability and
//! never falls back to in-process execution; cancellation leaves no
//! container behind; writes never happen inside the sandbox.
//!
//! Podman-backed cases print an explicit NOT_RUN line and return
//! when no local executor exists, instead of pretending coverage.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::audit::InMemoryAuditSink;
use hodei_boards::code_mode::{
    public_task_value, CodeModeError, PodmanExecutor, SandboxError, SandboxExecutor, SandboxLimits,
    UnavailableExecutor, UNLOCKABLE_RECIPE,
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

#[tokio::test]
async fn ac3_cancellation_leaves_no_active_resources() {
    let Some(executor) = podman_executor() else {
        return;
    };
    let label_holder = Arc::clone(&executor);
    let (service, alice, scope) = build_service(Some(executor)).await;
    let cancel = CancellationFlag::new();
    let thread_cancel = cancel.clone();
    let handle = std::thread::spawn(move || {
        service.run_code_mode_recipe(
            &alice,
            &scope,
            "while True:\n    pass\n",
            &SandboxLimits::for_tests().with_wall(Duration::from_secs(30)),
            &thread_cancel,
        )
    });
    std::thread::sleep(Duration::from_millis(500));
    let label = label_holder
        .last_session_label()
        .expect("session label recorded before cancel");
    let started = std::time::Instant::now();
    cancel.cancel();
    let joined = handle.join().expect("recipe thread");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        joined.unwrap_err(),
        CodeModeError::Sandbox(SandboxError::Cancelled)
    );
    // The killed container must be reaped (with --rm it disappears).
    let mut remaining = labeled_containers(&label);
    for _ in 0..50 {
        if remaining.is_empty() {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
        remaining = labeled_containers(&label);
    }
    assert!(remaining.is_empty(), "leftover containers: {remaining}");
    eprintln!("CANCELLED label={label} elapsed={:?}", started.elapsed());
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
