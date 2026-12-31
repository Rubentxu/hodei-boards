//! HDB-351: due_date/milestone as tri-state `Patch<T>`
//! (Keep/Set/Clear) across surfaces.
//!
//! Characterization before the refactor (pinned by a probe run
//! on the pre-change code): in the proposal surface, an edit
//! carrying both a value and its clear flag (`dueDate` +
//! `clearDueDate:true`, likewise milestone) was accepted with
//! HTTP 200 and the clear flag silently won in `to_edit_input`.
//! The CLI direct edit already refused the same combination, and
//! MCP/GUI direct edits cannot express it (clear is a single
//! null), so no in-repo consumer depended on the precedence.
//!
//! Adopted policy: the legacy wire pair is converted to one
//! `Patch` exactly once at the `ChangeEdit` decode border, and a
//! contradictory pair is rejected there with an explicit error.
//! In Rust the contradiction is unrepresentable. The same
//! validated patch feeds preview, plan simulation and both apply
//! paths; persistence keeps its task lock and revision check, so
//! a stale revision never alters the file on any surface. The
//! HTTP change endpoints below are the wire the generated SDK
//! `ChangeEditInput` type describes.

use hodei_boards::task_changes::{
    apply_plan, local_binding, simulate_plan, ChangeEdit, FileClaimSource, PlanItemRequest,
};
use hodei_boards_backlog::mutate::Patch;

use super::*;

fn write_dated_task(root: &Path, id: &str, title: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\ndue_date: '2026-01-15'\nmilestone: Release\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n"
    );
    fs::write(&path, content).expect("write dated task");
    path
}

fn file_bytes(path: &Path) -> Vec<u8> {
    fs::read(path).expect("read task bytes")
}

#[test]
fn patch_wire_conversion_validates_legacy_pairs_once() {
    use hodei_boards::task_changes::ChangeEdit as Edit;

    let kept: Edit = serde_json::from_value(json!({ "title": "x" })).expect("keep");
    assert_eq!(kept.due_date, Patch::Keep);
    assert_eq!(kept.milestone, Patch::Keep);

    let set: Edit =
        serde_json::from_value(json!({ "dueDate": "2026-02-01", "milestone": "Other" }))
            .expect("set");
    assert_eq!(set.due_date, Patch::Set("2026-02-01".to_string()));
    assert_eq!(set.milestone, Patch::Set("Other".to_string()));

    let cleared: Edit =
        serde_json::from_value(json!({ "clearDueDate": true, "clearMilestone": true }))
            .expect("clear");
    assert_eq!(cleared.due_date, Patch::Clear);
    assert_eq!(cleared.milestone, Patch::Clear);

    for contradictory in [
        json!({ "dueDate": "2026-02-01", "clearDueDate": true }),
        json!({ "milestone": "Other", "clearMilestone": true }),
    ] {
        let error = serde_json::from_value::<Edit>(contradictory.clone())
            .expect_err("contradictory pair must be rejected at the border");
        let message = error.to_string();
        assert!(
            message.contains("Cannot use") && message.contains("together"),
            "contradiction {contradictory} error must explain itself: {message}"
        );
    }

    // Serialization keeps the legacy wire pair, so stored previews
    // and plans written before the refactor stay readable.
    let wire = serde_json::to_value(&cleared).expect("serialize clear");
    assert_eq!(wire["clearDueDate"], json!(true));
    assert_eq!(wire["clearMilestone"], json!(true));
    let roundtrip: Edit = serde_json::from_value(wire).expect("roundtrip");
    assert_eq!(roundtrip.due_date, Patch::Clear);
}

#[tokio::test(flavor = "multi_thread")]
async fn patch_matrix_proposal_http_keep_set_clear() {
    let root = unique_project("hdb351http");
    write_dated_task(&root, "TASK-1", "Alpha");
    write_dated_task(&root, "TASK-2", "Beta");
    write_dated_task(&root, "TASK-3", "Gamma");
    let app = local_router(state_for(&root));

    // Keep: a title-only edit preserves due_date and milestone.
    let (status, preview) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([{ "taskId": "TASK-1", "edit": { "title": "Alpha Kept" } }]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let token = preview["token"].as_str().expect("token").to_string();
    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(applied["receipt"]["confirmed"], json!(1), "{applied}");
    let text = read_task_text(&root, "TASK-1");
    assert!(text.contains("due_date: '2026-01-15'"), "{text}");
    assert!(text.contains("milestone: Release"), "{text}");

    // Set: explicit values replace both fields.
    let (_status, applied) = preview_and_apply(
        &app,
        "TASK-2",
        json!({ "dueDate": "2026-02-01", "milestone": "Other" }),
    )
    .await;
    assert_eq!(applied["receipt"]["confirmed"], json!(1), "{applied}");
    let text = read_task_text(&root, "TASK-2");
    assert!(text.contains("due_date: '2026-02-01'"), "{text}");
    assert!(text.contains("milestone: Other"), "{text}");

    // Clear: the legacy clear flags remove both fields.
    let (_status, applied) = preview_and_apply(
        &app,
        "TASK-3",
        json!({ "clearDueDate": true, "clearMilestone": true }),
    )
    .await;
    assert_eq!(applied["receipt"]["confirmed"], json!(1), "{applied}");
    let text = read_task_text(&root, "TASK-3");
    assert!(!text.contains("due_date:"), "{text}");
    assert!(!text.contains("milestone:"), "{text}");

    let _ = fs::remove_dir_all(&root);
}

async fn preview_and_apply(app: &axum::Router, task_id: &str, edit: Value) -> (StatusCode, Value) {
    let (status, preview) = call(
        app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([{ "taskId": task_id, "edit": edit }]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let token = preview["token"].as_str().expect("token").to_string();
    call(
        app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token })),
    )
    .await
}

#[tokio::test(flavor = "multi_thread")]
async fn patch_matrix_contradiction_rejected_on_proposal_http() {
    let root = unique_project("hdb351contra");
    let path = write_dated_task(&root, "TASK-1", "Alpha");
    let before = file_bytes(&path);
    let app = local_router(state_for(&root));

    for (edit, needle) in [
        (
            json!({ "dueDate": "2026-02-01", "clearDueDate": true }),
            "clearDueDate",
        ),
        (
            json!({ "milestone": "Other", "clearMilestone": true }),
            "clearMilestone",
        ),
    ] {
        let (status, body) = call(
            &app,
            "POST",
            "/api/tasks/changes/preview",
            Some(preview_body(
                "alice",
                json!([{ "taskId": "TASK-1", "edit": edit }]),
            )),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(
            body.to_string().contains(needle),
            "rejection must name the contradictory pair: {body}"
        );
        assert_eq!(
            file_bytes(&path),
            before,
            "a rejected contradictory edit must not touch the file"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn patch_matrix_cli_direct_edit() {
    let root = unique_project("hdb351cli");
    let set_path = write_dated_task(&root, "TASK-1", "Alpha");
    let clear_path = write_dated_task(&root, "TASK-2", "Beta");
    let keep_path = write_dated_task(&root, "TASK-3", "Gamma");
    let contra_path = write_dated_task(&root, "TASK-4", "Delta");
    let contra_before = file_bytes(&contra_path);

    let set = run_cli(
        &root,
        &[
            "task", "edit", "TASK-1", "--due-date", "2026-02-01", "--milestone", "Other",
        ],
    );
    assert!(
        set.status.success(),
        "cli set failed: {}",
        String::from_utf8_lossy(&set.stderr)
    );
    let text = fs::read_to_string(&set_path).expect("read set task");
    assert!(text.contains("due_date: '2026-02-01'"), "{text}");
    assert!(text.contains("milestone: Other"), "{text}");

    let cleared = run_cli(
        &root,
        &["task", "edit", "TASK-2", "--clear-due-date", "--clear-milestone"],
    );
    assert!(
        cleared.status.success(),
        "cli clear failed: {}",
        String::from_utf8_lossy(&cleared.stderr)
    );
    let text = fs::read_to_string(&clear_path).expect("read clear task");
    assert!(!text.contains("due_date:"), "{text}");
    assert!(!text.contains("milestone:"), "{text}");

    let kept = run_cli(&root, &["task", "edit", "TASK-3", "--title", "Gamma Kept"]);
    assert!(
        kept.status.success(),
        "cli keep failed: {}",
        String::from_utf8_lossy(&kept.stderr)
    );
    // Renaming the title moves the file; resolve it by id again.
    let _ = keep_path;
    let text = fs::read_to_string(task_path(&root, "TASK-3").expect("renamed path"))
        .expect("read keep task");
    assert!(text.contains("due_date: '2026-01-15'"), "{text}");
    assert!(text.contains("milestone: Release"), "{text}");

    for args in [
        vec![
            "task", "edit", "TASK-4", "--due-date", "2026-02-01", "--clear-due-date",
        ],
        vec![
            "task", "edit", "TASK-4", "--milestone", "Other", "--clear-milestone",
        ],
    ] {
        let refused = run_cli(&root, &args);
        assert!(!refused.status.success(), "contradiction must fail: {args:?}");
        assert_eq!(
            file_bytes(&contra_path),
            contra_before,
            "a refused CLI contradiction must not touch the file"
        );
    }

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread")]
async fn patch_matrix_gui_put_task_and_stale_revision() {
    let root = unique_project("hdb351gui");
    write_dated_task(&root, "TASK-1", "Alpha");
    write_dated_task(&root, "TASK-2", "Beta");
    write_dated_task(&root, "TASK-3", "Gamma");
    let app = local_router(state_for(&root));

    // Value sets (GUI speaks one key per field: no contradiction).
    let (status, body) = call(
        &app,
        "PUT",
        "/api/tasks/TASK-1",
        Some(json!({ "dueDate": "2026-02-01", "milestone": "Other" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let text = read_task_text(&root, "TASK-1");
    assert!(text.contains("due_date: '2026-02-01'"), "{text}");
    assert!(text.contains("milestone: Other"), "{text}");

    // Omission keeps.
    let (status, body) = call(
        &app,
        "PUT",
        "/api/tasks/TASK-2",
        Some(json!({ "title": "Beta Kept" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let text = read_task_text(&root, "TASK-2");
    assert!(text.contains("due_date: '2026-01-15'"), "{text}");
    assert!(text.contains("milestone: Release"), "{text}");

    // Null clears.
    let (status, body) = call(
        &app,
        "PUT",
        "/api/tasks/TASK-3",
        Some(json!({ "dueDate": null, "milestone": null })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let text = read_task_text(&root, "TASK-3");
    assert!(!text.contains("due_date:"), "{text}");
    assert!(!text.contains("milestone:"), "{text}");

    // A stale expected revision refuses and leaves the file alone.
    let stale_path = task_path(&root, "TASK-1").expect("path");
    let before = file_bytes(&stale_path);
    let (status, body) = call(
        &app,
        "PUT",
        "/api/tasks/TASK-1",
        Some(json!({
            "dueDate": "2026-03-01",
            "expectedRevision": "0".repeat(64)
        })),
    )
    .await;
    assert!(!status.is_success(), "stale revision must refuse: {body}");
    assert_eq!(
        file_bytes(&stale_path),
        before,
        "a stale GUI edit must not alter the file"
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread")]
async fn patch_matrix_stale_proposal_apply_preserves_file() {
    let root = unique_project("hdb351stale");
    let path = write_dated_task(&root, "TASK-1", "Alpha");
    let app = local_router(state_for(&root));

    let (status, preview) = call(
        &app,
        "POST",
        "/api/tasks/changes/preview",
        Some(preview_body(
            "alice",
            json!([{ "taskId": "TASK-1", "edit": { "dueDate": "2026-02-01" } }]),
        )),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    let token = preview["token"].as_str().expect("token").to_string();

    // External writer moves the file after the preview.
    let mut external = fs::read_to_string(&path).expect("read before tamper");
    external = external.replace("title: Alpha", "title: Alpha External");
    fs::write(&path, &external).expect("write external revision");
    let external_bytes = file_bytes(&path);

    let (status, applied) = call(
        &app,
        "POST",
        "/api/tasks/changes/apply",
        Some(json!({ "actor": "alice", "token": token })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    assert_eq!(
        applied["receipt"]["confirmed"],
        json!(0),
        "stale apply must confirm nothing: {applied}"
    );
    assert_eq!(
        file_bytes(&path),
        external_bytes,
        "stale apply must not overwrite the newer file"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn patch_matrix_plan_shares_the_validated_patch() {
    let root = unique_project("hdb351plan");
    write_dated_task(&root, "TASK-1", "Alpha");
    write_dated_task(&root, "TASK-2", "Beta");
    let project = project(&root);
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let now = 1_767_225_600;
    let items = vec![
        PlanItemRequest {
            source: "matrix".to_string(),
            task_id: Some("TASK-1".to_string()),
            edit: Some(ChangeEdit {
                due_date: Patch::Set("2026-02-01".to_string()),
                milestone: Patch::Clear,
                ..ChangeEdit::default()
            }),
            create: None,
        },
        PlanItemRequest {
            source: "matrix".to_string(),
            task_id: Some("TASK-2".to_string()),
            edit: Some(ChangeEdit {
                title: Some("Beta Renamed".to_string()),
                ..ChangeEdit::default()
            }),
            create: None,
        },
    ];
    let simulation =
        simulate_plan(&project, &binding, &items, &claims, now, None).expect("simulate plan");
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let applied = apply_plan(&project, &plan_id, &binding, &[], None, &claims, now, None)
        .expect("apply plan");
    assert_eq!(applied["receipt"]["confirmed"], json!(2), "{applied}");

    let text = read_task_text(&root, "TASK-1");
    assert!(text.contains("due_date: '2026-02-01'"), "{text}");
    assert!(!text.contains("milestone:"), "{text}");
    let text = read_task_text(&root, "TASK-2");
    assert!(text.contains("title: Beta Renamed"), "{text}");
    assert!(text.contains("due_date: '2026-01-15'"), "{text}");
    assert!(text.contains("milestone: Release"), "{text}");

    let _ = fs::remove_dir_all(&root);
}
