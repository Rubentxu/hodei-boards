//! HDB-390 integration: DOC-5 three-way merge rules with separate
//! local proposal and attributed confirmed decision records.
//!
//! Covers independent comments preserved through a priority conflict,
//! both candidates and their common base retained for divergent
//! priority and delete-versus-edit, cycle rejection and stale
//! revision rejection, and idempotent resolution after a restart.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::task_changes::{
    local_binding, preview_changes, publish_merged_change, pull_changes, resolve_change,
    ChangeEdit, PreloadedClaims, PreviewItemRequest,
};
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::proposals::FileProposalStore;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{sha256_hex, MergeSide, RemoteEvent};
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
        "hodei-boards-hdb390-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&root);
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
        "\"project_name\": \"Merge Resolution Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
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

fn item<'a>(value: &'a Value, task_id: &str) -> &'a Value {
    value["items"]
        .as_array()
        .expect("items array")
        .iter()
        .find(|entry| entry["taskId"] == task_id)
        .unwrap_or_else(|| panic!("no item for {task_id}: {value}"))
}

fn json_files(dir: &Path) -> usize {
    fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| entry.path().extension().and_then(|value| value.to_str()) == Some("json"))
                .count()
        })
        .unwrap_or(0)
}

#[test]
fn ac1_priority_conflict_keeps_comments_and_all_candidates_then_resolves() {
    let root = unique_project("priority");
    write_task(&root, "TASK-1", "Alpha");
    let (token, _) = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                priority: Some("High".to_string()),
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
            priority: Some("Low".to_string()),
            comments_append: vec!["remote note".to_string()],
            comment_author: Some("bob".to_string()),
            ..EditTaskInput::default()
        },
    );
    let remote_revision = file_revision(&root, "TASK-1");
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
    assert_eq!(pulled_item["outcome"], json!("conflicted"), "{pulled}");
    assert_eq!(pulled_item["conflicts"][0]["field"], json!("priority"));
    assert_eq!(pulled_item["conflicts"][0]["kind"], json!("value-diverged"));
    assert_eq!(pulled_item["conflicts"][0]["local"], json!("high"));
    assert_eq!(pulled_item["conflicts"][0]["remote"], json!("low"));
    let conflict_id = pulled_item["conflictId"].as_str().expect("conflict id");
    let store = FileProposalStore::for_project(&project(&root));
    let conflict = store
        .load_conflict(conflict_id)
        .expect("load conflict")
        .expect("conflict stored");
    assert!(conflict.base_content.contains("Alpha"));
    assert!(!conflict.base_content.contains("priority:"));
    assert!(conflict.local_content.contains("priority: high"));
    assert!(conflict.local_content.contains("local note"));
    assert!(conflict.remote_content.as_deref().expect("remote").contains("priority: low"));
    assert!(conflict.remote_content.as_deref().expect("remote").contains("remote note"));
    assert!(!conflict.remote_deleted);

    let mut resolutions = BTreeMap::new();
    resolutions.insert("priority".to_string(), MergeSide::Local);
    let resolved = resolve_change(
        &project(&root),
        &token,
        &binding(&root),
        &resolutions,
        &remote_revision,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("resolve");
    assert_eq!(resolved["outcome"], json!("converged"), "{resolved}");
    let resolved_token = resolved["previewToken"].as_str().expect("resolved token").to_string();
    let decision = &resolved["decisions"][0];
    assert_eq!(decision["actor"], json!("alice"));
    assert_eq!(decision["fields"]["priority"], json!("local"));
    assert_eq!(decision["outcome"], json!("converged"));
    let decision_id = decision["decisionId"].as_str().expect("decision id");
    let stored = store
        .load_resolution(decision_id)
        .expect("load decision")
        .expect("decision stored");
    assert_eq!(stored.actor, "alice");
    assert_eq!(stored.binding.actor, "alice");
    assert_eq!(stored.fields.get("priority").map(String::as_str), Some("local"));
    assert!(stored.base_content.contains("Alpha"));
    assert!(stored.local_content.contains("priority: high"));
    assert!(stored.local_content.contains("local note"));
    assert!(stored.remote_content.as_deref().expect("remote").contains("priority: low"));
    assert!(stored.remote_content.as_deref().expect("remote").contains("remote note"));
    assert_eq!(stored.state, "decided");
    assert_eq!(stored.merged_preview_token.as_deref(), Some(resolved_token.as_str()));

    let published = publish_merged_change(
        &project(&root),
        &resolved_token,
        &binding(&root),
        Some("hdb390-priority"),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish");
    assert_eq!(published["receipt"]["confirmed"], json!(1), "{published}");
    let confirmed = store
        .load_resolution(decision_id)
        .expect("reload")
        .expect("present");
    assert_eq!(confirmed.state, "confirmed");
    assert!(confirmed.confirmed_at_unix.is_some());
    let (task, _) = load(&root, "TASK-1");
    assert_eq!(task.priority.as_deref(), Some("high"));
    let bodies: Vec<&str> = task.comments.iter().map(|comment| comment.body.as_str()).collect();
    assert_eq!(bodies, vec!["base note", "local note", "remote note"]);
    let remote_note = task
        .comments
        .iter()
        .find(|comment| comment.body == "remote note")
        .expect("remote note");
    assert_eq!(remote_note.author.as_deref(), Some("bob"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac1_delete_vs_edit_preserves_base_and_both_candidates() {
    let root = unique_project("delete");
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
    let staged = vec![RemoteEvent::tombstone(1, "TASK-1").expect("tombstone")];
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
    assert_eq!(pulled_item["outcome"], json!("delete-vs-edit"), "{pulled}");
    assert_eq!(pulled_item["conflicts"][0]["kind"], json!("delete-vs-edit"));
    assert_eq!(pulled_item["preservedCandidate"], json!(true));
    let conflict_id = pulled_item["conflictId"].as_str().expect("conflict id");
    let store = FileProposalStore::for_project(&project(&root));
    let conflict = store
        .load_conflict(conflict_id)
        .expect("load conflict")
        .expect("conflict stored");
    assert!(conflict.remote_deleted);
    assert!(conflict.remote_content.is_none());
    assert_eq!(conflict.base_revision, sha256_hex(conflict.base_content.as_bytes()));
    assert_eq!(conflict.local_revision, sha256_hex(conflict.local_content.as_bytes()));
    assert!(conflict.base_content.contains("title: Alpha"));
    assert!(conflict.local_content.contains("title: Beta"));
    assert!(conflict.local_content.contains("local note"));
    assert!(store
        .latest_draft(&token, "TASK-1")
        .expect("draft lookup")
        .expect("candidate preserved")
        .proposed_content
        .contains("title: Beta"));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_dependency_cycle_choice_is_rejected_and_independent_has_no_cycle() {
    let root = unique_project("cycle");
    write_task(&root, "TASK-1", "One");
    write_task(&root, "TASK-2", "Two");
    write_task(&root, "TASK-3", "Three");
    let (token, _) = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                dependencies: Some(vec!["TASK-2".to_string()]),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            dependencies: Some(vec!["TASK-3".to_string()]),
            ..EditTaskInput::default()
        },
    );
    remote_edit(
        &root,
        "TASK-2",
        EditTaskInput {
            dependencies: Some(vec!["TASK-1".to_string()]),
            ..EditTaskInput::default()
        },
    );
    let remote_revision = file_revision(&root, "TASK-1");
    let mut choose_local = BTreeMap::new();
    choose_local.insert("dependencies".to_string(), MergeSide::Local);
    let rejected = resolve_change(
        &project(&root),
        &token,
        &binding(&root),
        &choose_local,
        &remote_revision,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("resolve local");
    let rejected_item = item(&rejected, "TASK-1");
    assert_eq!(rejected_item["outcome"], json!("conflicted"), "{rejected}");
    assert_eq!(rejected_item["conflicts"][0]["kind"], json!("dependency-cycle"));
    assert!(rejected["previewToken"].is_null());
    let (task1, _) = load(&root, "TASK-1");
    assert_eq!(task1.dependencies, vec!["TASK-3".to_string()], "rejected cycle must not write the chosen cyclic value");

    let mut choose_remote = BTreeMap::new();
    choose_remote.insert("dependencies".to_string(), MergeSide::Remote);
    let resolved = resolve_change(
        &project(&root),
        &token,
        &binding(&root),
        &choose_remote,
        &remote_revision,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("resolve remote");
    assert_eq!(resolved["outcome"], json!("converged"), "{resolved}");
    let resolved_token = resolved["previewToken"].as_str().expect("token").to_string();
    let published = publish_merged_change(
        &project(&root),
        &resolved_token,
        &binding(&root),
        Some("hdb390-cycle"),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish");
    assert_eq!(published["receipt"]["confirmed"], json!(1), "{published}");
    let (task1, _) = load(&root, "TASK-1");
    assert_eq!(task1.dependencies, vec!["TASK-3".to_string()]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_stale_revision_rejects_close_and_keeps_decision_unconfirmed() {
    let root = unique_project("stale");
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
    let mut resolutions = BTreeMap::new();
    resolutions.insert("title".to_string(), MergeSide::Local);

    // Resolving against an already stale revision refuses to preview.
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            title: Some("Delta".to_string()),
            ..EditTaskInput::default()
        },
    );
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
    assert_eq!(stale["decisions"], json!([]));
    let (task, _) = load(&root, "TASK-1");
    assert_eq!(task.title, "Delta");

    let delta_revision = file_revision(&root, "TASK-1");
    let resolved = resolve_change(
        &project(&root),
        &token,
        &binding(&root),
        &resolutions,
        &delta_revision,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("resolve");
    let resolved_token = resolved["previewToken"].as_str().expect("token").to_string();
    let decision_id = resolved["decisions"][0]["decisionId"]
        .as_str()
        .expect("decision")
        .to_string();
    // Remote moves again before confirmation: closure with a stale
    // revision is rejected and the decision is not confirmed.
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            title: Some("Epsilon".to_string()),
            ..EditTaskInput::default()
        },
    );
    let published = publish_merged_change(
        &project(&root),
        &resolved_token,
        &binding(&root),
        Some("hdb390-stale"),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish stale");
    assert_eq!(published["receipt"]["rejected"], json!(1), "{published}");
    assert_eq!(published["receipt"]["items"][0]["code"], json!("TASK_CHANGED"));
    let (task, _) = load(&root, "TASK-1");
    assert_eq!(task.title, "Epsilon");
    let store = FileProposalStore::for_project(&project(&root));
    let decision = store
        .load_resolution(&decision_id)
        .expect("load decision")
        .expect("decision present");
    assert_eq!(decision.state, "decided");
    assert!(decision.confirmed_at_unix.is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_resolution_after_restart_is_attributed_idempotent_and_events_not_repeated() {
    let root = unique_project("restart");
    write_task(&root, "TASK-1", "Alpha");
    let (token, _) = preview(
        &root,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                priority: Some("High".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root,
        "TASK-1",
        EditTaskInput {
            priority: Some("Low".to_string()),
            ..EditTaskInput::default()
        },
    );
    let remote_revision = file_revision(&root, "TASK-1");
    let mut resolutions = BTreeMap::new();
    resolutions.insert("priority".to_string(), MergeSide::Local);
    let first = resolve_change(
        &project(&root),
        &token,
        &binding(&root),
        &resolutions,
        &remote_revision,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("first resolve");
    let preview_token = first["previewToken"].as_str().expect("token").to_string();
    let decision_json = first["decisions"][0].clone();
    let decision_id = decision_json["decisionId"].as_str().expect("id").to_string();
    assert_eq!(decision_json["actor"], json!("alice"));
    let store = FileProposalStore::for_project(&project(&root));
    let previews_dir = store.proposals_dir_path().join("previews");
    let resolutions_dir = store.proposals_dir_path().join("resolutions");
    let preview_count = json_files(&previews_dir);
    let decision_count = json_files(&resolutions_dir);
    assert_eq!(decision_count, 1);

    // Simulated restart: a fresh project context and sidecar access.
    let reopened = ProjectContext::open(&root).expect("reopen");
    let reopened_binding = local_binding(&reopened, "alice");
    let second = resolve_change(
        &reopened,
        &token,
        &reopened_binding,
        &resolutions,
        &remote_revision,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("repeat resolve after restart");
    assert_eq!(second["reusedDecision"], json!(true), "{second}");
    assert_eq!(second["previewToken"], json!(preview_token.clone()));
    assert_eq!(second["decisions"][0]["decisionId"], json!(decision_id.clone()));
    assert_eq!(json_files(&previews_dir), preview_count, "no new preview event");
    assert_eq!(json_files(&resolutions_dir), decision_count, "no new decision event");

    let publisher = ProjectContext::open(&root).expect("reopen publish");
    let published = publish_merged_change(
        &publisher,
        &preview_token,
        &reopened_binding,
        Some("hdb390-restart"),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish");
    assert_eq!(published["receipt"]["confirmed"], json!(1), "{published}");
    let operations_dir = store.proposals_dir_path().join("operations");
    let operation_count = json_files(&operations_dir);
    let (_, content_after_first) = load(&root, "TASK-1");
    assert!(content_after_first.contains("priority: high"));

    // Publishing the same resolved preview again after another restart
    // reconciles the stored receipt without repeating writes or events.
    let publisher2 = ProjectContext::open(&root).expect("reopen publish 2");
    let repeat = publish_merged_change(
        &publisher2,
        &preview_token,
        &reopened_binding,
        Some("hdb390-restart"),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("repeat publish");
    assert_eq!(repeat["receipt"]["confirmed"], json!(1), "{repeat}");
    assert_eq!(json_files(&operations_dir), operation_count, "no new operation");
    let (_, content_after_repeat) = load(&root, "TASK-1");
    assert_eq!(content_after_repeat, content_after_first);
    let decision = store
        .load_resolution(&decision_id)
        .expect("load decision")
        .expect("decision present");
    assert_eq!(decision.actor, "alice");
    assert_eq!(decision.state, "confirmed");
    assert_eq!(decision.merged_preview_token.as_deref(), Some(preview_token.as_str()));
    assert!(decision.resulting_revision.is_some());
    let _ = fs::remove_dir_all(&root);
}

fn assert_tombstone_resolution(side: MergeSide, file_absent: bool) {
    let tag = format!(
        "tombstone-{}-{}",
        side.as_str(),
        if file_absent { "absent" } else { "present" }
    );
    let root = unique_project(&tag);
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
    let staged = vec![RemoteEvent::tombstone(1, "TASK-1").expect("tombstone")];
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
    assert_eq!(pulled_item["outcome"], json!("delete-vs-edit"), "{pulled}");
    let expected_remote_revision = pulled_item["currentRevision"]
        .as_str()
        .expect("current revision")
        .to_string();
    let conflict_id = pulled_item["conflictId"]
        .as_str()
        .expect("conflict id")
        .to_string();
    let store = FileProposalStore::for_project(&project(&root));
    let conflict = store
        .load_conflict(&conflict_id)
        .expect("load conflict")
        .expect("conflict stored");
    assert!(conflict.remote_deleted);
    assert!(conflict.remote_content.is_none());
    let (task_before, _) = load(&root, "TASK-1");
    let original_path = task_before.file_path.clone().expect("task path");
    if file_absent {
        fs::remove_file(&original_path).expect("materialize tombstone");
        assert!(!original_path.exists());
    }

    let mut resolutions = BTreeMap::new();
    resolutions.insert("task".to_string(), side);
    let reopened = ProjectContext::open(&root).expect("reopen");
    let reopened_binding = local_binding(&reopened, "alice");
    let resolved = resolve_change(
        &reopened,
        &token,
        &reopened_binding,
        &resolutions,
        &expected_remote_revision,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("resolve tombstone");
    assert_eq!(resolved["outcome"], json!("converged"), "{resolved}");
    let resolved_item = item(&resolved, "TASK-1");
    let expected_outcome = if side == MergeSide::Remote {
        "deleted"
    } else {
        "converged"
    };
    assert_eq!(
        resolved_item["outcome"],
        json!(expected_outcome),
        "{resolved}"
    );
    assert_eq!(
        resolved_item["conflictId"],
        json!(conflict_id.clone()),
        "{resolved}"
    );
    let preview_token = resolved["previewToken"]
        .as_str()
        .expect("preview token")
        .to_string();
    let decision_json = &resolved["decisions"][0];
    assert_eq!(decision_json["actor"], json!("alice"));
    assert_eq!(decision_json["fields"]["task"], json!(side.as_str()));
    assert_eq!(decision_json["remoteDeleted"], json!(true));
    assert_eq!(decision_json["remoteContent"], json!(null));
    assert_eq!(decision_json["remoteRevision"], json!(null));
    assert_eq!(decision_json["conflictId"], json!(conflict_id.clone()));
    assert_eq!(
        decision_json["mergedPreviewToken"],
        json!(preview_token.clone())
    );
    let decision_id = decision_json["decisionId"]
        .as_str()
        .expect("decision id")
        .to_string();
    let stored = store
        .load_resolution(&decision_id)
        .expect("load decision")
        .expect("decision stored");
    assert_eq!(stored.actor, "alice");
    assert_eq!(stored.state, "decided");
    assert_eq!(stored.outcome, expected_outcome);
    assert!(stored.remote_deleted);
    assert!(stored.remote_content.is_none());
    assert!(stored.remote_revision.is_none());
    assert_eq!(stored.conflict_id.as_deref(), Some(conflict_id.as_str()));
    assert!(stored.base_content.contains("title: Alpha"));
    assert!(stored.local_content.contains("title: Beta"));
    assert!(stored.local_content.contains("local note"));
    assert_eq!(
        stored.merged_preview_token.as_deref(),
        Some(preview_token.as_str())
    );
    let merged_preview = store
        .load_preview(&preview_token)
        .expect("load merged preview")
        .expect("merged preview stored");
    assert_eq!(merged_preview.items.len(), 1);
    let action = merged_preview.items[0]
        .edit
        .get("mergeAction")
        .and_then(Value::as_str);
    if side == MergeSide::Remote {
        assert_eq!(action, Some("delete"));
    } else if file_absent {
        assert_eq!(action, Some("restore"));
    } else {
        assert_eq!(action, None);
    }

    // Repeating the same decision after a restart reuses the stored
    // decision and preview without minting another event, including
    // when the task file is absent (tombstone materialized).
    let previews_dir = store.proposals_dir_path().join("previews");
    let resolutions_dir = store.proposals_dir_path().join("resolutions");
    let preview_count = json_files(&previews_dir);
    let decision_count = json_files(&resolutions_dir);
    assert_eq!(decision_count, 1);
    let reopened2 = ProjectContext::open(&root).expect("reopen repeat");
    let binding2 = local_binding(&reopened2, "alice");
    let repeated = resolve_change(
        &reopened2,
        &token,
        &binding2,
        &resolutions,
        &expected_remote_revision,
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("repeat resolve");
    assert_eq!(repeated["reusedDecision"], json!(true), "{repeated}");
    assert_eq!(repeated["previewToken"], json!(preview_token.clone()));
    assert_eq!(
        repeated["decisions"][0]["decisionId"],
        json!(decision_id.clone())
    );
    assert_eq!(json_files(&previews_dir), preview_count);
    assert_eq!(json_files(&resolutions_dir), decision_count);

    let batch = format!("hdb390-{tag}");
    let publisher = ProjectContext::open(&root).expect("reopen publish");
    let publisher_binding = local_binding(&publisher, "alice");
    let published = publish_merged_change(
        &publisher,
        &preview_token,
        &publisher_binding,
        Some(&batch),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish tombstone resolution");
    assert_eq!(published["receipt"]["confirmed"], json!(1), "{published}");
    let receipt_resulting = published["receipt"]["items"][0]["resultingRevision"]
        .as_str()
        .expect("receipt resulting revision")
        .to_string();
    if side == MergeSide::Remote {
        assert!(
            !original_path.exists(),
            "remote resolution must remove the local file"
        );
        assert!(
            task::load_tasks(&project(&root))
                .expect("load tasks")
                .is_empty(),
            "remote resolution must not impose the local edit"
        );
    } else {
        let (task, content) = load(&root, "TASK-1");
        assert_eq!(task.title, "Beta");
        assert!(content.contains("title: Beta"), "{content}");
        assert!(content.contains("local note"), "{content}");
    }
    let confirmed = store
        .load_resolution(&decision_id)
        .expect("reload decision")
        .expect("confirmed decision");
    assert_eq!(confirmed.state, "confirmed");
    assert!(confirmed.confirmed_at_unix.is_some());
    assert_eq!(
        confirmed.resulting_revision.as_deref(),
        Some(receipt_resulting.as_str())
    );

    // Replaying publication after another restart reconciles the
    // stored receipt without repeating writes, operations or events.
    let operations_dir = store.proposals_dir_path().join("operations");
    let operation_count = json_files(&operations_dir);
    let replay = ProjectContext::open(&root).expect("reopen replay");
    let replay_binding = local_binding(&replay, "alice");
    let repeated_publish = publish_merged_change(
        &replay,
        &preview_token,
        &replay_binding,
        Some(&batch),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("repeat publish");
    assert_eq!(
        repeated_publish["receipt"]["confirmed"],
        json!(1),
        "{repeated_publish}"
    );
    assert_eq!(json_files(&operations_dir), operation_count);
    let confirmed_again = store
        .load_resolution(&decision_id)
        .expect("reload decision again")
        .expect("decision still present");
    assert_eq!(confirmed_again.state, "confirmed");
    if side == MergeSide::Remote {
        assert!(!original_path.exists());
    } else {
        let (task, _) = load(&root, "TASK-1");
        assert_eq!(task.title, "Beta");
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac2_tombstone_resolution_while_file_present_covers_both_sides() {
    for side in [MergeSide::Remote, MergeSide::Local] {
        assert_tombstone_resolution(side, false);
    }
}

#[test]
fn ac2_tombstone_resolution_when_file_absent_covers_both_sides() {
    for side in [MergeSide::Remote, MergeSide::Local] {
        assert_tombstone_resolution(side, true);
    }
}
