//! HDB-180 (S38) characterization of the claims surface through the
//! public API only: two linked worktrees of one clone reserve over
//! the same shared Git directory (so they exclude each other, and
//! lease expiry frees the scope for a successor), a different
//! backlog location in the same clone reserves independently, and
//! the eligibility explanation counts hidden dependencies without
//! ever naming them. This file pins, before `claims.rs` is split
//! into private submodules (file store, locking, eligibility and
//! presentation), the reservation journey, generations, fencing and
//! explanation outcomes; the refactor must keep every assertion
//! here green unchanged.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::claims::{
    claim_scope_visibility_for_project, eligibility_json, explain_eligibility,
    render_eligibility_plain, AuthorizationVerdict, ClaimLookup, ClaimStoreError, EligibilityInput,
    FileClaimStore, CLAIM_SCOPE_SHARED_CLONE,
};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::project::{CheckoutIdentity, ConfigLocation, ProjectContext};
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{
    ClaimError as CoreClaimError, ClaimRequest, ClaimToken, VerifiedPrincipal, PRINCIPAL_LOCAL,
    PROVIDER_COMPATIBLE_FILE,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn run_git(directory: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(directory)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn local(subject: &str) -> VerifiedPrincipal {
    VerifiedPrincipal {
        subject: subject.to_string(),
        kind: PRINCIPAL_LOCAL.to_string(),
        account: None,
    }
}

fn claim_request(subject: &str, now: i64) -> ClaimRequest {
    ClaimRequest {
        scope: "TASK-1".to_string(),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        principal: local(subject),
        lease_ttl_secs: 60,
        now_unix: now,
        observed_revision: None,
        delegation: None,
        delegator_may: false,
    }
}

fn task(id: &str, status: &str, dependencies: &[&str]) -> Task {
    Task {
        id: id.to_string(),
        title: format!("Title {id}"),
        status: status.to_string(),
        dependencies: dependencies.iter().map(|value| value.to_string()).collect(),
        ..Task::default()
    }
}

fn config() -> BacklogConfig {
    BacklogConfig {
        statuses: vec!["To Do".to_string(), "Done".to_string()],
        task_prefix: Some("TASK".to_string()),
        ..BacklogConfig::default()
    }
}

/// One clone with a linked sibling worktree, each carrying its own
/// project context pinned to its checkout over the shared common
/// Git directory.
fn clone_with_sibling(tag: &str) -> (PathBuf, ProjectContext, ProjectContext) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-claims-journey-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    let main = root.join("main");
    let sibling = root.join("sibling");
    fs::create_dir_all(&main).expect("create main worktree");
    run_git(&main, &["init", "-q", "-b", "main"]);
    run_git(&main, &["config", "user.email", "journey@example.invalid"]);
    run_git(&main, &["config", "user.name", "Claims Journey"]);
    fs::write(main.join("README.md"), "seed\n").expect("seed readme");
    run_git(&main, &["add", "README.md"]);
    run_git(&main, &["commit", "-q", "-m", "test(journey): seed"]);
    run_git(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "sibling-branch",
            sibling.to_str().expect("sibling path"),
            "HEAD",
        ],
    );
    let project_at = |worktree: &Path| ProjectContext {
        root: worktree.to_path_buf(),
        backlog_dir_name: "backlog".to_string(),
        backlog_path: worktree.join("backlog"),
        config_path: worktree.join("backlog/config.yml"),
        config_source: ConfigLocation::Folder,
        config: config(),
        config_written: false,
        checkout: CheckoutIdentity::capture_at(worktree),
    };
    let project_main = project_at(&main);
    let project_sibling = project_at(&sibling);
    assert!(
        project_main.checkout.is_some() && project_sibling.checkout.is_some(),
        "both worktrees pin a Git checkout identity"
    );
    assert_eq!(
        project_main
            .checkout
            .as_ref()
            .expect("main checkout")
            .common_dir,
        project_sibling
            .checkout
            .as_ref()
            .expect("sibling checkout")
            .common_dir,
        "linked worktrees share the common Git directory"
    );
    (root, project_main, project_sibling)
}

#[test]
fn sibling_worktrees_exclude_each_other_and_expiry_frees_the_scope() {
    let (root, project_main, project_sibling) = clone_with_sibling("shared");
    let main_store = FileClaimStore::for_project(&project_main);
    let sibling_store = FileClaimStore::for_project(&project_sibling);
    assert_eq!(main_store.scope_visibility(), CLAIM_SCOPE_SHARED_CLONE);
    assert_eq!(sibling_store.scope_visibility(), CLAIM_SCOPE_SHARED_CLONE);
    assert_eq!(
        claim_scope_visibility_for_project(&project_main),
        CLAIM_SCOPE_SHARED_CLONE
    );

    // Alice reserves TASK-1 from the main worktree.
    let first = main_store
        .claim(claim_request("alice", 100))
        .expect("alice claims from main");
    assert_eq!(first.generation, 1);
    assert_eq!(first.lease_expires_at_unix, 160);
    let alice_token: ClaimToken = first.token().expect("alice token");

    // The sibling sees the same reservation over the shared directory.
    let seen = sibling_store
        .current("TASK-1")
        .expect("read shared record")
        .expect("shared record exists");
    assert_eq!(seen.generation, 1);
    assert_eq!(seen.holder_subject.as_deref(), Some("alice"));

    // Bob contends in the sibling while the lease is live.
    let error = sibling_store
        .claim(claim_request("bob", 110))
        .expect_err("bob contends with the live lease in the sibling");
    assert!(
        matches!(
            error,
            ClaimStoreError::Claim(CoreClaimError::Contended { .. })
        ),
        "{error:?}"
    );

    // After expiry the sibling succeeds and fences the old holder.
    let second = sibling_store
        .claim(claim_request("bob", 1_000))
        .expect("bob succeeds in the sibling after expiry");
    assert_eq!(second.generation, 2);
    let seen = main_store
        .current("TASK-1")
        .expect("read successor")
        .expect("record exists");
    assert_eq!(seen.generation, 2);
    assert_eq!(seen.holder_subject.as_deref(), Some("bob"));
    let error = main_store
        .renew(&alice_token, 60, 1_010)
        .expect_err("stale holder token is fenced across worktrees");
    assert!(
        matches!(
            error,
            ClaimStoreError::Claim(CoreClaimError::StaleGeneration { .. })
        ),
        "{error:?}"
    );

    // A different backlog location in the same clone is a different
    // source: the same human task ID reserves independently there.
    let other_project = ProjectContext {
        backlog_path: project_main.root.join("other-backlog"),
        ..project_main.clone()
    };
    let other_store = FileClaimStore::for_project(&other_project);
    let independent = other_store
        .claim(claim_request("carol", 110))
        .expect("carol claims the same scope in the other source");
    assert_eq!(independent.generation, 1);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn explanation_counts_hidden_dependencies_and_tracks_lease_expiry() {
    let (root, project_main, _project_sibling) = clone_with_sibling("explain");
    let store = FileClaimStore::for_project(&project_main);
    let record = store
        .claim(claim_request("alice", 100))
        .expect("alice claims");
    let held = store.current("TASK-1").expect("read record").expect("held");
    assert_eq!(held.generation, record.generation);

    let cfg = config();
    let visible = vec![task("TASK-1", "To Do", &[])];
    let live = explain_eligibility(EligibilityInput {
        task: &visible[0],
        visible_tasks: &visible,
        config: &cfg,
        claim: ClaimLookup::Known(Some(held.clone())),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        claim_scope_visibility: CLAIM_SCOPE_SHARED_CLONE.to_string(),
        authorization: AuthorizationVerdict::Allowed,
        requesting_principal: Some(local("bob")),
        now_unix: 110,
        current_revision: None,
        expose_holder: true,
    });
    assert!(live.is_ready, "baseline readiness holds: {live:?}");
    assert!(
        !live.eligible,
        "a live foreign holder is not free: {live:?}"
    );
    assert_eq!(live.claim_state, "held-by-other");
    assert_eq!(live.claim_holder_subject.as_deref(), Some("alice"));

    // Once the lease expires the explanation reports the scope
    // claimable again without any new write.
    let expired = explain_eligibility(EligibilityInput {
        task: &visible[0],
        visible_tasks: &visible,
        config: &cfg,
        claim: ClaimLookup::Known(Some(held)),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        claim_scope_visibility: CLAIM_SCOPE_SHARED_CLONE.to_string(),
        authorization: AuthorizationVerdict::Allowed,
        requesting_principal: Some(local("bob")),
        now_unix: 1_000,
        current_revision: None,
        expose_holder: true,
    });
    assert_eq!(expired.claim_state, "expired");
    assert!(
        expired.eligible,
        "expired lease frees the scope: {expired:?}"
    );
    assert!(expired
        .reasons
        .iter()
        .any(|reason| reason == "lease-expired"));

    // Hidden or missing dependencies are counted, never named, in
    // the report, its JSON form and its plain rendering.
    let blocked = vec![task("TASK-1", "To Do", &["TASK-9-secret", "TASK-2"])];
    let report = explain_eligibility(EligibilityInput {
        task: &blocked[0],
        visible_tasks: &blocked,
        config: &cfg,
        claim: ClaimLookup::Known(None),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        claim_scope_visibility: CLAIM_SCOPE_SHARED_CLONE.to_string(),
        authorization: AuthorizationVerdict::Allowed,
        requesting_principal: None,
        now_unix: 100,
        current_revision: None,
        expose_holder: true,
    });
    assert_eq!(report.hidden_or_missing_dependencies, 2);
    assert!(report.visible_blocking_dependencies.is_empty());
    assert!(!report.is_ready && !report.eligible);
    assert!(report
        .reasons
        .iter()
        .any(|reason| reason == "hidden-or-missing-dependencies"));
    let rendered = format!(
        "{report:?}{}{}",
        eligibility_json(&report),
        render_eligibility_plain(&report)
    );
    assert!(!rendered.contains("TASK-9-secret"), "{rendered}");
    assert!(!rendered.contains("TASK-2"), "{rendered}");
    assert!(!report.resume_condition.contains("TASK-9-secret"));
    assert!(!report.resume_condition.contains("TASK-2"));

    let _ = fs::remove_dir_all(&root);
}
