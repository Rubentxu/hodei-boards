//! HDB-75 (DIST-SYN3) integration: three-way field merge over a
//! previewed local candidate, compatible changes converge through
//! the staged pull, dependent conflicts (delete versus edit,
//! merged dependency cycles, acceptance of a modified criterion)
//! retain only their task, and resolution plus conditional
//! republication revalidates the last observed revision so a
//! second race preserves the candidate without overwriting.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::task_changes::{
    local_binding, preview_changes, publish_merged_change, pull_changes, resolve_change,
    view_change, ChangeEdit, PreloadedClaims, PreviewItemRequest,
};
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::proposals::FileProposalStore;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{sha256_hex, MergeSide, RemoteEvent, SourceRevision, SyncCursorKey};
use hodei_boards_store::{sqlite::SqliteOperationStore, SyncStore};
use hodei_hrn::Hrn;
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);
const NOW: i64 = 1_800_000_000;

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb75-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Sync Merge Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, title: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n\n## Acceptance Criteria\n\n- [ ] criterion one\n- [ ] criterion two\n\n## Comments\n\n<!-- COMMENTS:BEGIN -->\nauthor: alice\ncreated: 2026-01-02 10:00\n---\nbase note\n---\n<!-- COMMENTS:END -->\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write task");
    path
}

fn project(root: &Path) -> ProjectContext {
    ProjectContext::open(root).expect("project")
}

fn binding(root: &Path) -> hodei_boards_core::ProposalBinding {
    local_binding(&project(root), "alice")
}

fn load(root: &Path, id: &str) -> (Task, String) {
    let found = task::load_tasks(&project(root))
        .expect("load tasks")
        .into_iter()
        .find(|candidate| candidate.id == id)
        .expect("task present");
    let path = found.file_path.clone().expect("task path");
    let content = fs::read_to_string(&path).expect("read task");
    (found, content)
}

fn file_revision(root: &Path, id: &str) -> String {
    let (_, content) = load(root, id);
    sha256_hex(content.as_bytes())
}

fn preview(root: &Path, items: Vec<(String, ChangeEdit)>) -> (String, Value) {
    let requests: Vec<PreviewItemRequest> = items
        .into_iter()
        .map(|(task_id, edit)| PreviewItemRequest { task_id, edit })
        .collect();
    let value = preview_changes(
        &project(root),
        &binding(root),
        &requests,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("preview");
    let token = value["token"].as_str().expect("token").to_string();
    (token, value)
}

fn remote_edit(root: &Path, id: &str, input: EditTaskInput) {
    edit_task(&project(root), id, input).expect("remote edit");
}

fn sync_key() -> SyncCursorKey {
    let hrn = Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-a",
    )
    .expect("source hrn");
    SyncCursorKey::new("acme", hrn, "refs/heads/main").expect("sync key")
}

fn rev(n: u64) -> SourceRevision {
    SourceRevision::git_sha(format!("{n:064x}"), "HEAD").expect("revision")
}

async fn stage(events: Vec<RemoteEvent>) -> Vec<RemoteEvent> {
    let store = SqliteOperationStore::in_memory().expect("store");
    let key = sync_key();
    store
        .persist_fetch(&key, &events, &rev(1), None, NOW, true, false)
        .await
        .expect("stage events");
    store.staged_events(&key).await.expect("staged events")
}

fn field_diff<'a>(value: &'a Value, field: &str) -> &'a Value {
    value["fieldDiff"]
        .as_array()
        .expect("fieldDiff array")
        .iter()
        .find(|diff| diff["field"] == field)
        .unwrap_or_else(|| panic!("no diff for {field}: {value}"))
}

fn item<'a>(value: &'a Value, task_id: &str) -> &'a Value {
    value["items"]
        .as_array()
        .expect("items array")
        .iter()
        .find(|entry| entry["taskId"] == task_id)
        .unwrap_or_else(|| panic!("no item for {task_id}: {value}"))
}

#[tokio::test]
async fn ac1_distinct_fields_and_comments_converge_through_staged_pull() {
    let root = unique_project("ac1");
    write_task(&root, "TASK-1", "Alpha");
    let (token, _) = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                comments_append: vec!["local note".to_string()],
                comment_author: Some("alice".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            comments_append: vec!["remote note".to_string()],
            comment_author: Some("bob".to_string()),
            ..EditTaskInput::default()
        },
    );
    let (_, remote_content) = load(&root, "TASK-1");
    let staged = stage(vec![
        RemoteEvent::upsert(1, "TASK-1", remote_content).expect("staged upsert")
    ])
    .await;

    // The view already explains the merge per field.
    let viewed = view_change(
        &project(&root),
        &token,
        &binding(&root),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("view");
    let view_item = item(&viewed, "TASK-1");
    assert_eq!(view_item["mergeOutcome"], json!("converged"), "{viewed}");
    let title_diff = field_diff(view_item, "title");
    assert_eq!(title_diff["status"], json!("local-only"));
    assert_eq!(title_diff["base"], json!("Alpha"));
    assert_eq!(title_diff["local"], json!("Beta"));
    assert_eq!(title_diff["merged"], json!("Beta"));
    let status_diff = field_diff(view_item, "status");
    assert_eq!(status_diff["status"], json!("remote-only"));
    assert_eq!(status_diff["merged"], json!("In Progress"));

    let pulled = pull_changes(
        &project(&root),
        &token,
        &binding(&root),
        &staged,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("pull");
    let pulled_item = item(&pulled, "TASK-1");
    assert_eq!(pulled_item["outcome"], json!("converged"), "{pulled}");
    assert_eq!(pulled_item["stagedSequence"], json!(1));
    let merged_token = pulled["previewToken"]
        .as_str()
        .expect("merged preview token")
        .to_string();

    let published = publish_merged_change(
        &project(&root),
        &merged_token,
        &binding(&root),
        Some("ac1-batch"),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish");
    assert_eq!(published["receipt"]["confirmed"], json!(1), "{published}");

    let (merged_task, _) = load(&root, "TASK-1");
    assert_eq!(merged_task.title, "Beta");
    assert_eq!(merged_task.status, "In Progress");
    let bodies: Vec<&str> = merged_task
        .comments
        .iter()
        .map(|comment| comment.body.as_str())
        .collect();
    assert_eq!(bodies, vec!["base note", "local note", "remote note"]);
    // Remote comment identity (author and stamp) survives the merge.
    let remote_note = merged_task
        .comments
        .iter()
        .find(|comment| comment.body == "remote note")
        .expect("remote note preserved");
    assert_eq!(remote_note.author.as_deref(), Some("bob"));
    assert!(!merged_task.acceptance_criteria_items[0].checked);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac1b_two_title_edits_show_three_versions_and_preserve_candidate() {
    let root = unique_project("ac1b");
    write_task(&root, "TASK-1", "Alpha");
    let (token, _) = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            title: Some("Gamma".to_string()),
            ..EditTaskInput::default()
        },
    );
    let viewed = view_change(
        &project(&root),
        &token,
        &binding(&root),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("view");
    let view_item = item(&viewed, "TASK-1");
    assert_eq!(view_item["mergeOutcome"], json!("conflicted"));
    let title_diff = field_diff(view_item, "title");
    assert_eq!(title_diff["status"], json!("conflict"));
    assert_eq!(title_diff["base"], json!("Alpha"));
    assert_eq!(title_diff["local"], json!("Beta"));
    assert_eq!(title_diff["remote"], json!("Gamma"));
    assert!(title_diff["merged"].is_null());

    let pulled = pull_changes(
        &project(&root),
        &token,
        &binding(&root),
        &[],
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("pull");
    let pulled_item = item(&pulled, "TASK-1");
    assert_eq!(pulled_item["outcome"], json!("conflicted"));
    assert_eq!(pulled_item["conflicts"][0]["field"], json!("title"));
    assert_eq!(pulled_item["conflicts"][0]["kind"], json!("value-diverged"));
    assert_eq!(pulled_item["conflicts"][0]["base"], json!("Alpha"));
    assert_eq!(pulled_item["conflicts"][0]["local"], json!("Beta"));
    assert_eq!(pulled_item["conflicts"][0]["remote"], json!("Gamma"));
    assert!(pulled["previewToken"].is_null());
    // Nothing was written and the local candidate is preserved.
    let (task, _) = load(&root, "TASK-1");
    assert_eq!(task.title, "Gamma");
    let draft = FileProposalStore::for_project(&project(&root))
        .latest_draft(&token, "TASK-1")
        .expect("draft lookup")
        .expect("candidate preserved");
    assert!(draft.proposed_content.contains("title: Beta"));
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ac2_dependent_conflicts_retain_while_independent_task_advances() {
    let root = unique_project("ac2");
    write_task(&root, "TASK-1", "One");
    write_task(&root, "TASK-2", "Two");
    write_task(&root, "TASK-3", "Three");
    let (token, _) = preview(
        &root,
        vec![
            (
                "TASK-1".to_string(),
                ChangeEdit {
                    check_acceptance_criteria: vec![1],
                    ..ChangeEdit::default()
                },
            ),
            (
                "TASK-2".to_string(),
                ChangeEdit {
                    title: Some("Two Local".to_string()),
                    ..ChangeEdit::default()
                },
            ),
            (
                "TASK-3".to_string(),
                ChangeEdit {
                    title: Some("Three Local".to_string()),
                    ..ChangeEdit::default()
                },
            ),
        ],
    );
    // Remote accepts-check target moves: criterion one is rewritten.
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            acceptance_criteria_items_set: Some(vec![
                ("criterion one revised".to_string(), false),
                ("criterion two".to_string(), false),
            ]),
            ..EditTaskInput::default()
        },
    );
    // Remote deletes TASK-2 while the local candidate edits it.
    let staged = stage(vec![RemoteEvent::tombstone(1, "TASK-2").expect("tombstone")]).await;

    let pulled = pull_changes(
        &project(&root),
        &token,
        &binding(&root),
        &staged,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("pull");
    let one = item(&pulled, "TASK-1");
    assert_eq!(one["outcome"], json!("conflicted"), "{pulled}");
    assert_eq!(one["conflicts"][0]["field"], json!("acceptance_criteria"));
    assert_eq!(one["conflicts"][0]["kind"], json!("criterion-modified"));
    assert!(one["conflicts"][0]["local"]
        .as_str()
        .expect("local render")
        .contains("[x] criterion one"));
    assert!(one["conflicts"][0]["remote"]
        .as_str()
        .expect("remote render")
        .contains("criterion one revised"));
    let two = item(&pulled, "TASK-2");
    assert_eq!(two["outcome"], json!("delete-vs-edit"), "{pulled}");
    assert_eq!(two["conflicts"][0]["kind"], json!("delete-vs-edit"));
    let three = item(&pulled, "TASK-3");
    assert_eq!(three["outcome"], json!("converged"), "{pulled}");
    let merged_token = pulled["previewToken"]
        .as_str()
        .expect("merged preview token")
        .to_string();
    let preview_items = pulled["preview"]["items"]
        .as_array()
        .expect("preview items");
    assert_eq!(preview_items.len(), 1);
    assert_eq!(preview_items[0]["taskId"], json!("TASK-3"));

    let published = publish_merged_change(
        &project(&root),
        &merged_token,
        &binding(&root),
        Some("ac2-batch"),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish");
    assert_eq!(published["receipt"]["confirmed"], json!(1), "{published}");

    // The independent task advanced; both blocked tasks kept their
    // remote state and their local candidates stay preserved.
    let (task3, _) = load(&root, "TASK-3");
    assert_eq!(task3.title, "Three Local");
    let (task1, _) = load(&root, "TASK-1");
    assert_eq!(
        task1.acceptance_criteria_items[0].text,
        "criterion one revised"
    );
    assert!(!task1.acceptance_criteria_items[0].checked);
    let (task2, _) = load(&root, "TASK-2");
    assert_eq!(task2.title, "Two");
    let store = FileProposalStore::for_project(&project(&root));
    let draft1 = store
        .latest_draft(&token, "TASK-1")
        .expect("draft1 lookup")
        .expect("TASK-1 candidate preserved");
    let draft1_task = task::parse_task(&draft1.proposed_content, None).expect("draft parses");
    assert_eq!(
        draft1_task.acceptance_criteria_items[0].text,
        "criterion one"
    );
    assert!(draft1_task.acceptance_criteria_items[0].checked);
    assert!(store
        .latest_draft(&token, "TASK-2")
        .expect("draft2 lookup")
        .is_some());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2b_merged_dependency_cycle_retains_cyclic_tasks_only() {
    let root = unique_project("ac2b");
    write_task(&root, "TASK-1", "One");
    write_task(&root, "TASK-2", "Two");
    write_task(&root, "TASK-3", "Three");
    let (token, _) = preview(
        &root,
        vec![
            (
                "TASK-2".to_string(),
                ChangeEdit {
                    dependencies: Some(vec!["TASK-1".to_string()]),
                    ..ChangeEdit::default()
                },
            ),
            (
                "TASK-3".to_string(),
                ChangeEdit {
                    title: Some("Three Local".to_string()),
                    ..ChangeEdit::default()
                },
            ),
        ],
    );
    // Separately valid, jointly cyclic once merged.
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            dependencies: Some(vec!["TASK-2".to_string()]),
            ..EditTaskInput::default()
        },
    );
    let pulled = pull_changes(
        &project(&root),
        &token,
        &binding(&root),
        &[],
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("pull");
    let two = item(&pulled, "TASK-2");
    assert_eq!(two["outcome"], json!("conflicted"), "{pulled}");
    assert_eq!(two["conflicts"][0]["field"], json!("dependencies"));
    assert_eq!(two["conflicts"][0]["kind"], json!("dependency-cycle"));
    assert_eq!(item(&pulled, "TASK-3")["outcome"], json!("converged"));
    let merged_token = pulled["previewToken"]
        .as_str()
        .expect("merged preview token")
        .to_string();
    let published = publish_merged_change(
        &project(&root),
        &merged_token,
        &binding(&root),
        Some("ac2b-batch"),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish");
    assert_eq!(published["receipt"]["confirmed"], json!(1), "{published}");
    let (task3, _) = load(&root, "TASK-3");
    assert_eq!(task3.title, "Three Local");
    let (task2, _) = load(&root, "TASK-2");
    assert!(task2.dependencies.is_empty());
    let (task1, _) = load(&root, "TASK-1");
    assert_eq!(task1.dependencies, vec!["TASK-2".to_string()]);
    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn ac2c_tombstone_over_unchanged_local_is_accepted() {
    let root = unique_project("ac2c");
    write_task(&root, "TASK-1", "One");
    write_task(&root, "TASK-2", "Two");
    let (token, _) = preview(
        &root,
        vec![
            (
                "TASK-1".to_string(),
                ChangeEdit {
                    title: Some("One Local".to_string()),
                    ..ChangeEdit::default()
                },
            ),
            ("TASK-2".to_string(), ChangeEdit::default()),
        ],
    );
    let staged = stage(vec![RemoteEvent::tombstone(1, "TASK-2").expect("tombstone")]).await;
    let pulled = pull_changes(
        &project(&root),
        &token,
        &binding(&root),
        &staged,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("pull");
    assert_eq!(
        item(&pulled, "TASK-2")["outcome"],
        json!("deleted"),
        "{pulled}"
    );
    assert_eq!(item(&pulled, "TASK-1")["outcome"], json!("converged"));
    assert!(task::load_tasks(&project(&root))
        .expect("load tasks")
        .iter()
        .all(|candidate| candidate.id != "TASK-2"));
    let merged_token = pulled["previewToken"]
        .as_str()
        .expect("merged preview token")
        .to_string();
    let published = publish_merged_change(
        &project(&root),
        &merged_token,
        &binding(&root),
        Some("ac2c-batch"),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish");
    assert_eq!(published["receipt"]["confirmed"], json!(1), "{published}");
    let (task1, _) = load(&root, "TASK-1");
    assert_eq!(task1.title, "One Local");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac3_resolve_and_republish_revalidate_last_revision() {
    let root = unique_project("ac3");
    write_task(&root, "TASK-1", "Alpha");
    let (token, _) = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            title: Some("Gamma".to_string()),
            ..EditTaskInput::default()
        },
    );
    let gamma_revision = file_revision(&root, "TASK-1");
    let mut resolutions: BTreeMap<String, MergeSide> = BTreeMap::new();
    resolutions.insert("title".to_string(), MergeSide::Local);
    let resolved = resolve_change(
        &project(&root),
        &token,
        &binding(&root),
        &resolutions,
        &gamma_revision,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("resolve");
    assert_eq!(resolved["outcome"], json!("converged"), "{resolved}");
    let resolved_token = resolved["previewToken"]
        .as_str()
        .expect("resolved preview token")
        .to_string();

    // Second race between resolution and publication.
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            title: Some("Delta".to_string()),
            ..EditTaskInput::default()
        },
    );
    let published = publish_merged_change(
        &project(&root),
        &resolved_token,
        &binding(&root),
        Some("ac3-race"),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish after race");
    assert_eq!(published["receipt"]["rejected"], json!(1), "{published}");
    assert_eq!(
        published["receipt"]["items"][0]["code"],
        json!("TASK_CHANGED")
    );
    let (task, _) = load(&root, "TASK-1");
    assert_eq!(task.title, "Delta", "newer remote must not be overwritten");
    // The rejected merged candidate is conserved as evidence.
    let draft = FileProposalStore::for_project(&project(&root))
        .latest_draft(&resolved_token, "TASK-1")
        .expect("draft lookup")
        .expect("rejected candidate preserved");
    assert!(draft.proposed_content.contains("title: Beta"));

    // Resolving against the stale Gamma revision refuses too.
    let stale = resolve_change(
        &project(&root),
        &token,
        &binding(&root),
        &resolutions,
        &gamma_revision,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("stale resolve");
    assert_eq!(item(&stale, "TASK-1")["outcome"], json!("stale-remote"));
    assert!(stale["previewToken"].is_null());
    let (task, _) = load(&root, "TASK-1");
    assert_eq!(task.title, "Delta");

    // Resolving against the last revision publishes cleanly.
    let delta_revision = file_revision(&root, "TASK-1");
    let resolved2 = resolve_change(
        &project(&root),
        &token,
        &binding(&root),
        &resolutions,
        &delta_revision,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("resolve against last revision");
    let token2 = resolved2["previewToken"]
        .as_str()
        .expect("second resolved token")
        .to_string();
    let published2 = publish_merged_change(
        &project(&root),
        &token2,
        &binding(&root),
        Some("ac3-final"),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("final publish");
    assert_eq!(published2["receipt"]["confirmed"], json!(1), "{published2}");
    let (task, _) = load(&root, "TASK-1");
    assert_eq!(task.title, "Beta");
    let _ = fs::remove_dir_all(&root);
}

/// Review B1 (HDB-75): a staged upsert that is not this task must
/// never integrate, even when the local candidate changed nothing.
/// The backlog parser accepts frontmatter-less text as an empty
/// task, so identity is validated before merging; garbage and a
/// well-formed foreign document both conflict, preserve the
/// candidate and leave the file byte-identical.
#[tokio::test]
async fn b1_staged_garbage_and_foreign_id_upserts_conflict_without_integrating() {
    let foreign = "---\nid: TASK-9\ntitle: Foreign\nstatus: Done\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nForeign body.\n";
    for (tag, payload) in [
        ("garbage", "basura sin frontmatter\nesto no es una tarea\n"),
        ("foreign", foreign),
    ] {
        let root = unique_project(&format!("b1-{tag}"));
        let path = write_task(&root, "TASK-1", "Alpha");
        let original = fs::read_to_string(&path).expect("original content");
        // Local candidate with no changes: the case the guard miss
        // used to converge into an empty remote task.
        let (token, _) = preview(&root, vec![("TASK-1".to_string(), ChangeEdit::default())]);
        let staged = stage(vec![
            RemoteEvent::upsert(1, "TASK-1", payload).expect("upsert")
        ])
        .await;
        let pulled = pull_changes(
            &project(&root),
            &token,
            &binding(&root),
            &staged,
            &PreloadedClaims::new(),
            NOW,
            None,
        )
        .expect("pull");
        let item = item(&pulled, "TASK-1");
        assert_eq!(item["outcome"], json!("conflicted"), "{tag}: {pulled}");
        assert_eq!(item["preservedCandidate"], json!(true), "{tag}: {pulled}");
        assert_eq!(item["conflicts"][0]["field"], json!("task"), "{tag}");
        assert_eq!(
            item["conflicts"][0]["remote"],
            json!("<unparseable>"),
            "{tag}: {pulled}"
        );
        assert!(pulled["previewToken"].is_null(), "{tag}: {pulled}");
        assert_eq!(
            fs::read_to_string(&path).expect("file after pull"),
            original,
            "{tag}: task file must stay intact"
        );
        assert!(FileProposalStore::for_project(&project(&root))
            .latest_draft(&token, "TASK-1")
            .expect("draft lookup")
            .is_some());
        let _ = fs::remove_dir_all(&root);
    }
}

/// Review B1 minor: a corrupt current file on disk is unparsed
/// evidence, not a deletion. With no staged event it must report
/// conflicted/unparsed (never deleted or delete-vs-edit), preserve
/// the candidate and write nothing, whether or not local changed.
#[test]
fn b1_minor_corrupt_current_file_is_unparsed_not_deleted() {
    for (tag, edit) in [
        (
            "unchanged",
            ChangeEdit {
                title: Some("Alpha".to_string()),
                ..ChangeEdit::default()
            },
        ),
        (
            "changed",
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        ),
    ] {
        let root = unique_project(&format!("b1-minor-{tag}"));
        let path = write_task(&root, "TASK-1", "Alpha");
        let (token, _) = preview(&root, vec![("TASK-1".to_string(), edit)]);
        let garbage = "basura sin frontmatter\nel fichero esta corrupto\n";
        fs::write(&path, garbage).expect("corrupt task file");
        let pulled = pull_changes(
            &project(&root),
            &token,
            &binding(&root),
            &[],
            &PreloadedClaims::new(),
            NOW,
            None,
        )
        .expect("pull");
        let item = item(&pulled, "TASK-1");
        assert_eq!(item["outcome"], json!("conflicted"), "{tag}: {pulled}");
        assert_eq!(
            item["conflicts"][0]["remote"],
            json!("<unparseable>"),
            "{tag}: {pulled}"
        );
        assert!(pulled["previewToken"].is_null(), "{tag}: {pulled}");
        assert_eq!(
            fs::read_to_string(&path).expect("file after pull"),
            garbage,
            "{tag}: corrupt file must stay untouched"
        );
        assert!(FileProposalStore::for_project(&project(&root))
            .latest_draft(&token, "TASK-1")
            .expect("draft lookup")
            .is_some());
        let _ = fs::remove_dir_all(&root);
    }
}
