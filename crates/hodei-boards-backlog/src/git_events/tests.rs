use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use hodei_boards_core::{requested_push_publication, PushPublication, PushRefRequest, RewritePair};

use crate::git_hooks::HookCheckoutCapture;

use super::capture::{resolve_task_binding, ManifestBinding};
use super::parse::parse_event_line;
use super::push::{
    build_requested_push_from_event, locator_is_credential_free, merge_requested_push,
    remote_locator_digest, remote_parts,
};
use super::reconcile::{build_link_from_event, link_id, task_hint_from_subject};
use super::{
    load_git_push_registry, load_git_registry, reconcile_git_events, rewrite_pairs_from_links,
    verify_git_pushes, GitLink, GitLinkKind, GitLinkSource,
};

fn binding(task: &str, root: &str, branch: &str) -> ManifestBinding {
    ManifestBinding {
        task_id: task.to_string(),
        worktree: PathBuf::from(root),
        source_common_dir: PathBuf::from("/clone/.git"),
        branch: branch.to_string(),
        removed: false,
    }
}

fn capture(branch: &str, root: &str) -> HookCheckoutCapture {
    HookCheckoutCapture {
        branch: branch.to_string(),
        worktree_root: root.to_string(),
        git_dir: format!("{root}/.git"),
        common_dir: "/clone/.git".to_string(),
        detached: false,
    }
}

#[test]
fn parses_v2_event_with_captured_checkout() {
    let line = "v2\tpost-checkout\tabc123\targs=aaa bbb 1\thead=bbb\tstdin=\tbranch=feature/task-1\troot=/wt\tgitdir=/clone/.git/worktrees/wt\tcommon=/clone/.git\tdetached=0";
    let event = parse_event_line(line).expect("parse v2");
    assert_eq!(event.hook, "post-checkout");
    assert_eq!(event.head.as_deref(), Some("bbb"));
    assert_eq!(event.args, vec!["aaa", "bbb", "1"]);
    let capture = event.capture.expect("capture");
    assert_eq!(capture.branch, "feature/task-1");
    assert_eq!(capture.worktree_root, "/wt");
    assert!(!capture.detached);
}

#[test]
fn parses_legacy_v1_event_without_capture() {
    let line = "v1\tpost-commit\tdeadbeef\targs=\thead=0123abc\tstdin=";
    let event = parse_event_line(line).expect("parse v1");
    assert!(event.capture.is_none());
    assert_eq!(event.head.as_deref(), Some("0123abc"));
}

#[test]
fn parses_v3_event_with_occurrence_identity() {
    let line = "v3\tpre-push\tevt-42\tkey-9\targs=origin url\thead=abc\tstdin=refs/heads/main abc refs/heads/main 000;\tbranch=main\troot=/wt\tgitdir=/clone/.git\tcommon=/clone/.git\tdetached=0";
    let event = parse_event_line(line).expect("parse v3");
    assert_eq!(event.hook, "pre-push");
    assert_eq!(event.event_id.as_deref(), Some("evt-42"));
    assert_eq!(event.digest, "key-9", "semantic key stays the digest");
    assert_eq!(event.capture.expect("capture").branch, "main");
    assert!(parse_event_line("v3\tpre-push\t\tkey\targs=").is_err());
}

/// Versioned fixtures for the same post-checkout occurrence
/// (HDB-107): the v2 line carries full arguments, the v4 line
/// carries only the fields the reader needs.
const V2_CHECKOUT_FIXTURE: &str = "v2\tpost-checkout\tabc123\targs=prev000 new111 1\thead=new111\tstdin=\tbranch=feature/task-1\troot=/wt-task\tgitdir=/clone/.git/worktrees/wt\tcommon=/clone/.git\tdetached=0";
const V4_CHECKOUT_FIXTURE: &str = "v4\tpost-checkout\tevt-42\tabc123\thead=new111\tnewHead=new111\tfileOnly=0\tbranch=feature/task-1\troot=/wt-task\tgitdir=/clone/.git/worktrees/wt\tcommon=/clone/.git\tdetached=0";

#[test]
fn v2_and_v4_fixtures_resolve_the_same_destination() {
    let bindings = vec![binding("TASK-1", "/wt-task", "feature/task-1")];
    let fallback = Path::new("/wt-task");
    let v2 = parse_event_line(V2_CHECKOUT_FIXTURE).expect("parse v2 fixture");
    let v4 = parse_event_line(V4_CHECKOUT_FIXTURE).expect("parse v4 fixture");
    let (link_v2, _) = build_link_from_event(&v2, &bindings, fallback);
    let (link_v4, _) = build_link_from_event(&v4, &bindings, fallback);
    let link_v2 = link_v2.expect("v2 link");
    let link_v4 = link_v4.expect("v4 link");
    assert_eq!(link_v2.task_id.as_deref(), Some("TASK-1"));
    assert_eq!(link_v4.task_id, link_v2.task_id, "same bound task");
    assert_eq!(link_v4.commit, link_v2.commit, "same commit");
    assert_eq!(link_v4.file_only, link_v2.file_only, "same file-only flag");
    assert_eq!(
        link_v4.checkout.worktree_root, link_v2.checkout.worktree_root,
        "same captured worktree"
    );
    assert_eq!(
        link_v4.checkout.common_dir, link_v2.checkout.common_dir,
        "same captured clone"
    );
    assert_eq!(link_v4.checkout.branch, link_v2.checkout.branch);
}

#[test]
fn v4_pre_push_fixture_builds_attempt_without_persisted_locator() {
    let url = "https://user:s3cr3tpass@host.invalid/private/repo.git";
    let digest = remote_locator_digest(url);
    let line = format!(
        "v4\tpre-push\tevt-7\tkey-7\thead=abc\tremoteName=origin\tlocatorDigest={digest}\trefs=refs/heads/main abc refs/heads/main 000;\tbranch=main\troot=/wt\tgitdir=/clone/.git\tcommon=/clone/.git\tdetached=0"
    );
    let event = parse_event_line(&line).expect("parse v4 pre-push");
    let (attempt, _) = build_requested_push_from_event(&event, &[]);
    let attempt = attempt.expect("push attempt");
    assert_eq!(attempt.remote_name.as_deref(), Some("origin"));
    assert_eq!(attempt.remote_locator, None, "full address never persists");
    assert_eq!(attempt.remote_locator_digest, digest);
    assert_eq!(
        attempt.refs[0].remote_ref, "refs/heads/main",
        "refs survive minimization"
    );
    assert!(
        parse_event_line(
            "v4\tpre-push\tevt-7\tkey-7\thead=abc\tremoteName=origin\trefs=refs/heads/main abc refs/heads/main 000;\tbranch=main\troot=/wt\tgitdir=/clone/.git\tcommon=/clone/.git\tdetached=0"
        )
        .is_err(),
        "a v4 pre-push without its locator digest is diagnosed, never guessed"
    );
}

#[test]
fn unknown_event_version_is_diagnosed() {
    let error = parse_event_line("v5\tpost-commit\tevt-1\tkey-1\thead=abc").expect_err("v5");
    assert!(
        error.contains("unknown event version"),
        "diagnostic must name the unknown format: {error}"
    );
}

#[test]
fn malformed_event_lines_are_rejected() {
    assert!(parse_event_line("v9\tpost-commit\tx").is_err());
    assert!(parse_event_line("v1\t\t").is_err());
    assert!(parse_event_line("v1\tpost-commit\tx\tno-equals").is_err());
}

#[test]
fn exact_manifest_match_binds_and_branch_only_suggests() {
    let bindings = vec![
        binding("TASK-1", "/wt-task", "feature/task-1"),
        binding("TASK-2", "/wt-other", "feature/task-2"),
    ];
    let exact = resolve_task_binding(&capture("feature/task-1", "/wt-task"), &bindings);
    assert_eq!(exact.task_id.as_deref(), Some("TASK-1"));
    assert!(exact.suggested_task_ids.is_empty(), "{exact:?}");

    // Same branch name, different checkout: suggestion only.
    let other_checkout = resolve_task_binding(&capture("feature/task-1", "/primary"), &bindings);
    assert_eq!(other_checkout.task_id, None);
    assert_eq!(
        other_checkout.suggested_task_ids,
        vec!["TASK-1".to_string()]
    );

    // Restored-file style capture in the bound worktree keeps
    // the exact binding; nothing about files reassigns it.
    let restored = resolve_task_binding(&capture("feature/task-2", "/wt-other"), &bindings);
    assert_eq!(restored.task_id.as_deref(), Some("TASK-2"));
}

#[test]
fn removed_manifest_entries_never_bind_or_suggest() {
    let mut gone = binding("TASK-9", "/wt-gone", "feature/task-9");
    gone.removed = true;
    let resolution = resolve_task_binding(&capture("feature/task-9", "/wt-gone"), &[gone]);
    assert_eq!(resolution.task_id, None);
    assert!(resolution.suggested_task_ids.is_empty());
}

#[test]
fn task_hint_comes_from_boards_subjects_only() {
    assert_eq!(
        task_hint_from_subject("Create task TASK-12"),
        Some("TASK-12".to_string())
    );
    assert_eq!(
        task_hint_from_subject("Update task task-3 title"),
        Some("TASK-3".to_string())
    );
    assert_eq!(task_hint_from_subject("Add AI agent instructions"), None);
    assert_eq!(task_hint_from_subject("feat: 42 things"), None);
}

#[test]
fn commit_link_identity_is_stable_per_commit_and_root() {
    let captured = capture("feature/task-1", "/wt-task");
    let a = link_id(
        GitLinkKind::Commit,
        Some("abc"),
        &captured,
        "digest-a",
        None,
    );
    let b = link_id(
        GitLinkKind::Commit,
        Some("abc"),
        &captured,
        "digest-b",
        None,
    );
    let other_root = capture("feature/task-1", "/primary");
    let c = link_id(
        GitLinkKind::Commit,
        Some("abc"),
        &other_root,
        "digest-a",
        None,
    );
    assert_eq!(a, b, "same commit and root converge regardless of digest");
    assert_ne!(a, c, "different checkouts keep distinct links");
}

#[test]
fn credential_bearing_locators_are_withheld_but_named_remotes_resolve() {
    assert!(locator_is_credential_free("file:///tmp/bare.git"));
    assert!(locator_is_credential_free("https://host/repo.git"));
    assert!(locator_is_credential_free("/tmp/bare.git"));
    assert!(!locator_is_credential_free(
        "https://user:pass@host/repo.git"
    ));
    assert!(!locator_is_credential_free("git@host:repo.git"));

    let named = remote_parts(&[
        "origin".to_string(),
        "https://user:pass@host/repo.git".to_string(),
    ]);
    assert_eq!(named.name.as_deref(), Some("origin"));
    assert_eq!(named.stored_locator, None, "credentials never persist");
    assert_eq!(
        named.digest,
        remote_locator_digest("https://user:pass@host/repo.git")
    );

    let by_path = remote_parts(&["file:///tmp/bare.git".to_string()]);
    assert_eq!(by_path.name, None);
    assert_eq!(
        by_path.stored_locator.as_deref(),
        Some("file:///tmp/bare.git")
    );
}

#[test]
fn merge_requested_push_preserves_proven_states() {
    use hodei_boards_core::PushRefState as State;

    let mut attempt = requested_push_publication(
        Some("origin".to_string()),
        Some("file:///tmp/bare.git".to_string()),
        remote_locator_digest("file:///tmp/bare.git"),
        None,
        None,
        None,
        Some("digest-1".to_string()),
        vec![PushRefRequest {
            local_ref: "HEAD".to_string(),
            local_commit: "abc".to_string(),
            remote_ref: "refs/heads/feature/x".to_string(),
            previous_remote_commit: "prev".to_string(),
        }],
    );
    attempt.refs[0].state = State::Confirmed;
    let mut by_id: BTreeMap<String, PushPublication> =
        BTreeMap::from([(attempt.id.clone(), attempt.clone())]);

    // Reconciling the same intention again creates nothing
    // and never resets the confirmed ref to requested.
    assert!(!merge_requested_push(&mut by_id, attempt.clone()));
    assert_eq!(by_id.len(), 1);
    let kept = by_id.get(&attempt.id).expect("kept attempt");
    assert_eq!(
        kept.state_of("refs/heads/feature/x"),
        Some(State::Confirmed)
    );

    // A provider-created subset converges on the intention.
    let mut provider = requested_push_publication(
        None,
        Some("file:///tmp/bare.git".to_string()),
        remote_locator_digest("file:///tmp/bare.git"),
        None,
        None,
        None,
        None,
        vec![PushRefRequest {
            local_ref: "refs/heads/feature/x".to_string(),
            local_commit: "abc".to_string(),
            remote_ref: "refs/heads/feature/x".to_string(),
            previous_remote_commit: String::new(),
        }],
    );
    provider.refs[0].state = State::Confirmed;
    let mut by_id: BTreeMap<String, PushPublication> =
        BTreeMap::from([(provider.id.clone(), provider)]);
    assert!(!merge_requested_push(&mut by_id, attempt.clone()));
    assert_eq!(
        by_id.len(),
        1,
        "webhook-first and intention converge on one attempt"
    );
    let merged = by_id.values().next().expect("merged attempt");
    assert_eq!(
        merged.state_of("refs/heads/feature/x"),
        Some(State::Confirmed)
    );
    assert_eq!(
        merged.refs[0].previous_remote_commit, "prev",
        "the intention enriches the provider record"
    );
}

fn link_with_rewrites(pairs: Vec<RewritePair>) -> GitLink {
    GitLink {
        id: format!("link-{}", pairs.len()),
        kind: GitLinkKind::Rewrite,
        hook: Some("post-rewrite".to_string()),
        commit: Some("head".to_string()),
        branch: Some("main".to_string()),
        checkout: capture("main", "/wt"),
        task_id: None,
        suggested_task_ids: Vec::new(),
        source: GitLinkSource::HookEvent,
        file_only: false,
        integrated: true,
        pending: false,
        diagnostics: Vec::new(),
        event_digest: Some("digest".to_string()),
        event_id: None,
        idempotency_key: None,
        rewrites: pairs,
        rewrite_command: Some("rebase".to_string()),
    }
}

fn rewrite_pair(old: &str, new: &str) -> RewritePair {
    RewritePair {
        old_commit: old.to_string(),
        new_commit: new.to_string(),
    }
}

#[test]
fn rewrite_pairs_from_links_dedups_sorts_and_conserves_squash() {
    let links = vec![
        link_with_rewrites(vec![
            rewrite_pair("s2", "final"),
            rewrite_pair("s1", "final"),
        ]),
        link_with_rewrites(vec![
            rewrite_pair("s1", "final"),
            rewrite_pair("s3", "final"),
        ]),
    ];
    assert_eq!(
        rewrite_pairs_from_links(&links),
        vec![
            rewrite_pair("s1", "final"),
            rewrite_pair("s2", "final"),
            rewrite_pair("s3", "final"),
        ],
        "several origins against one destination all survive"
    );
    assert!(rewrite_pairs_from_links(&[]).is_empty());
}

#[test]
fn rewrite_link_identity_is_per_occurrence() {
    let captured = capture("feature/task-1", "/wt-task");
    let a = link_id(
        GitLinkKind::Rewrite,
        Some("new"),
        &captured,
        "digest-a",
        None,
    );
    let b = link_id(
        GitLinkKind::Rewrite,
        Some("new"),
        &captured,
        "digest-b",
        None,
    );
    let a_again = link_id(
        GitLinkKind::Rewrite,
        Some("new"),
        &captured,
        "digest-a",
        None,
    );
    assert_eq!(a, a_again, "the same occurrence converges");
    assert_ne!(a, b, "distinct occurrences keep distinct links");
    // HDB-106: two v3 occurrences sharing one semantic digest
    // still key distinct links by occurrence identity, and
    // the same occurrence reprocessed keys the same link.
    let occ_1 = link_id(
        GitLinkKind::Rewrite,
        Some("new"),
        &captured,
        "shared-key",
        Some("evt-1"),
    );
    let occ_2 = link_id(
        GitLinkKind::Rewrite,
        Some("new"),
        &captured,
        "shared-key",
        Some("evt-2"),
    );
    let occ_1_again = link_id(
        GitLinkKind::Rewrite,
        Some("new"),
        &captured,
        "shared-key",
        Some("evt-1"),
    );
    assert_ne!(occ_1, occ_2, "distinct occurrences keep distinct links");
    assert_eq!(occ_1, occ_1_again, "the same occurrence converges");
}

fn characterization_dir(tag: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb159-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    std::fs::create_dir_all(&root).expect("create characterization temp dir");
    root
}

fn characterization_git(project: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .current_dir(project)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .expect("run git for characterization");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// Characterization of the HDB-159 journey (AC1): a pre-push
/// intention reconciled twice converges on one requested
/// attempt, an explicit query against a remote still at the
/// previous commit proves rejection (never unknown), and a
/// captured rebase (`post-rewrite`) conserves its pair and
/// marks the superseded commit link. Exercises only the
/// public facade: `reconcile_git_events`, `verify_git_pushes`
/// and the registry loaders.
#[test]
fn duplicate_push_rejection_and_rebase_journey_is_stable() {
    use crate::git_hooks::{HOOKS_STATE_DIR, HOOK_EVENTS_FILE};
    use hodei_boards_core::PushRefState;

    let root = characterization_dir("journey");
    let bare = root.join("bare.git");
    let project = root.join("project");
    std::fs::create_dir_all(&project).expect("project dir");
    characterization_git(
        &root,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            bare.to_str().expect("bare path is UTF-8"),
        ],
    );
    let bare_url = format!("file://{}", bare.display());

    characterization_git(&project, &["init", "-q", "-b", "main"]);
    characterization_git(&project, &["config", "user.name", "Hodei Test"]);
    characterization_git(&project, &["config", "user.email", "test@example.invalid"]);
    std::fs::write(project.join("f.txt"), "base\n").expect("base file");
    characterization_git(&project, &["add", "-A"]);
    characterization_git(
        &project,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
    let base = characterization_git(&project, &["rev-parse", "HEAD"]);
    characterization_git(&project, &["remote", "add", "origin", &bare_url]);
    characterization_git(&project, &["push", "-q", "origin", "main"]);

    std::fs::write(project.join("f.txt"), "v1\n").expect("v1 file");
    characterization_git(&project, &["add", "f.txt"]);
    characterization_git(&project, &["commit", "-q", "--no-verify", "-m", "feat: v1"]);
    let superseded = characterization_git(&project, &["rev-parse", "HEAD"]);
    std::fs::write(project.join("f.txt"), "v2\n").expect("v2 file");
    characterization_git(&project, &["add", "f.txt"]);
    characterization_git(
        &project,
        &["commit", "-q", "--no-verify", "--amend", "-m", "feat: v2"],
    );
    let rebased = characterization_git(&project, &["rev-parse", "HEAD"]);
    assert_ne!(superseded, rebased, "the amend must rewrite the commit");

    let captured = HookCheckoutCapture::capture_at(&project);
    assert_eq!(captured.branch, "main");
    let fields = format!(
        "branch={}\troot={}\tgitdir={}\tcommon={}\tdetached=0",
        captured.branch, captured.worktree_root, captured.git_dir, captured.common_dir
    );
    let events = [
        format!(
            "v2\tpost-commit\tdigest-commit\targs=\thead={superseded}\tstdin=\t{fields}"
        ),
        format!(
            "v2\tpost-rewrite\tdigest-rewrite\targs=rebase\thead={rebased}\tstdin={superseded} {rebased};\t{fields}"
        ),
        format!(
            "v2\tpre-push\tdigest-push\targs=origin {bare_url}\thead={rebased}\tstdin=refs/heads/main {rebased} refs/heads/main {base};\t{fields}"
        ),
    ]
    .join("\n")
        + "\n";
    let state_dir = project.join(".git").join(HOOKS_STATE_DIR);
    std::fs::create_dir_all(&state_dir).expect("hook state dir");
    std::fs::write(state_dir.join(HOOK_EVENTS_FILE), &events).expect("hook events log");

    let first = reconcile_git_events(&project).expect("first reconcile");
    assert_eq!(
        first.pushes_added, 1,
        "one push intention: {:?}",
        first.pushes
    );
    assert_eq!(first.pushes.len(), 1);
    assert_eq!(first.pushes[0].refs[0].state, PushRefState::Requested);
    // Rebase pairs are conserved verbatim.
    assert_eq!(first.rewrites.len(), 1);
    assert_eq!(first.rewrites[0].old_commit, superseded);
    assert_eq!(first.rewrites[0].new_commit, rebased);
    assert_eq!(rewrite_pairs_from_links(&first.links), first.rewrites);
    let commit_link = first
        .links
        .iter()
        .find(|link| {
            link.commit.as_deref() == Some(superseded.as_str()) && link.kind == GitLinkKind::Commit
        })
        .expect("superseded commit link");
    assert!(
        commit_link
            .diagnostics
            .iter()
            .any(|line| line.contains("superseded by captured rewrite")),
        "{:?}",
        commit_link.diagnostics
    );
    let rewrite_link = first
        .links
        .iter()
        .find(|link| link.kind == GitLinkKind::Rewrite)
        .expect("rewrite link");
    assert_eq!(rewrite_link.rewrites.len(), 1);
    assert_eq!(rewrite_link.rewrite_command.as_deref(), Some("rebase"));

    // Duplicate delivery: reconciling the same occurrences
    // again converges on the same links and the same attempt.
    let second = reconcile_git_events(&project).expect("second reconcile");
    assert_eq!(second.pushes_added, 0);
    assert_eq!(second.links_added, 0);
    assert_eq!(second.pushes.len(), 1);
    assert_eq!(second.pushes[0].refs[0].state, PushRefState::Requested);

    // Proven rejection: the remote still advertises the
    // previous commit, so the attempt was not published.
    let verified = verify_git_pushes(&project).expect("verify pushes");
    assert_eq!(verified.queries_run, 1);
    assert_eq!(verified.transitions, 1);
    let pushes = load_git_push_registry(&project.join(".git")).expect("load push registry");
    assert_eq!(pushes.len(), 1);
    assert_eq!(pushes[0].refs[0].state, PushRefState::Rejected);
    assert_ne!(pushes[0].refs[0].state, PushRefState::Unknown);
    let links = load_git_registry(&project.join(".git")).expect("load git registry");
    assert_eq!(links.len(), first.links.len());

    // Repeating the query converges without new transitions.
    let verified_again = verify_git_pushes(&project).expect("verify pushes again");
    assert_eq!(verified_again.transitions, 0);
    let pushes = load_git_push_registry(&project.join(".git")).expect("load push registry again");
    assert_eq!(pushes[0].refs[0].state, PushRefState::Rejected);

    let _ = std::fs::remove_dir_all(&root);
}
