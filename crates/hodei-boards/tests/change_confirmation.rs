//! HDB-136 integration: direct apply (`apply_change`) and merged
//! publish (`publish_merged_change`) share one confirmation runner,
//! so the same proposal conserves revisions and terminal states
//! through both paths, a stale revision produces no effect through
//! either, and resuming after an interruption (effect written,
//! receipt lost) reuses prior receipts without duplicating writes.
//! The merged path keeps its dependent-conflict semantics: a
//! dependency-cycle item is retained at preview time while the
//! remaining batch closes partially and resumes idempotently.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::task_changes::{
    apply_change, local_binding, preview_changes, publish_merged_change, pull_changes, ChangeEdit,
    PreloadedClaims, PreviewItemRequest,
};
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::proposals::{
    FileProposalStore, StoredOperation, PROPOSALS_SCHEMA_VERSION,
};
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{item_operation_id, ProposalBinding};
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);
const NOW: i64 = 1_800_000_000;
const BATCH: &str = "hdb136-batch";

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb136-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Change Confirmation Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, title: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write task");
    path
}

fn project(root: &Path) -> ProjectContext {
    ProjectContext::open(root).expect("project")
}

fn binding(root: &Path) -> ProposalBinding {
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

fn title_edit(title: &str) -> ChangeEdit {
    ChangeEdit {
        title: Some(title.to_string()),
        ..ChangeEdit::default()
    }
}

/// One-line projection of a batch receipt: the terminal state and
/// revisions every path must conserve. Operation-scoped receipt ids
/// are compared separately where identity matters.
fn summary(result: &Value) -> Value {
    let items: Vec<Value> = result["receipt"]["items"]
        .as_array()
        .expect("receipt items")
        .iter()
        .map(|entry| {
            json!({
                "taskId": entry["taskId"],
                "state": entry["state"],
                "code": entry["code"],
                "resultingRevision": entry["resultingRevision"],
                "reconciled": entry["reconciled"],
            })
        })
        .collect();
    json!({
        "confirmed": result["receipt"]["confirmed"],
        "rejected": result["receipt"]["rejected"],
        "failed": result["receipt"]["failed"],
        "indeterminate": result["receipt"]["indeterminate"],
        "items": items,
        "conflictTasks": result["conflicts"]
            .as_array()
            .map(|conflicts| conflicts
                .iter()
                .map(|conflict| conflict["taskId"].clone())
                .collect::<Vec<_>>())
            .unwrap_or_default(),
    })
}

fn receipt_ids(result: &Value) -> Vec<Value> {
    result["receipt"]["items"]
        .as_array()
        .expect("receipt items")
        .iter()
        .map(|entry| entry["receiptId"].clone())
        .collect()
}

fn receipt_item<'a>(result: &'a Value, task_id: &str) -> &'a Value {
    result["receipt"]["items"]
        .as_array()
        .expect("receipt items")
        .iter()
        .find(|entry| entry["taskId"] == task_id)
        .unwrap_or_else(|| panic!("no receipt item for {task_id}: {result}"))
}

fn batch_items<'a>(value: &'a Value, task_id: &str) -> &'a Value {
    value["items"]
        .as_array()
        .expect("items array")
        .iter()
        .find(|entry| entry["taskId"] == task_id)
        .unwrap_or_else(|| panic!("no item for {task_id}: {value}"))
}

fn twin_projects(tag: &str) -> (PathBuf, PathBuf) {
    let apply_root = unique_project(&format!("{tag}-apply"));
    let publish_root = unique_project(&format!("{tag}-publish"));
    for root in [&apply_root, &publish_root] {
        write_task(root, "TASK-1", "Alpha");
        write_task(root, "TASK-2", "Beta");
    }
    (apply_root, publish_root)
}

#[test]
fn same_proposal_conserves_revisions_and_terminals_through_both_paths() {
    let (apply_root, publish_root) = twin_projects("equiv");
    // Title-only edits: appended comments take a wall-clock stamp
    // in the shared pipeline, which would make twin comparisons
    // depend on the minute boundary instead of the confirmation.
    let items = || {
        vec![
            ("TASK-1".to_string(), title_edit("Alpha New")),
            ("TASK-2".to_string(), title_edit("Beta New")),
        ]
    };
    let (apply_token, apply_preview) = preview(&apply_root, items());
    let (publish_token, publish_preview) = preview(&publish_root, items());
    assert_eq!(
        apply_preview["items"], publish_preview["items"],
        "identical twins must mint identical preview items"
    );

    let applied = apply_change(
        &project(&apply_root),
        &apply_token,
        &binding(&apply_root),
        Some(BATCH),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("apply");
    let published = publish_merged_change(
        &project(&publish_root),
        &publish_token,
        &binding(&publish_root),
        Some(BATCH),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish");

    assert_eq!(
        summary(&applied),
        summary(&published),
        "{applied} vs {published}"
    );
    assert_eq!(published["receipt"]["confirmed"], json!(2), "{published}");
    for (root, result, previewed) in [
        (&apply_root, &applied, &apply_preview),
        (&publish_root, &published, &publish_preview),
    ] {
        for task_id in ["TASK-1", "TASK-2"] {
            let entry = receipt_item(result, task_id);
            assert_eq!(entry["state"], json!("confirmed"), "{result}");
            assert_eq!(
                entry["resultingRevision"],
                batch_items(previewed, task_id)["proposedRevision"],
                "{result}"
            );
            let (task, content) = load(root, task_id);
            assert!(content.contains("title: "), "{content}");
            let _ = task;
        }
    }
    // Both paths landed byte-identical documents.
    for task_id in ["TASK-1", "TASK-2"] {
        assert_eq!(
            load(&apply_root, task_id).1,
            load(&publish_root, task_id).1,
            "file bytes diverge for {task_id}"
        );
    }
    let _ = fs::remove_dir_all(&apply_root);
    let _ = fs::remove_dir_all(&publish_root);
}

#[test]
fn stale_revision_produces_no_effect_through_either_path() {
    let (apply_root, publish_root) = twin_projects("stale");
    let items = || {
        vec![
            ("TASK-1".to_string(), title_edit("Alpha New")),
            ("TASK-2".to_string(), title_edit("Beta New")),
        ]
    };
    let (apply_token, _) = preview(&apply_root, items());
    let (publish_token, _) = preview(&publish_root, items());
    for root in [&apply_root, &publish_root] {
        remote_edit(
            root,
            "TASK-1",
            EditTaskInput {
                title: Some("External Alpha".to_string()),
                ..EditTaskInput::default()
            },
        );
    }
    let external_apply = load(&apply_root, "TASK-1").1;
    let external_publish = load(&publish_root, "TASK-1").1;

    let applied = apply_change(
        &project(&apply_root),
        &apply_token,
        &binding(&apply_root),
        Some(BATCH),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("apply");
    let published = publish_merged_change(
        &project(&publish_root),
        &publish_token,
        &binding(&publish_root),
        Some(BATCH),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish");

    assert_eq!(
        summary(&applied),
        summary(&published),
        "{applied} vs {published}"
    );
    for (root, result, token, external) in [
        (&apply_root, &applied, &apply_token, &external_apply),
        (&publish_root, &published, &publish_token, &external_publish),
    ] {
        let stale = receipt_item(result, "TASK-1");
        assert_eq!(stale["state"], json!("rejected"), "{result}");
        assert_eq!(stale["code"], json!("TASK_CHANGED"), "{result}");
        assert!(stale["resultingRevision"].is_null(), "{result}");
        assert_eq!(
            receipt_item(result, "TASK-2")["state"],
            json!("confirmed"),
            "{result}"
        );
        assert_eq!(result["conflicts"].as_array().expect("conflicts").len(), 1);
        assert_eq!(result["conflicts"][0]["taskId"], json!("TASK-1"));
        assert_eq!(
            result["conflicts"][0]["preservedCandidate"],
            json!(true),
            "{result}"
        );
        // The stale item wrote nothing: the external bytes survive.
        assert_eq!(
            &load(root, "TASK-1").1,
            external,
            "stale path overwrote TASK-1"
        );
        assert!(load(root, "TASK-2").1.contains("title: Beta New"));
        let store = FileProposalStore::for_project(&project(root));
        let draft = store
            .latest_draft(token, "TASK-1")
            .expect("draft lookup")
            .expect("stale candidate preserved");
        assert!(draft.proposed_content.contains("title: Alpha New"));
    }
    let _ = fs::remove_dir_all(&apply_root);
    let _ = fs::remove_dir_all(&publish_root);
}

/// Seeds the lost-response interruption: TASK-1's operation is
/// recorded as prepared and its file already holds the proposed
/// bytes, but no receipt was persisted.
fn seed_interruption(root: &Path, token: &str, previewed: &Value) -> String {
    let store = FileProposalStore::for_project(&project(root));
    let stored = store
        .load_preview(token)
        .expect("load preview")
        .expect("preview present");
    let item = &stored.items[0];
    let op_id = item_operation_id(BATCH, "TASK-1", &item.expected_revision);
    store
        .save_operation(&StoredOperation {
            schema_version: PROPOSALS_SCHEMA_VERSION,
            operation_id: op_id.clone(),
            batch_id: BATCH.to_string(),
            token: token.to_string(),
            binding: stored.binding.clone(),
            task_id: "TASK-1".to_string(),
            expected_revision: item.expected_revision.clone(),
            proposed_revision: item.proposed_revision.clone().expect("proposed revision"),
            edit: item.edit.clone(),
            proposed_content: item.proposed_content.clone(),
            state: "prepared".to_string(),
            receipt: None,
            updated_at_unix: 100,
        })
        .expect("seed prepared operation");
    let proposed = batch_items(previewed, "TASK-1")["proposed"]
        .as_str()
        .expect("proposed content")
        .to_string();
    let (task, _) = load(root, "TASK-1");
    let path = task.file_path.expect("task path");
    fs::write(&path, &proposed).expect("simulate completed write with lost response");
    op_id
}

#[test]
fn interruption_after_effect_resumes_without_duplicating_through_either_path() {
    let (apply_root, publish_root) = twin_projects("resume");
    let items = || {
        vec![
            ("TASK-1".to_string(), title_edit("Alpha New")),
            ("TASK-2".to_string(), title_edit("Beta New")),
        ]
    };
    let (apply_token, apply_preview) = preview(&apply_root, items());
    let (publish_token, publish_preview) = preview(&publish_root, items());
    let apply_op = seed_interruption(&apply_root, &apply_token, &apply_preview);
    let publish_op = seed_interruption(&publish_root, &publish_token, &publish_preview);

    let applied = apply_change(
        &project(&apply_root),
        &apply_token,
        &binding(&apply_root),
        Some(BATCH),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("apply resume");
    let published = publish_merged_change(
        &project(&publish_root),
        &publish_token,
        &binding(&publish_root),
        Some(BATCH),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish resume");

    assert_eq!(
        summary(&applied),
        summary(&published),
        "{applied} vs {published}"
    );
    for (root, result, previewed, token, op_id, via_apply) in [
        (
            &apply_root,
            &applied,
            &apply_preview,
            &apply_token,
            &apply_op,
            true,
        ),
        (
            &publish_root,
            &published,
            &publish_preview,
            &publish_token,
            &publish_op,
            false,
        ),
    ] {
        let resumed = receipt_item(result, "TASK-1");
        assert_eq!(resumed["state"], json!("confirmed"), "{result}");
        assert_eq!(resumed["reconciled"], json!(true), "{result}");
        assert_eq!(
            resumed["resultingRevision"],
            batch_items(previewed, "TASK-1")["proposedRevision"]
        );
        assert_eq!(receipt_item(result, "TASK-2")["state"], json!("confirmed"));
        assert_eq!(
            receipt_item(result, "TASK-2")["resultingRevision"],
            batch_items(previewed, "TASK-2")["proposedRevision"]
        );
        // The interrupted effect is observed, never repeated: the
        // file still holds exactly the seeded proposed bytes.
        let content = load(root, "TASK-1").1;
        assert_eq!(
            content,
            batch_items(previewed, "TASK-1")["proposed"]
                .as_str()
                .expect("proposed"),
            "resume rewrote the interrupted effect"
        );
        let store = FileProposalStore::for_project(&project(root));
        let operation = store
            .load_operation(op_id)
            .expect("load")
            .expect("operation present");
        assert_eq!(operation.state, "done");
        let prior_receipt = operation.receipt.clone().expect("persisted receipt");
        assert_eq!(
            prior_receipt.receipt_id.as_deref(),
            resumed["receiptId"].as_str()
        );

        // A second resume reuses both receipts byte-for-byte: files
        // and the stored operation record stay untouched.
        let before1 = load(root, "TASK-1").1;
        let before2 = load(root, "TASK-2").1;
        let again = if via_apply {
            apply_change(
                &project(root),
                token,
                &binding(root),
                Some(BATCH),
                &PreloadedClaims::new(),
                NOW,
                None,
            )
            .expect("apply second resume")
        } else {
            publish_merged_change(
                &project(root),
                token,
                &binding(root),
                Some(BATCH),
                &PreloadedClaims::new(),
                NOW,
                None,
            )
            .expect("publish second resume")
        };
        assert_eq!(receipt_ids(&again), receipt_ids(result), "{again}");
        assert_eq!(summary(&again), summary(result), "{again}");
        assert_eq!(load(root, "TASK-1").1, before1);
        assert_eq!(load(root, "TASK-2").1, before2);
        let operation_after = store
            .load_operation(op_id)
            .expect("load")
            .expect("operation present");
        assert_eq!(operation_after.state, "done");
        assert_eq!(
            operation_after.updated_at_unix, operation.updated_at_unix,
            "prior receipt must be conserved intact on resume"
        );
        assert_eq!(
            operation_after.receipt.expect("receipt").receipt_id,
            prior_receipt.receipt_id
        );
    }
    let _ = fs::remove_dir_all(&apply_root);
    let _ = fs::remove_dir_all(&publish_root);
}

/// The specific HDB-136 scenario on the merged path, pinned before
/// and after the extraction: a merged dependency cycle retains
/// only its task at preview time, the surviving batch then closes
/// partially (one item confirmed, one stale item rejected with its
/// candidate preserved), and resuming the same publish batch
/// reuses the confirmed receipt without touching any file.
#[test]
fn partial_close_cycle_and_resume_on_merged_path() {
    let root = unique_project("partial-cycle");
    for (id, title) in [
        ("TASK-1", "One"),
        ("TASK-2", "Two"),
        ("TASK-3", "Three"),
        ("TASK-4", "Four"),
    ] {
        write_task(&root, id, title);
    }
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
            ("TASK-3".to_string(), title_edit("Three Local")),
            ("TASK-4".to_string(), title_edit("Four Local")),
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
    let cyclic = batch_items(&pulled, "TASK-2");
    assert_eq!(cyclic["outcome"], json!("conflicted"), "{pulled}");
    assert_eq!(cyclic["conflicts"][0]["field"], json!("dependencies"));
    assert_eq!(cyclic["conflicts"][0]["kind"], json!("dependency-cycle"));
    assert_eq!(
        batch_items(&pulled, "TASK-3")["outcome"],
        json!("converged")
    );
    assert_eq!(
        batch_items(&pulled, "TASK-4")["outcome"],
        json!("converged")
    );
    let merged_token = pulled["previewToken"]
        .as_str()
        .expect("merged preview token")
        .to_string();
    let merged_items = pulled["preview"]["items"].as_array().expect("merged items");
    assert_eq!(merged_items.len(), 2, "{pulled}");
    assert!(merged_items.iter().all(|item| item["taskId"] != "TASK-2"));

    // TASK-4 moves again between merge and publish: partial close.
    remote_edit(
        &root,
        "TASK-4",
        EditTaskInput {
            title: Some("External Four".to_string()),
            ..EditTaskInput::default()
        },
    );
    let published = publish_merged_change(
        &project(&root),
        &merged_token,
        &binding(&root),
        Some(BATCH),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("publish");
    assert_eq!(published["receipt"]["confirmed"], json!(1), "{published}");
    assert_eq!(published["receipt"]["rejected"], json!(1), "{published}");
    let confirmed_three = receipt_item(&published, "TASK-3");
    assert_eq!(confirmed_three["state"], json!("confirmed"), "{published}");
    let three_receipt_id = confirmed_three["receiptId"].clone();
    assert!(three_receipt_id.is_string(), "{published}");
    let stale_four = receipt_item(&published, "TASK-4");
    assert_eq!(stale_four["state"], json!("rejected"), "{published}");
    assert_eq!(stale_four["code"], json!("TASK_CHANGED"), "{published}");
    assert_eq!(published["conflicts"][0]["taskId"], json!("TASK-4"));
    assert_eq!(
        published["conflicts"][0]["preservedCandidate"],
        json!(true),
        "{published}"
    );

    assert_eq!(load(&root, "TASK-3").0.title, "Three Local");
    assert_eq!(load(&root, "TASK-4").0.title, "External Four");
    assert!(load(&root, "TASK-2").0.dependencies.is_empty());
    assert_eq!(
        load(&root, "TASK-1").0.dependencies,
        vec!["TASK-2".to_string()]
    );
    let store = FileProposalStore::for_project(&project(&root));
    let draft = store
        .latest_draft(&merged_token, "TASK-4")
        .expect("draft lookup")
        .expect("stale merged candidate preserved");
    assert!(draft.proposed_content.contains("title: Four Local"));

    // Resume the same batch: the confirmed receipt is reused and
    // the rejected item stays rejected without any file moving.
    let before: Vec<String> = ["TASK-1", "TASK-2", "TASK-3", "TASK-4"]
        .iter()
        .map(|id| load(&root, id).1)
        .collect();
    let resumed = publish_merged_change(
        &project(&root),
        &merged_token,
        &binding(&root),
        Some(BATCH),
        &PreloadedClaims::new(),
        NOW,
        None,
    )
    .expect("resume publish");
    assert_eq!(
        receipt_item(&resumed, "TASK-3")["receiptId"],
        three_receipt_id,
        "{resumed}"
    );
    assert_eq!(
        receipt_item(&resumed, "TASK-3")["state"],
        json!("confirmed"),
        "{resumed}"
    );
    assert_eq!(
        receipt_item(&resumed, "TASK-4")["state"],
        json!("rejected"),
        "{resumed}"
    );
    assert_eq!(
        receipt_item(&resumed, "TASK-4")["code"],
        json!("TASK_CHANGED"),
        "{resumed}"
    );
    let after: Vec<String> = ["TASK-1", "TASK-2", "TASK-3", "TASK-4"]
        .iter()
        .map(|id| load(&root, id).1)
        .collect();
    assert_eq!(before, after, "resume must not rewrite any file");
    let _ = fs::remove_dir_all(&root);
}
