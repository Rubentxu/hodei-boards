//! HDB-346 journey for create intents: a client-generated attempt
//! key scoped by project, actor and operation, persisted with its
//! result in the created document. Covers simultaneous delivery,
//! restart after confirmation, same-key/different-body conflict,
//! scope isolation, and the unchanged no-intent behaviour (voluntary
//! duplicates, including equal titles, still create distinct tasks).

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Barrier;
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::lifecycle::{archive_draft, archive_task, promote_draft};
use hodei_boards_backlog::mutate::{
    create_task, create_task_with_intent, CreateTaskInput, CreateTaskIntent, MutationError,
    TASK_CREATE_INTENT_OPERATION,
};
use hodei_boards_backlog::project::ProjectContext;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Create Intent Journey Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

fn temp_project(tag: &str) -> (PathBuf, ProjectContext) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-create-intent-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/drafts",
        "backlog/archive/tasks",
        "backlog/archive/drafts",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    let project = ProjectContext::open(&root).expect("open project");
    (root, project)
}

fn markdown_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .flatten()
            .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "md"))
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
}

fn sample_input(title: &str) -> CreateTaskInput {
    CreateTaskInput {
        title: title.to_string(),
        description: Some("A body worth creating once.".to_string()),
        ..CreateTaskInput::default()
    }
}

fn alice_intent(key: &str) -> CreateTaskIntent {
    CreateTaskIntent::new(key, "alice", TASK_CREATE_INTENT_OPERATION)
}

#[test]
fn simultaneous_same_intent_returns_same_task_once() {
    let (root, _project) = temp_project("simultaneous");
    let barrier = std::sync::Arc::new(Barrier::new(2));
    let mut handles = Vec::new();
    for _ in 0..2 {
        let root = root.clone();
        let barrier = std::sync::Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            let project = ProjectContext::open(&root).expect("open project in thread");
            barrier.wait();
            create_task_with_intent(
                &project,
                sample_input("Simultaneous title"),
                None,
                &[],
                Some(&alice_intent("intent-key-simultaneous-1")),
            )
            .expect("create with intent")
        }));
    }
    let results: Vec<_> = handles
        .into_iter()
        .map(|h| h.join().expect("thread"))
        .collect();
    assert_eq!(results[0].task.id, results[1].task.id);
    let replayed = results.iter().filter(|r| r.intent_replayed).count();
    assert_eq!(replayed, 1, "exactly one caller creates, the other replays");
    assert_eq!(
        markdown_files(&root.join("backlog/tasks")).len(),
        1,
        "one simultaneous intent creates exactly one task file"
    );
}

#[test]
fn restart_after_confirm_replays_same_id_without_duplicating() {
    let (root, project) = temp_project("restart");
    let first = create_task_with_intent(
        &project,
        sample_input("Confirmed once"),
        None,
        &[],
        Some(&alice_intent("intent-key-restart-00001")),
    )
    .expect("first create");
    assert!(!first.intent_replayed);
    let raw = fs::read_to_string(&first.file_path).expect("read created file");
    assert!(
        raw.contains("hodei_intent_digest:"),
        "digest persisted with the result: {raw}"
    );
    assert!(
        raw.contains("hodei_intent_fingerprint:"),
        "fingerprint persisted with the result"
    );
    assert!(
        !raw.contains("intent-key-restart-00001"),
        "the raw client key is never persisted, only its scoped digest"
    );
    drop(project);

    let reopened = ProjectContext::open(&root).expect("reopen after restart");
    let replay = create_task_with_intent(
        &reopened,
        sample_input("Confirmed once"),
        None,
        &[],
        Some(&alice_intent("intent-key-restart-00001")),
    )
    .expect("replay after restart");
    assert_eq!(replay.task.id, first.task.id);
    assert!(replay.intent_replayed);
    assert_eq!(markdown_files(&root.join("backlog/tasks")).len(), 1);
}

#[test]
fn same_key_with_different_body_conflicts_without_creating() {
    let (root, project) = temp_project("conflict");
    let first = create_task_with_intent(
        &project,
        sample_input("Original body"),
        None,
        &[],
        Some(&alice_intent("intent-key-conflict-001")),
    )
    .expect("first create");

    let mut different_body = sample_input("Original body");
    different_body.description = Some("A different body under the same key.".to_string());
    let conflict = create_task_with_intent(
        &project,
        different_body,
        None,
        &[],
        Some(&alice_intent("intent-key-conflict-001")),
    );
    assert!(
        matches!(
            &conflict,
            Err(MutationError::IntentConflict { operation }) if operation == TASK_CREATE_INTENT_OPERATION
        ),
        "same key with different body must conflict: {conflict:?}"
    );

    let conflict_title = create_task_with_intent(
        &project,
        sample_input("Another title"),
        None,
        &[],
        Some(&alice_intent("intent-key-conflict-001")),
    );
    assert!(matches!(
        conflict_title,
        Err(MutationError::IntentConflict { .. })
    ));
    assert_eq!(markdown_files(&root.join("backlog/tasks")).len(), 1);
    assert_eq!(first.task.title, "Original body");
}

#[test]
fn intent_is_scoped_by_project_actor_and_operation_never_by_title() {
    let (root_a, project_a) = temp_project("scope-a");
    let (root_b, project_b) = temp_project("scope-b");
    let key = "intent-key-shared-000001";

    let in_a = create_task_with_intent(
        &project_a,
        sample_input("Scoped title"),
        None,
        &[],
        Some(&alice_intent(key)),
    )
    .expect("create in project A");
    let in_b = create_task_with_intent(
        &project_b,
        sample_input("Scoped title"),
        None,
        &[],
        Some(&alice_intent(key)),
    )
    .expect("create in project B");
    assert_eq!(markdown_files(&root_a.join("backlog/tasks")).len(), 1);
    assert_eq!(markdown_files(&root_b.join("backlog/tasks")).len(), 1);

    // Same project and key, another actor: a different intent.
    let bob = CreateTaskIntent::new(key, "bob", TASK_CREATE_INTENT_OPERATION);
    let bob_task = create_task_with_intent(
        &project_a,
        sample_input("Scoped title"),
        None,
        &[],
        Some(&bob),
    )
    .expect("other actor creates separately");
    assert_ne!(bob_task.task.id, in_a.task.id);
    assert!(!bob_task.intent_replayed);

    // Same project, actor and key, another operation: a different intent.
    let other_op = CreateTaskIntent::new(key, "alice", "task.import");
    let other_task = create_task_with_intent(
        &project_a,
        sample_input("Scoped title"),
        None,
        &[],
        Some(&other_op),
    )
    .expect("other operation creates separately");
    assert_ne!(other_task.task.id, in_a.task.id);
    assert!(!other_task.intent_replayed);

    // Same title under a fresh key by the same actor: a new task.
    // Identity never comes from the title.
    let fresh = create_task_with_intent(
        &project_a,
        sample_input("Scoped title"),
        None,
        &[],
        Some(&alice_intent("intent-key-shared-000002")),
    )
    .expect("fresh key creates");
    assert_ne!(fresh.task.id, in_a.task.id);
    assert_eq!(markdown_files(&root_a.join("backlog/tasks")).len(), 4);
    assert_eq!(in_b.task.title, "Scoped title");
}

#[test]
fn without_intent_every_call_still_creates() {
    let (root, project) = temp_project("no-intent");
    let one = create_task(&project, sample_input("Voluntary duplicate")).expect("first");
    let two = create_task(&project, sample_input("Voluntary duplicate")).expect("second");
    assert_ne!(one.task.id, two.task.id);
    assert!(!one.intent_replayed && !two.intent_replayed);
    assert_eq!(markdown_files(&root.join("backlog/tasks")).len(), 2);
}

#[test]
fn archived_and_promoted_records_still_replay_their_intent() {
    let (root, project) = temp_project("retention");
    let created = create_task_with_intent(
        &project,
        sample_input("Archive me later"),
        None,
        &[],
        Some(&alice_intent("intent-key-retention-0001")),
    )
    .expect("create to archive");
    archive_task(&project, &created.task.id).expect("archive");
    let replay = create_task_with_intent(
        &project,
        sample_input("Archive me later"),
        None,
        &[],
        Some(&alice_intent("intent-key-retention-0001")),
    )
    .expect("replay after archive");
    assert_eq!(replay.task.id, created.task.id);
    assert!(replay.intent_replayed);

    let mut draft_input = sample_input("Promote me later");
    draft_input.status = Some("Draft".to_string());
    let draft = create_task_with_intent(
        &project,
        draft_input.clone(),
        None,
        &[],
        Some(&alice_intent("intent-key-retention-0002")),
    )
    .expect("create draft");
    let draft_replay = create_task_with_intent(
        &project,
        draft_input,
        None,
        &[],
        Some(&alice_intent("intent-key-retention-0002")),
    )
    .expect("replay draft");
    assert_eq!(draft_replay.task.id, draft.task.id);

    let promoted = promote_draft(&project, &draft.task.id).expect("promote draft");
    let mut promoted_input = sample_input("Promote me later");
    promoted_input.status = Some("Draft".to_string());
    let after_promote = create_task_with_intent(
        &project,
        promoted_input,
        None,
        &[],
        Some(&alice_intent("intent-key-retention-0002")),
    )
    .expect("replay after promotion returns the promoted record");
    assert_eq!(after_promote.task.id, promoted.id);
    assert!(after_promote.intent_replayed);
    assert_eq!(markdown_files(&root.join("backlog/drafts")).len(), 0);
}

#[test]
fn archived_draft_still_replays_its_intent() {
    let (root, project) = temp_project("retention-archived-draft");
    let mut draft_input = sample_input("Archive draft later");
    draft_input.status = Some("Draft".to_string());
    let draft = create_task_with_intent(
        &project,
        draft_input.clone(),
        None,
        &[],
        Some(&alice_intent("intent-key-archdraft-001")),
    )
    .expect("create draft");
    archive_draft(&project, &draft.task.id).expect("archive draft");
    assert_eq!(markdown_files(&root.join("backlog/drafts")).len(), 0);
    assert_eq!(
        markdown_files(&root.join("backlog/archive/drafts")).len(),
        1
    );

    // Retrying the archived draft's attempt replays it: same ID, one
    // live record, no second draft.
    let replay = create_task_with_intent(
        &project,
        draft_input.clone(),
        None,
        &[],
        Some(&alice_intent("intent-key-archdraft-001")),
    )
    .expect("replay after archiving the draft");
    assert_eq!(replay.task.id, draft.task.id);
    assert!(replay.intent_replayed);
    assert_eq!(markdown_files(&root.join("backlog/drafts")).len(), 0);
    assert_eq!(
        markdown_files(&root.join("backlog/archive/drafts")).len(),
        1
    );

    // Same key with a different body still conflicts and creates
    // nothing, even though the record now lives in the archive.
    let mut different_body = draft_input.clone();
    different_body.description = Some("A different body under the same key.".to_string());
    let conflict = create_task_with_intent(
        &project,
        different_body.clone(),
        None,
        &[],
        Some(&alice_intent("intent-key-archdraft-001")),
    );
    assert!(matches!(
        conflict,
        Err(MutationError::IntentConflict { .. })
    ));
    assert_eq!(markdown_files(&root.join("backlog/drafts")).len(), 0);
    assert_eq!(
        markdown_files(&root.join("backlog/archive/drafts")).len(),
        1
    );

    // Under a visibility gate an invisible archived draft behaves as
    // nonexistent: no conflict oracle, and the retry creates fresh.
    let invisible: BTreeSet<String> = BTreeSet::new();
    let gated = create_task_with_intent(
        &project,
        different_body,
        Some(&invisible),
        &[],
        Some(&alice_intent("intent-key-archdraft-001")),
    )
    .expect("invisible archived draft must not oracle a conflict");
    assert!(!gated.intent_replayed);
    assert_eq!(markdown_files(&root.join("backlog/drafts")).len(), 1);
    assert_eq!(
        markdown_files(&root.join("backlog/archive/drafts")).len(),
        1
    );
}

#[test]
fn intent_record_without_fingerprint_is_incomplete_not_a_body_conflict() {
    let (root, project) = temp_project("incomplete-no-fingerprint");
    let created = create_task_with_intent(
        &project,
        sample_input("Torn fingerprint title"),
        None,
        &[],
        Some(&alice_intent("intent-key-torn-fp-00001")),
    )
    .expect("create");
    let raw = fs::read_to_string(&created.file_path).expect("read created file");
    let torn: String = raw
        .lines()
        .filter(|line| !line.starts_with("hodei_intent_fingerprint"))
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    fs::write(&created.file_path, &torn).expect("simulate torn record");

    let retry = create_task_with_intent(
        &project,
        sample_input("Torn fingerprint title"),
        None,
        &[],
        Some(&alice_intent("intent-key-torn-fp-00001")),
    );
    assert!(
        matches!(
            &retry,
            Err(MutationError::IntentIncomplete { operation }) if operation == TASK_CREATE_INTENT_OPERATION
        ),
        "a record without fingerprint is incomplete, not a body conflict: {retry:?}"
    );
    if let Err(error) = &retry {
        assert!(
            !error.to_string().contains("different body"),
            "the incomplete message must not claim a different body: {error}"
        );
    }
    assert_eq!(
        fs::read_to_string(&created.file_path).expect("reread torn file"),
        torn,
        "the damaged record is left untouched"
    );
    assert_eq!(markdown_files(&root.join("backlog/tasks")).len(), 1);

    // Under a visibility gate the invisible damaged record behaves
    // as nonexistent: no incomplete oracle, and the retry creates.
    let invisible: BTreeSet<String> = BTreeSet::new();
    let gated = create_task_with_intent(
        &project,
        sample_input("Torn fingerprint title"),
        Some(&invisible),
        &[],
        Some(&alice_intent("intent-key-torn-fp-00001")),
    )
    .expect("invisible incomplete record must not oracle");
    assert!(!gated.intent_replayed);
    assert_eq!(markdown_files(&root.join("backlog/tasks")).len(), 2);
}

#[test]
fn torn_intent_record_truncated_after_digest_is_incomplete() {
    // Truncation right after the digest line (crash during the
    // create write): under the create lock the retry is classified
    // incomplete, creates nothing and leaves the file untouched.
    let (root, project) = temp_project("incomplete-truncated");
    let created = create_task_with_intent(
        &project,
        sample_input("Truncated title"),
        None,
        &[],
        Some(&alice_intent("intent-key-torn-trunc01")),
    )
    .expect("create");
    let raw = fs::read_to_string(&created.file_path).expect("read created file");
    let digest_at = raw.find("hodei_intent_digest").expect("digest line");
    let line_end = raw[digest_at..]
        .find('\n')
        .map(|offset| digest_at + offset + 1)
        .expect("digest line end");
    let truncated = raw[..line_end].to_string();
    fs::write(&created.file_path, &truncated).expect("simulate truncation");

    let retry = create_task_with_intent(
        &project,
        sample_input("Truncated title"),
        None,
        &[],
        Some(&alice_intent("intent-key-torn-trunc01")),
    );
    assert!(
        matches!(retry, Err(MutationError::IntentIncomplete { .. })),
        "a record truncated after the digest line is incomplete: {retry:?}"
    );
    assert_eq!(
        fs::read_to_string(&created.file_path).expect("reread truncated file"),
        truncated
    );
    assert_eq!(markdown_files(&root.join("backlog/tasks")).len(), 1);

    // Tear inside the digest value itself: only a prefix of the
    // digest reached disk, the document never closed.
    let (root2, project2) = temp_project("incomplete-mid-digest");
    let created2 = create_task_with_intent(
        &project2,
        sample_input("Mid digest title"),
        None,
        &[],
        Some(&alice_intent("intent-key-torn-middig01")),
    )
    .expect("create second");
    let raw2 = fs::read_to_string(&created2.file_path).expect("read second file");
    let value_at =
        raw2.find("hodei_intent_digest: ").expect("digest line") + "hodei_intent_digest: ".len();
    let mid_digest = raw2[..value_at + 10].to_string();
    fs::write(&created2.file_path, &mid_digest).expect("simulate mid-digest tear");

    let retry2 = create_task_with_intent(
        &project2,
        sample_input("Mid digest title"),
        None,
        &[],
        Some(&alice_intent("intent-key-torn-middig01")),
    );
    assert!(
        matches!(retry2, Err(MutationError::IntentIncomplete { .. })),
        "a digest torn mid-value is incomplete, not a fresh creation: {retry2:?}"
    );
    assert_eq!(
        fs::read_to_string(&created2.file_path).expect("reread torn file"),
        mid_digest
    );
    assert_eq!(markdown_files(&root2.join("backlog/tasks")).len(), 1);
}

#[test]
fn invalid_intent_is_rejected_without_creating() {
    let (root, project) = temp_project("invalid");
    let short_key = create_task_with_intent(
        &project,
        sample_input("Never created"),
        None,
        &[],
        Some(&alice_intent("short")),
    );
    assert!(matches!(short_key, Err(MutationError::Validation(_))));

    let blank_actor = CreateTaskIntent::new(
        "intent-key-valid-000001",
        "   ",
        TASK_CREATE_INTENT_OPERATION,
    );
    let no_actor = create_task_with_intent(
        &project,
        sample_input("Never created"),
        None,
        &[],
        Some(&blank_actor),
    );
    assert!(matches!(no_actor, Err(MutationError::Validation(_))));
    assert_eq!(markdown_files(&root.join("backlog/tasks")).len(), 0);
}
