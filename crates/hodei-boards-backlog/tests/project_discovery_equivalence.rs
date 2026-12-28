//! HDB-162 (S18) characterization: three recorridos across project
//! discovery and checkout association yield the same answers when
//! repeated, through the public `project` API only.
//!
//! 1. Subdirectory: nested projects are collected nearest first, an
//!    exact candidate root selects itself, and a directory below both
//!    projects refuses the open as ambiguous.
//! 2. Fork: a `.board` declaring `org/mono` applies only when a Git
//!    remote matches that identity; a fork remote rejects the
//!    association (fail closed) and resolution falls back to a local
//!    Git scope, while the matching remote applies the board scope.
//! 3. Detached HEAD: the captured checkout identity changes only in
//!    its HEAD attachment, and a pin taken while attached refuses
//!    revalidation (`CheckoutChanged`) once HEAD detaches.
//!
//! This file pins the behavior before `project.rs` is split into the
//! private `discovery`, `config_location`, `association` and
//! `checkout` modules; the refactor must keep every assertion here
//! green unchanged.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::project::{
    checkout_identity_at, explain_project_resolution_with_dirs, find_project_candidates,
    find_project_root, resolve_project_root_for_open, AssociationOrigin, ProjectContext,
    ProjectError,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(tag: &str) -> PathBuf {
    std::env::remove_var("HODEI_BOARDS_ASSOCIATION_FILE");
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "hb-hdb162-{tag}-{}-{nanos}-{unique}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn git(cwd: &Path, args: &[&str]) {
    let mut command = Command::new("git");
    command.args(args).current_dir(cwd);
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_NAMESPACE",
    ] {
        command.env_remove(var);
    }
    let output = command.output().expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn make_project(root: &Path, project_name: &str) {
    fs::create_dir_all(root.join("backlog/tasks")).expect("tasks dir");
    fs::write(
        root.join("backlog/config.yml"),
        format!(
            "project_name: \"{project_name}\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nfilesystem_only: false\nauto_commit: false\nremote_operations: false\ncheck_active_branches: false\n"
        ),
    )
    .expect("config");
}

fn make_committed_repo(root: &Path, project_name: &str) {
    make_project(root, project_name);
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.email", "t@example.invalid"]);
    git(root, &["config", "user.name", "Tester"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "--no-verify", "-m", "chore: seed"]);
}

#[test]
fn subdirectory_candidates_repeat_and_exact_root_selects() {
    let base = scratch("subdir");
    let outer = base.clone();
    let inner = base.join("pkg/inner");
    let deep = inner.join("deep");
    for root in [&outer, &inner] {
        make_project(root, "P");
    }
    fs::create_dir_all(&deep).expect("deep dir");

    let candidates = find_project_candidates(&deep);
    assert_eq!(candidates, vec![inner.clone(), outer.clone()]);
    assert_eq!(
        find_project_candidates(&deep),
        candidates,
        "repeating the recorrido reproduces the same candidates"
    );
    assert_eq!(find_project_root(&deep), Some(inner.clone()));
    assert_eq!(
        resolve_project_root_for_open(&inner),
        Ok(inner.clone()),
        "the exact root is an explicit selection"
    );
    assert_eq!(resolve_project_root_for_open(&outer), Ok(outer.clone()));

    let refused = resolve_project_root_for_open(&deep)
        .expect_err("two candidates from a subdir must not be guessed");
    assert_eq!(
        refused,
        ProjectError::AmbiguousCandidates {
            candidates: vec![inner.display().to_string(), outer.display().to_string(),],
        }
    );

    let explanation = explain_project_resolution_with_dirs(&deep, None).expect("explain");
    assert!(explanation.ambiguous);
    assert_eq!(explanation.selected_root, None);
    assert_eq!(explanation.candidates.len(), 2);
    assert_eq!(explanation.candidates[0].root, inner.display().to_string());
    assert_eq!(explanation.candidates[1].root, outer.display().to_string());
    assert!(explanation
        .candidates
        .iter()
        .all(|candidate| !candidate.selected));
    assert_eq!(
        explain_project_resolution_with_dirs(&deep, None).expect("explain again"),
        explanation,
        "repeating the recorrido reproduces the same explanation"
    );
    let _ = fs::remove_dir_all(&base);
}

#[test]
fn fork_declared_repository_rejected_and_matching_remote_applies() {
    let root = scratch("fork");
    make_committed_repo(&root, "Fork Project");
    fs::write(
        root.join(".board"),
        "version = 1\n[board]\ninstance = \"hodei.example\"\ntenant = \"acme\"\nproject = \"boards\"\n[repository]\nname = \"org/mono\"\n",
    )
    .expect(".board");
    git(
        &root,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/fork/mono.git",
        ],
    );

    let rejected = explain_project_resolution_with_dirs(&root, None).expect("explain fork");
    assert_eq!(rejected.candidates.len(), 1);
    assert!(!rejected.ambiguous);
    let candidate = &rejected.candidates[0];
    assert!(candidate.selected);
    assert!(candidate.association_rejected);
    assert_eq!(
        candidate.repository.declared_repository.as_deref(),
        Some("org/mono")
    );
    assert_eq!(candidate.repository.repository_matches, Some(false));
    assert!(
        candidate
            .rejection_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("matches no configured remote")),
        "fork rejection must name the reason: {:?}",
        candidate.rejection_reason
    );
    assert_eq!(candidate.origin, AssociationOrigin::GitLocal);
    assert_eq!(candidate.instance, "local");
    assert_eq!(candidate.tenant, "local");
    assert_eq!(candidate.project, "Fork-Project");
    assert_eq!(
        explain_project_resolution_with_dirs(&root, None).expect("explain fork again"),
        rejected,
        "repeating the recorrido reproduces the same rejection"
    );

    git(
        &root,
        &[
            "remote",
            "set-url",
            "origin",
            "https://example.invalid/org/mono.git",
        ],
    );
    let applied = explain_project_resolution_with_dirs(&root, None).expect("explain matching");
    let candidate = &applied.candidates[0];
    assert!(!candidate.association_rejected);
    assert_eq!(candidate.repository.repository_matches, Some(true));
    assert_eq!(candidate.origin, AssociationOrigin::BoardFile);
    assert_eq!(candidate.instance, "hodei.example");
    assert_eq!(candidate.tenant, "acme");
    assert_eq!(candidate.project, "boards");
    assert_eq!(
        candidate.association_path.as_deref(),
        Some(root.join(".board").display().to_string().as_str())
    );
    assert_eq!(
        explain_project_resolution_with_dirs(&root, None).expect("explain matching again"),
        applied,
        "repeating the recorrido reproduces the same application"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn detached_head_changes_the_captured_checkout_identity() {
    let root = scratch("detached");
    make_committed_repo(&root, "Detached Project");

    let attached = checkout_identity_at(&root).expect("attached identity");
    assert!(!attached.detached);
    assert_eq!(attached.branch.as_deref(), Some("main"));
    assert_eq!(attached.head_ref.as_deref(), Some("refs/heads/main"));
    assert!(attached.worktree_root.is_some());
    assert!(attached.git_dir.is_some());
    assert!(attached.common_dir.is_some());

    let context = ProjectContext::open(&root).expect("open pinned project");
    assert_eq!(context.checkout, Some(attached.clone()));
    context
        .ensure_checkout_unchanged()
        .expect("attached pin revalidates while HEAD stays attached");

    git(&root, &["checkout", "-q", "--detach", "HEAD"]);
    let detached = checkout_identity_at(&root).expect("detached identity");
    assert!(detached.detached);
    assert_eq!(detached.head_ref, None);
    assert_eq!(detached.branch, None);
    assert_eq!(detached.worktree_root, attached.worktree_root);
    assert_eq!(detached.git_dir, attached.git_dir);
    assert_eq!(detached.common_dir, attached.common_dir);
    assert_eq!(
        checkout_identity_at(&root),
        Some(detached.clone()),
        "repeating the recorrido reproduces the same detached identity"
    );

    let refused = attached
        .ensure_current_at(&root)
        .expect_err("an attached pin must refuse a detached HEAD");
    assert!(matches!(refused, ProjectError::CheckoutChanged { .. }));
    let refused = context
        .ensure_checkout_unchanged()
        .expect_err("a pinned session must refuse a detached HEAD");
    assert!(matches!(refused, ProjectError::CheckoutChanged { .. }));
    detached
        .ensure_current_at(&root)
        .expect("a detached pin revalidates while HEAD stays detached");
    let _ = fs::remove_dir_all(&root);
}
