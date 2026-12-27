//! Versioned recipe journey tests (HDB-102 / DIST-RCP1).
//!
//! A recipe groups authorized findings into one reviewable
//! proposal over the shared preview/apply path. Criterion 1: the
//! explicit catalog version, project root, actor and findings
//! produce a preview envelope showing the proposed changes and
//! dependencies while every task byte stays untouched.
//! Criterion 2: a required capability that is absent or denied
//! stops the recipe with its describe reason before anything is
//! minted or applied, and a token issued by rehearsal project A
//! refuses as foreign in project B. Criterion 3: confirming the
//! same proposal twice addresses one stored batch, and its
//! receipts are consultable from the proposal store expedition
//! and cross-check against the updated task dossier.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::capabilities::{Permission, Surface, CATALOG_SCHEMA_VERSION};
use hodei_boards::task_changes::{
    confirm_recipe, preview_recipe, recipe_batch_id, recipe_receipts, ChangeEdit,
    PreviewItemRequest, RecipeConfirmRequest, RecipeError, RecipePreviewRequest,
    RecipeReceiptsRequest, CODE_CAPABILITY_UNAVAILABLE, CODE_FOREIGN_PREVIEW,
    RECIPE_SCHEMA_VERSION,
};
use hodei_boards::task_dossier::dossier_local;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::proposals::StoredOperation;
use hodei_boards_backlog::task;
use hodei_boards_core::sha256_hex;
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Frozen instant bound into every recipe of this journey.
const NOW: i64 = 1_767_225_600;

/// A rehearsal project under a fresh temporary root.
fn rehearsal_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb102-{tag}-{}-{nanos}-{counter}",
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
        fs::create_dir_all(root.join(dir)).expect("create rehearsal dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Recipe Rehearsal\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
    )
    .expect("write rehearsal config");
    root
}

fn write_task(root: &Path, id: &str, title: &str) -> PathBuf {
    write_task_with_dependencies(root, id, title, &[])
}

fn write_task_with_dependencies(
    root: &Path,
    id: &str,
    title: &str,
    dependencies: &[&str],
) -> PathBuf {
    let slug = id.to_lowercase();
    let rendered = dependencies
        .iter()
        .map(|dependency| format!("  - {dependency}\n"))
        .collect::<String>();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies:\n{rendered}---\n\n## Description\n\nBody {id}.\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write rehearsal task");
    path
}

/// Byte snapshot of every task file of one project, by file name.
fn task_snapshot(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let tasks_dir = root.join("backlog/tasks");
    let mut snapshot = BTreeMap::new();
    for entry in fs::read_dir(&tasks_dir).expect("tasks dir").flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) == Some("md") {
            let name = path
                .file_name()
                .expect("file name")
                .to_string_lossy()
                .into_owned();
            snapshot.insert(name, fs::read(&path).expect("read task bytes"));
        }
    }
    snapshot
}

fn task_file_bytes(root: &Path, id: &str) -> Vec<u8> {
    let project = ProjectContext::open(root).expect("open rehearsal project");
    let path = task::load_tasks(&project)
        .expect("load rehearsal tasks")
        .into_iter()
        .find(|candidate| candidate.id == id)
        .and_then(|candidate| candidate.file_path)
        .expect("rehearsal task has a file");
    fs::read(&path).expect("read rehearsal task bytes")
}

/// Stored operation records of one project proposal expedition.
fn stored_operations(root: &Path) -> Vec<StoredOperation> {
    let dir = root.join("backlog/.proposals/operations");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut operations: Vec<StoredOperation> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("json") {
            continue;
        }
        let content = fs::read_to_string(&path).expect("read operation record");
        operations.push(serde_json::from_str(&content).expect("parse operation record"));
    }
    operations.sort_by(|left, right| left.operation_id.cmp(&right.operation_id));
    operations
}

fn finding(task_id: &str, edit: ChangeEdit) -> PreviewItemRequest {
    PreviewItemRequest {
        task_id: task_id.to_string(),
        edit,
    }
}

fn preview_request(root: &Path, items: Vec<PreviewItemRequest>) -> RecipePreviewRequest {
    RecipePreviewRequest {
        catalog_version: CATALOG_SCHEMA_VERSION,
        project_root: root.to_path_buf(),
        actor: "alice".to_string(),
        items,
        required_capabilities: Vec::new(),
        surface: None,
        presented_permission: None,
        visible_ids: None,
        now_unix: NOW,
    }
}

fn confirm_request(root: &Path, token: &str, batch_id: Option<&str>) -> RecipeConfirmRequest {
    RecipeConfirmRequest {
        catalog_version: CATALOG_SCHEMA_VERSION,
        project_root: root.to_path_buf(),
        actor: "alice".to_string(),
        token: token.to_string(),
        batch_id: batch_id.map(str::to_string),
        required_capabilities: Vec::new(),
        surface: None,
        presented_permission: None,
        visible_ids: None,
        now_unix: NOW,
    }
}

fn receipts_request(root: &Path, token: &str, batch_id: Option<&str>) -> RecipeReceiptsRequest {
    RecipeReceiptsRequest {
        catalog_version: CATALOG_SCHEMA_VERSION,
        project_root: root.to_path_buf(),
        actor: "alice".to_string(),
        token: token.to_string(),
        batch_id: batch_id.map(str::to_string),
        now_unix: NOW,
    }
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("string array")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

#[test]
fn explicit_preview_shows_changes_and_dependencies_without_mutating() {
    let project_a = rehearsal_project("preview-a");
    write_task(&project_a, "TASK-1", "Alpha");
    write_task(&project_a, "TASK-2", "Beta");
    write_task(&project_a, "TASK-3", "Gamma");
    let before = task_snapshot(&project_a);

    let request = preview_request(
        &project_a,
        vec![
            finding(
                "TASK-2",
                ChangeEdit {
                    title: Some("Beta Renamed".to_string()),
                    add_dependencies: vec!["TASK-1".to_string()],
                    ..ChangeEdit::default()
                },
            ),
            finding(
                "TASK-3",
                ChangeEdit {
                    status: Some("In Progress".to_string()),
                    ..ChangeEdit::default()
                },
            ),
        ],
    );
    let document = preview_recipe(&request).expect("explicit recipe preview");

    // Envelope: version, project and actor explicit; capability ok.
    assert_eq!(
        document["recipeSchemaVersion"],
        json!(RECIPE_SCHEMA_VERSION)
    );
    assert_eq!(document["catalogVersion"], json!(CATALOG_SCHEMA_VERSION));
    assert_eq!(document["actor"], json!("alice"));
    assert_eq!(
        document["requiredCapabilities"][0]["id"],
        json!("change.preview")
    );
    assert_eq!(
        document["requiredCapabilities"][0]["status"],
        json!("available")
    );

    // Changes and proposed dependencies are shown in the preview.
    let changes = document["changes"].as_array().expect("changes");
    assert_eq!(changes.len(), 2);
    let first_fields = strings(&changes[0]["changedFields"]);
    assert!(
        first_fields.contains(&"title".to_string()),
        "{first_fields:?}"
    );
    assert!(
        first_fields.contains(&"dependencies".to_string()),
        "{first_fields:?}"
    );
    let proposed = document["preview"]["items"][0]["proposed"]
        .as_str()
        .expect("proposed content");
    assert!(proposed.contains("title: Beta Renamed"), "{proposed}");
    assert!(proposed.contains("TASK-1"), "{proposed}");
    let dependencies = document["proposedDependencies"]
        .as_array()
        .expect("proposedDependencies");
    assert_eq!(dependencies.len(), 1, "{dependencies:?}");
    assert_eq!(dependencies[0]["taskId"], json!("TASK-2"));
    assert_eq!(strings(&dependencies[0]["add"]), vec!["TASK-1".to_string()]);

    // Nothing mutated and nothing applied: identical task bytes,
    // zero stored operations.
    assert_eq!(task_snapshot(&project_a), before, "preview mutated a task");
    assert!(stored_operations(&project_a).is_empty());

    // An unselected catalog version refuses explicitly, typed.
    let mut wrong_version = preview_request(
        &project_a,
        vec![finding(
            "TASK-1",
            ChangeEdit {
                title: Some("Nope".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    wrong_version.catalog_version = CATALOG_SCHEMA_VERSION + 99;
    let error = preview_recipe(&wrong_version).expect_err("unsupported version must refuse");
    assert_eq!(error.code(), "INCOMPATIBLE_VERSION", "{error:?}");
    assert_eq!(task_snapshot(&project_a), before);

    // Missing explicit actor or project refuses before opening.
    let mut no_actor = preview_request(&project_a, vec![finding("TASK-1", ChangeEdit::default())]);
    no_actor.actor = "  ".to_string();
    let error = preview_recipe(&no_actor).expect_err("missing actor must refuse");
    assert_eq!(error.code(), "INVALID_INPUT", "{error:?}");
    let mut no_project =
        preview_request(&project_a, vec![finding("TASK-1", ChangeEdit::default())]);
    no_project.project_root = PathBuf::new();
    let error = preview_recipe(&no_project).expect_err("missing project must refuse");
    assert_eq!(error.code(), "INVALID_INPUT", "{error:?}");
    assert_eq!(task_snapshot(&project_a), before);

    // A read-only presented permission cannot take the write gate.
    let mut denied = preview_request(&project_a, vec![finding("TASK-1", ChangeEdit::default())]);
    denied.presented_permission = Some(Permission::Read);
    denied.required_capabilities = vec!["change.apply".to_string()];
    let error = preview_recipe(&denied).expect_err("denied capability must stop the recipe");
    assert_eq!(error.code(), CODE_CAPABILITY_UNAVAILABLE, "{error:?}");
    match &error {
        RecipeError::CapabilityUnavailable {
            capability,
            status,
            reason,
        } => {
            assert_eq!(capability, "change.apply");
            assert_eq!(status, "denied");
            assert_eq!(reason, "permission-denied");
        }
        other => panic!("expected CapabilityUnavailable, got {other:?}"),
    }
    assert_eq!(task_snapshot(&project_a), before);
    assert!(stored_operations(&project_a).is_empty());
    fs::remove_dir_all(&project_a).ok();
}

#[test]
fn missing_capability_stops_confirmation_with_reason_and_applies_nothing() {
    let project_a = rehearsal_project("missing-a");
    write_task(&project_a, "TASK-1", "Alpha");
    let before = task_snapshot(&project_a);
    let preview = preview_recipe(&preview_request(
        &project_a,
        vec![finding(
            "TASK-1",
            ChangeEdit {
                title: Some("Alpha Renamed".to_string()),
                ..ChangeEdit::default()
            },
        )],
    ))
    .expect("recipe preview");
    let token = preview["preview"]["token"]
        .as_str()
        .expect("token")
        .to_string();

    // Unknown required capability: absent verdict, recipe stops.
    let mut unknown = confirm_request(&project_a, &token, None);
    unknown.required_capabilities = vec![
        "change.preview".to_string(),
        "change.apply".to_string(),
        "recipe.absent".to_string(),
    ];
    let error = confirm_recipe(&unknown).expect_err("absent capability must stop the recipe");
    assert_eq!(error.code(), CODE_CAPABILITY_UNAVAILABLE, "{error:?}");
    match &error {
        RecipeError::CapabilityUnavailable {
            capability,
            status,
            reason,
        } => {
            assert_eq!(capability, "recipe.absent");
            assert_eq!(status, "absent");
            assert_eq!(reason, "unknown-capability");
        }
        other => panic!("expected CapabilityUnavailable, got {other:?}"),
    }
    assert_eq!(task_snapshot(&project_a), before, "stopped recipe applied");
    assert!(stored_operations(&project_a).is_empty());

    // Read-only presented permission: the write capability denies.
    let mut read_only = confirm_request(&project_a, &token, None);
    read_only.presented_permission = Some(Permission::Read);
    let error = confirm_recipe(&read_only).expect_err("denied capability must stop the recipe");
    assert_eq!(error.code(), CODE_CAPABILITY_UNAVAILABLE, "{error:?}");
    match &error {
        RecipeError::CapabilityUnavailable {
            capability, reason, ..
        } => {
            assert_eq!(capability, "change.apply");
            assert_eq!(reason, "permission-denied");
        }
        other => panic!("expected CapabilityUnavailable, got {other:?}"),
    }
    assert_eq!(task_snapshot(&project_a), before, "stopped recipe applied");
    assert!(stored_operations(&project_a).is_empty());

    // Wrong surface: the preview capability is absent on WebMCP.
    let mut wrong_surface = confirm_request(&project_a, &token, None);
    wrong_surface.surface = Some(Surface::WebMcp);
    let error = confirm_recipe(&wrong_surface).expect_err("absent-on-surface must stop the recipe");
    assert_eq!(error.code(), CODE_CAPABILITY_UNAVAILABLE, "{error:?}");
    match &error {
        RecipeError::CapabilityUnavailable { reason, .. } => {
            assert_eq!(reason, "not-on-surface");
        }
        other => panic!("expected CapabilityUnavailable, got {other:?}"),
    }
    assert_eq!(task_snapshot(&project_a), before, "stopped recipe applied");
    assert!(stored_operations(&project_a).is_empty());
    fs::remove_dir_all(&project_a).ok();
}

#[test]
fn cross_project_confirmation_is_denied_and_writes_nowhere() {
    let project_a = rehearsal_project("cross-a");
    let project_b = rehearsal_project("cross-b");
    write_task(&project_a, "TASK-1", "Alpha");
    write_task(&project_a, "TASK-2", "Beta");
    write_task(&project_b, "TASK-1", "Alpha B");
    write_task(&project_b, "TASK-2", "Beta B");
    let before_a = task_snapshot(&project_a);
    let before_b = task_snapshot(&project_b);

    let preview = preview_recipe(&preview_request(
        &project_a,
        vec![finding(
            "TASK-1",
            ChangeEdit {
                title: Some("Alpha Renamed".to_string()),
                ..ChangeEdit::default()
            },
        )],
    ))
    .expect("project A recipe preview");
    let token = preview["preview"]["token"]
        .as_str()
        .expect("token")
        .to_string();

    // Authority on A never writes B: the token is foreign there.
    let foreign = confirm_recipe(&confirm_request(&project_b, &token, None))
        .expect_err("cross-project confirmation must refuse");
    assert_eq!(foreign.code(), CODE_FOREIGN_PREVIEW, "{foreign:?}");
    match &foreign {
        RecipeError::ForeignPreview {
            preview_scope,
            reason,
            ..
        } => {
            assert!(preview_scope.is_none(), "B store must not hold the A token");
            assert!(reason.contains("never crosses projects"), "{reason}");
        }
        other => panic!("expected ForeignPreview, got {other:?}"),
    }
    assert_eq!(task_snapshot(&project_b), before_b, "B was written");
    assert_eq!(
        task_snapshot(&project_a),
        before_a,
        "A was applied by a refused call"
    );
    assert!(stored_operations(&project_b).is_empty());

    // Another actor on the same project is foreign too.
    let mut bob = confirm_request(&project_a, &token, None);
    bob.actor = "bob".to_string();
    let foreign_actor = confirm_recipe(&bob).expect_err("foreign actor must refuse");
    assert_eq!(
        foreign_actor.code(),
        CODE_FOREIGN_PREVIEW,
        "{foreign_actor:?}"
    );
    match &foreign_actor {
        RecipeError::ForeignPreview { reason, .. } => {
            assert!(reason.contains("actor"), "{reason}");
        }
        other => panic!("expected ForeignPreview, got {other:?}"),
    }
    assert_eq!(task_snapshot(&project_a), before_a);
    assert!(stored_operations(&project_a).is_empty());

    // Receipts of the A token are not consultable from B either:
    // one uniform absence, no existence leak across projects.
    let error = recipe_receipts(&receipts_request(&project_b, &token, None))
        .expect_err("foreign receipts read must refuse");
    assert_eq!(error.code(), "NOT_FOUND", "{error:?}");
    assert_eq!(task_snapshot(&project_b), before_b);
    fs::remove_dir_all(&project_a).ok();
    fs::remove_dir_all(&project_b).ok();
}

fn operation_ids(document: &Value) -> Vec<String> {
    document["receipt"]["items"]
        .as_array()
        .expect("receipt items")
        .iter()
        .filter_map(|item| item["operationId"].as_str().map(str::to_string))
        .collect()
}

#[test]
fn double_confirmation_keeps_one_batch_and_receipts_match_the_dossier() {
    let project_a = rehearsal_project("confirm-a");
    let project_b = rehearsal_project("confirm-b");
    write_task(&project_a, "TASK-1", "Alpha");
    write_task(&project_a, "TASK-2", "Beta");
    write_task(&project_b, "TASK-1", "Alpha B");

    // Project A: explicit batch identity, confirmed twice.
    let preview_a = preview_recipe(&preview_request(
        &project_a,
        vec![
            finding(
                "TASK-1",
                ChangeEdit {
                    title: Some("Alpha Renamed".to_string()),
                    ..ChangeEdit::default()
                },
            ),
            finding(
                "TASK-2",
                ChangeEdit {
                    add_dependencies: vec!["TASK-1".to_string()],
                    ..ChangeEdit::default()
                },
            ),
        ],
    ))
    .expect("project A recipe preview");
    let token_a = preview_a["preview"]["token"]
        .as_str()
        .expect("token A")
        .to_string();

    // Before confirmation the expedition holds no receipts yet.
    let early = recipe_receipts(&receipts_request(
        &project_a,
        &token_a,
        Some("hdb102-batch-1"),
    ))
    .expect("early receipts read");
    assert_eq!(early["complete"], json!(false));
    assert_eq!(early["batchReceipt"], Value::Null);

    let first = confirm_recipe(&confirm_request(
        &project_a,
        &token_a,
        Some("hdb102-batch-1"),
    ))
    .expect("first confirmation");
    assert_eq!(first["batchId"], json!("hdb102-batch-1"));
    assert_eq!(first["receipt"]["batchId"], json!("hdb102-batch-1"));
    assert_eq!(first["receipt"]["confirmed"], json!(2), "{first}");
    let after_first = task_snapshot(&project_a);

    let second = confirm_recipe(&confirm_request(
        &project_a,
        &token_a,
        Some("hdb102-batch-1"),
    ))
    .expect("second confirmation");
    assert_eq!(second["batchId"], first["batchId"], "one batch only");
    assert_eq!(second["receipt"], first["receipt"], "same stored receipts");
    assert_eq!(
        operation_ids(&second),
        operation_ids(&first),
        "same operation identities"
    );
    assert_eq!(
        task_snapshot(&project_a),
        after_first,
        "second confirm rewrote"
    );

    // Exactly one stored batch: one operation record per item,
    // every record under the same batch identity.
    let operations = stored_operations(&project_a);
    assert_eq!(operations.len(), 2, "{operations:?}");
    let batches: BTreeSet<&str> = operations.iter().map(|op| op.batch_id.as_str()).collect();
    assert_eq!(batches, BTreeSet::from(["hdb102-batch-1"]));

    // Receipts consultable from the expedition, twice, unchanged.
    let receipts = recipe_receipts(&receipts_request(
        &project_a,
        &token_a,
        Some("hdb102-batch-1"),
    ))
    .expect("receipts read");
    assert_eq!(receipts["complete"], json!(true), "{receipts}");
    assert_eq!(receipts["batchId"], json!("hdb102-batch-1"));
    assert_eq!(receipts["batchReceipt"]["confirmed"], json!(2));
    assert_eq!(receipts["batchReceipt"]["items"], first["receipt"]["items"]);
    let again = recipe_receipts(&receipts_request(
        &project_a,
        &token_a,
        Some("hdb102-batch-1"),
    ))
    .expect("receipts re-read");
    assert_eq!(again["batchReceipt"], receipts["batchReceipt"]);

    // The dossier of the updated task agrees with the receipts:
    // new title, new dependency, resulting revision per receipt.
    let project_context = ProjectContext::open(&project_a).expect("open project A");
    let dossier = dossier_local(&project_context, "TASK-1", &[], NOW).expect("dossier TASK-1");
    assert_eq!(dossier.native.title, "Alpha Renamed");
    let receipt_1 = receipts["batchReceipt"]["items"]
        .as_array()
        .expect("receipt items")
        .iter()
        .find(|item| item["taskId"] == json!("TASK-1"))
        .expect("TASK-1 receipt")
        .clone();
    let resulting_1 = receipt_1["resultingRevision"]
        .as_str()
        .expect("resulting revision");
    assert_eq!(
        dossier.native.source.file_revision.as_deref(),
        Some(resulting_1),
        "dossier revision must match the stored receipt"
    );
    assert_eq!(
        resulting_1,
        sha256_hex(&task_file_bytes(&project_a, "TASK-1")).as_str()
    );
    let dossier_2 = dossier_local(&project_context, "TASK-2", &[], NOW).expect("dossier TASK-2");
    assert!(
        dossier_2
            .native
            .dependencies
            .iter()
            .any(|dependency| dependency == "TASK-1"),
        "dossier must show the proposed dependency applied: {:?}",
        dossier_2.native.dependencies
    );

    // Project B: derived batch identity is stable across repeats.
    let preview_b = preview_recipe(&preview_request(
        &project_b,
        vec![finding(
            "TASK-1",
            ChangeEdit {
                title: Some("Alpha B Renamed".to_string()),
                ..ChangeEdit::default()
            },
        )],
    ))
    .expect("project B recipe preview");
    let token_b = preview_b["preview"]["token"]
        .as_str()
        .expect("token B")
        .to_string();
    let derived = recipe_batch_id(&token_b, None);
    assert!(derived.starts_with("batch-"), "{derived}");
    let confirm_b1 = confirm_recipe(&confirm_request(&project_b, &token_b, None))
        .expect("project B first confirmation");
    let after_b1 = task_snapshot(&project_b);
    let confirm_b2 = confirm_recipe(&confirm_request(&project_b, &token_b, None))
        .expect("project B second confirmation");
    assert_eq!(confirm_b1["batchId"], json!(derived));
    assert_eq!(confirm_b2["batchId"], confirm_b1["batchId"]);
    assert_eq!(confirm_b2["receipt"], confirm_b1["receipt"]);
    assert_eq!(task_snapshot(&project_b), after_b1);
    let operations_b = stored_operations(&project_b);
    assert_eq!(operations_b.len(), 1, "{operations_b:?}");
    assert_eq!(operations_b[0].batch_id, derived);
    let receipts_b = recipe_receipts(&receipts_request(&project_b, &token_b, None))
        .expect("project B receipts read");
    assert_eq!(receipts_b["batchId"], json!(derived));
    assert_eq!(receipts_b["complete"], json!(true));

    fs::remove_dir_all(&project_a).ok();
    fs::remove_dir_all(&project_b).ok();
}

#[test]
fn typescript_recipe_surfaces_the_versioned_contract() {
    let generated = hodei_boards::typescript::generate_typescript_client();
    let version_pin = format!("export const RECIPE_SCHEMA_VERSION = {RECIPE_SCHEMA_VERSION};");
    let pins: Vec<&str> = vec![
        version_pin.as_str(),
        "interface RecipePreviewDocument",
        "interface RecipeConfirmDocument",
        "interface RecipeReceiptsDocument",
        "\"CAPABILITY_UNAVAILABLE\"",
        "\"FOREIGN_PREVIEW\"",
        "\"RECIPE_PROJECT_MISMATCH\"",
    ];
    for pin in pins {
        assert!(generated.contains(pin), "generated client missing {pin}");
    }
    let sdk_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("sdk");
    let recipe = fs::read_to_string(sdk_dir.join("recipe.ts")).expect("committed recipe.ts");
    for pin in [
        "CAPABILITY_UNAVAILABLE",
        "RECIPE_PROJECT_MISMATCH",
        "INCOMPATIBLE_VERSION",
        "changePreview(",
        "changeApply(",
    ] {
        assert!(recipe.contains(pin), "recipe.ts missing {pin}");
    }
    // The capability gate is defined (and therefore runs) before
    // the first writing delegation in the file.
    let gate = recipe.find("function requireCapabilities").expect("gate");
    let preview_write = recipe.find("client.changePreview(").expect("preview write");
    let confirm_write = recipe.find("client.changeApply(").expect("confirm write");
    assert!(gate < preview_write, "gate must precede changePreview");
    assert!(gate < confirm_write, "gate must precede changeApply");
    let client = fs::read_to_string(sdk_dir.join("client.ts")).expect("committed client.ts");
    assert!(
        client.contains("describeCapability("),
        "client describe missing"
    );
}
