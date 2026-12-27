//! Journey test for the HDB-97 reversible rehearsal (DIST-MIG2)
//! through the public backlog and store APIs plus the built binary:
//! a pinned MIG1 preview is applied to a trial destination with an
//! interruption and a resume across a store reopen, compared
//! against the plan (IDs, states, relations, documents, decisions,
//! instructions and fingerprints), operated from a clean clone with
//! no Home checkout while the source version stays operative, and
//! finally reverted with post-apply test writes preserved. The real
//! Home is never touched: every tree here is a temporary fixture.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::decisions::DecisionStore;
use hodei_boards_backlog::{
    find_backlog_context, load_tasks, open_project_readonly, preview_import, BacklogContext,
    DocumentStore, ImportAssignment, ImportElementKind,
};
use hodei_boards_store::{
    apply_rehearsal, compare_rehearsal, rehearsal_apply_key, rehearsal_apply_ref,
    rehearsal_authority, revert_rehearsal, ApplyOptions, OperationState, OperationStore,
    RehearsalElement, RehearsalError, RehearsalPlan, RevertOutcome, SqliteOperationStore,
    REHEARSAL_MARKER_FILE,
};

const SOURCE_KEY: &str = "hrn:hodei:boards:global:acme:BacklogSource/hdb-mig2-trial-home";
static COUNTER: AtomicU64 = AtomicU64::new(0);

// The trailing defaults are spelled out so opening the source
// through the CLI (phase 1) does not normalize-append config keys
// and drift the pinned fingerprint mid-rehearsal.
const CONFIG: &str = "project_name: \"Home Trial Source\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"HDB\"\nfilesystem_only: true\nauto_commit: false\nremote_operations: false\ncheck_active_branches: false\nmax_column_width: 80\nauto_open_browser: true\ndefault_port: 6420\nbypass_git_hooks: false\nactive_branch_days: 30\n";

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-mig2-{tag}-{}-{nanos}-{unique}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn write(root: &Path, rel: &str, content: &str) -> PathBuf {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    fs::write(&path, content).expect("write fixture");
    path
}

fn task(
    id: &str,
    title: &str,
    status: &str,
    dependencies: &[&str],
    documentation: &[&str],
) -> String {
    let mut text = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n"
    );
    if dependencies.is_empty() {
        text.push_str("dependencies: []\n");
    } else {
        text.push_str("dependencies:\n");
        for dependency in dependencies {
            text.push_str(&format!("  - {dependency}\n"));
        }
    }
    if documentation.is_empty() {
        text.push_str("documentation: []\n");
    } else {
        text.push_str("documentation:\n");
        for entry in documentation {
            text.push_str(&format!("  - {entry}\n"));
        }
    }
    text.push_str(&format!(
        "priority: medium\nordinal: 1\n---\n\n## Description\n\n{title} body.\n"
    ));
    text
}

fn seed_source(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut originals = BTreeMap::new();
    let mut put = |rel: &str, content: &str| {
        write(root, rel, content);
        originals.insert(rel.to_string(), content.as_bytes().to_vec());
    };
    put("backlog/config.yml", CONFIG);
    put(
        "backlog/tasks/hdb-1 - Alpha.md",
        &task(
            "HDB-1",
            "Alpha trial task",
            "To Do",
            &["HDB-2"],
            &["backlog/docs/guide.md"],
        ),
    );
    put(
        "backlog/tasks/hdb-2 - Beta.md",
        &task("HDB-2", "Beta trial task", "In Progress", &[], &[]),
    );
    put(
        "backlog/decisions/decision-1 - Store-in-files.md",
        "---\nid: decision-1\ntitle: Store trial in files\ndate: '2026-01-01'\nstatus: accepted\n---\n\n## Context\n\nTrial context.\n\n## Decision\n\nUse files.\n\n## Consequences\n\nReversible.\n",
    );
    put("backlog/docs/guide.md", "# Trial Guide\n\nGuide body.\n");
    put(
        "AGENTS.md",
        "# Trial instructions\n\nOperate from the product.\n",
    );
    put("scripts/check.sh", "#!/bin/sh\ntouch EXECUTED_MARKER\n");
    put(".env", "MIG2_SECRET=do-not-copy\n");
    originals
}

fn binary_run(cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    command
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_ASSOCIATION_FILE")
        .env_remove("HODEI_BOARDS_WORKSPACE_FILE")
        .args(args)
        .current_dir(cwd);
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().expect("run binary")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf8 stderr")
}

type TaskTuple = (String, String, Vec<String>, Vec<String>);

fn task_tuples(root: &Path) -> Vec<TaskTuple> {
    let context = open_project_readonly(root).expect("open readonly");
    let mut tuples: Vec<TaskTuple> = load_tasks(&context)
        .expect("load tasks")
        .iter()
        .map(|task| {
            (
                task.id.clone(),
                task.status.clone(),
                task.dependencies.clone(),
                task.documentation.clone(),
            )
        })
        .collect();
    tuples.sort();
    tuples
}

fn copy_tree_excluding_marker(source: &Path, destination: &Path) {
    let mut stack = vec![source.to_path_buf()];
    while let Some(directory) = stack.pop() {
        for entry in fs::read_dir(&directory).expect("read dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                if path
                    .file_name()
                    .is_some_and(|name| name == REHEARSAL_MARKER_FILE)
                {
                    continue;
                }
                let relative = path.strip_prefix(source).expect("relative");
                let target = destination.join(relative);
                fs::create_dir_all(target.parent().expect("parent")).expect("dirs");
                fs::copy(&path, &target).expect("copy clone file");
            }
        }
    }
}

#[tokio::test]
async fn rehearsal_interrupt_resume_compare_clone_and_revert() {
    let base = scratch("journey");
    let source = base.join("source-home");
    let destination = base.join("destination");
    fs::create_dir_all(&destination).expect("destination");
    let db_path = base.join("state").join("ops.db");
    let originals = seed_source(&source);
    let source_tasks_before = task_tuples(&source);
    assert_eq!(source_tasks_before.len(), 2, "{source_tasks_before:?}");

    // MIG1 pins the plan; the rehearsal consumes its Source elements.
    let preview = preview_import(&source, Some(&destination)).expect("preview");
    assert!(preview.collisions.is_empty(), "{:?}", preview.collisions);
    assert!(
        preview.broken_links.is_empty(),
        "fixture links must resolve: {:?}",
        preview.broken_links
    );
    let source_elements: Vec<(String, String, ImportElementKind, Option<String>)> = preview
        .elements
        .iter()
        .filter(|e| e.assignment == ImportAssignment::Source)
        .map(|e| (e.path.clone(), e.id.clone(), e.kind, e.fingerprint.clone()))
        .collect();
    assert!(source_elements.iter().any(|(path, _, kind, _)| {
        path == "AGENTS.md" && *kind == ImportElementKind::Instruction
    }));
    assert!(source_elements.iter().any(|(path, id, kind, _)| {
        path == "backlog/tasks/hdb-1 - Alpha.md"
            && id == "HDB-1"
            && *kind == ImportElementKind::Task
    }));
    assert!(preview
        .elements
        .iter()
        .any(|e| { e.path == ".env" && e.assignment == ImportAssignment::PrivateReference }));
    let mut elements: Vec<RehearsalElement> = preview
        .elements
        .iter()
        .filter(|e| e.assignment == ImportAssignment::Source)
        .map(|e| RehearsalElement {
            path: e.path.clone(),
            fingerprint: e.fingerprint.clone().expect("source fingerprint"),
        })
        .collect();
    elements.sort_by(|a, b| a.path.cmp(&b.path));
    let plan = RehearsalPlan {
        rehearsal_id: "mig2-ensayo-1".to_string(),
        preview_fingerprint: preview.fingerprint.clone(),
        source_key: SOURCE_KEY.to_string(),
        writer_id: "mig2-rehearsal".to_string(),
        elements,
    };

    // Phase 1: interrupt after the first newly applied element. The
    // previous version (the source) keeps working during the trial.
    {
        let store = SqliteOperationStore::open_local(&db_path).expect("open store");
        let report = apply_rehearsal(
            &store,
            &plan,
            &source,
            &destination,
            &ApplyOptions {
                interrupt_after_new: Some(1),
            },
        )
        .await
        .expect("interrupted apply");
        assert!(report.interrupted && report.remaining > 0, "{report:?}");
    }
    let listed_source = binary_run(&source, &["task", "list", "--plain"], &[]);
    assert!(listed_source.status.success(), "{}", stderr(&listed_source));
    assert!(
        stdout(&listed_source).contains("Alpha trial task"),
        "{}",
        stdout(&listed_source)
    );
    assert_eq!(task_tuples(&source), source_tasks_before);

    // Phase 2: resume on a reopened store; every element settles
    // exactly once and the destination matches the plan.
    let store = SqliteOperationStore::open_local(&db_path).expect("reopen store");
    let resumed = apply_rehearsal(
        &store,
        &plan,
        &source,
        &destination,
        &ApplyOptions::default(),
    )
    .await
    .expect("resumed apply");
    assert!(resumed.completed(), "{resumed:?}");
    for (index, element) in plan.elements.iter().enumerate() {
        let key = rehearsal_apply_key(&plan.rehearsal_id, index, &element.fingerprint);
        let record = store
            .get(&key)
            .await
            .expect("get")
            .expect("journaled element");
        assert_eq!(record.state, OperationState::Confirmed, "key {key}");
    }
    assert!(store
        .pending_queue(SOURCE_KEY, &rehearsal_apply_ref(&plan.rehearsal_id))
        .await
        .expect("pending")
        .is_empty());
    assert!(
        !destination.join(".env").exists(),
        "private reference never copied"
    );
    assert!(
        !destination.join("EXECUTED_MARKER").exists(),
        "scripts are never executed"
    );
    assert!(!destination.join("scripts/EXECUTED_MARKER").exists());
    let marker = rehearsal_authority(&destination)
        .expect("authority")
        .expect("active rehearsal marker");
    assert_eq!(marker.preview_fingerprint, preview.fingerprint);

    let comparison = compare_rehearsal(&plan, &destination).expect("compare");
    assert!(comparison.matches_plan(), "{}", comparison.render_plain());
    eprintln!("MIG2 compare:\n{}", comparison.render_plain());

    // Semantic comparison against the plan: re-previewing the
    // destination yields the same inventoried Source elements
    // (IDs, kinds, instructions and fingerprints; the marker is
    // the only additional file), and the semantic loaders observe
    // the same tasks (IDs, statuses, relations), decisions and
    // documents from the destination as from the source.
    let destination_preview = preview_import(&destination, None).expect("destination preview");
    let destination_elements: Vec<(String, String, ImportElementKind, Option<String>)> =
        destination_preview
            .elements
            .iter()
            .filter(|e| e.assignment == ImportAssignment::Source && e.path != REHEARSAL_MARKER_FILE)
            .map(|e| (e.path.clone(), e.id.clone(), e.kind, e.fingerprint.clone()))
            .collect();
    let by_element =
        |a: &(String, String, ImportElementKind, Option<String>),
         b: &(String, String, ImportElementKind, Option<String>)| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.as_str().cmp(b.2.as_str()))
                .then_with(|| a.3.cmp(&b.3))
        };
    let mut expected_elements = source_elements.clone();
    expected_elements.sort_by(by_element);
    let mut actual_elements = destination_elements.clone();
    actual_elements.sort_by(by_element);
    assert_eq!(actual_elements, expected_elements);
    assert!(
        destination_preview.broken_links.is_empty(),
        "{:?}",
        destination_preview.broken_links
    );
    assert_eq!(task_tuples(&destination), source_tasks_before);

    let source_context = open_project_readonly(&source).expect("source context");
    let destination_context = open_project_readonly(&destination).expect("destination context");
    let decisions_of = |context: &hodei_boards_backlog::ProjectContext| {
        let mut rows: Vec<(String, String, String)> = DecisionStore::from_project(context)
            .list_decisions()
            .expect("list decisions")
            .iter()
            .map(|d| (d.id.clone(), d.title.clone(), d.status.clone()))
            .collect();
        rows.sort();
        rows
    };
    let source_decisions = decisions_of(&source_context);
    assert_eq!(source_decisions.len(), 1, "{source_decisions:?}");
    assert_eq!(decisions_of(&destination_context), source_decisions);
    let documents_of = |context: &hodei_boards_backlog::ProjectContext| {
        let mut rows: Vec<(String, String, bool)> = DocumentStore::from_project(context)
            .list_documents()
            .expect("list documents")
            .iter()
            .map(|d| (d.path.clone(), d.id.clone(), d.archived))
            .collect();
        rows.sort();
        rows
    };
    let source_documents = documents_of(&source_context);
    assert!(
        !source_documents.is_empty(),
        "fixture document must be listed"
    );
    assert_eq!(documents_of(&destination_context), source_documents);

    // Phase 3: a clean clone (tracked files only, no marker, no
    // Home checkout anywhere) resolves context and work from the
    // product tree alone, from a nested directory, through both
    // the library CTX1 resolution and the built binary.
    let clone = base.join("clean-clone");
    copy_tree_excluding_marker(&destination, &clone);
    assert!(!clone.join(REHEARSAL_MARKER_FILE).exists());
    match find_backlog_context(&clone, None).expect("find context") {
        Some(BacklogContext::Project(found)) => assert_eq!(found, clone),
        other => panic!("clone must resolve as its own project context, got {other:?}"),
    }
    assert_eq!(task_tuples(&clone), source_tasks_before);
    let deep = clone.join("crates/nested/deep");
    fs::create_dir_all(&deep).expect("deep dir");
    let no_home = base.join("no-home");
    fs::create_dir_all(&no_home).expect("empty HOME");
    let home_env = [("HOME", no_home.to_str().expect("utf8 HOME"))];
    let explained = binary_run(&deep, &["context", "explain", "--json"], &home_env);
    assert!(explained.status.success(), "{}", stderr(&explained));
    let explained_json: serde_json::Value =
        serde_json::from_str(&stdout(&explained)).expect("explain JSON");
    assert_eq!(explained_json["ambiguous"], false, "{explained_json}");
    assert_eq!(
        explained_json["selectedRoot"],
        fs::canonicalize(&clone)
            .expect("canonical clone")
            .display()
            .to_string(),
        "{explained_json}"
    );
    let listed_clone = binary_run(&deep, &["task", "list", "--plain"], &home_env);
    assert!(listed_clone.status.success(), "{}", stderr(&listed_clone));
    assert!(
        stdout(&listed_clone).contains("Alpha trial task"),
        "{}",
        stdout(&listed_clone)
    );
    assert!(
        stdout(&listed_clone).contains("Beta trial task"),
        "{}",
        stdout(&listed_clone)
    );
    eprintln!(
        "MIG2 clone explain selectedRoot={}",
        explained_json["selectedRoot"]
    );

    // Phase 4: revert. Test writes after applying (one edited
    // placed task, one brand-new task) survive; untouched placed
    // files go; the marker goes; the source never moved.
    let hdb2_rel = "backlog/tasks/hdb-2 - Beta.md";
    let mut hdb2_now = fs::read_to_string(destination.join(hdb2_rel)).expect("read hdb-2");
    hdb2_now.push_str("\nLocal trial write after apply.\n");
    write(&destination, hdb2_rel, &hdb2_now);
    write(
        &destination,
        "backlog/tasks/hdb-99 - Local only.md",
        &task("HDB-99", "Local only trial task", "To Do", &[], &[]),
    );
    let report = revert_rehearsal(&store, &plan, &destination)
        .await
        .expect("revert rehearsal");
    eprintln!("MIG2 revert:\n{}", report.render_plain());
    let outcomes: BTreeMap<&str, RevertOutcome> = report
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry.outcome))
        .collect();
    assert_eq!(
        outcomes["backlog/tasks/hdb-1 - Alpha.md"],
        RevertOutcome::Removed
    );
    assert_eq!(outcomes[hdb2_rel], RevertOutcome::PreservedModified);
    assert_eq!(outcomes["AGENTS.md"], RevertOutcome::Removed);
    assert!(report.marker_removed);
    assert!(rehearsal_authority(&destination)
        .expect("authority")
        .is_none());
    assert!(!destination.join("backlog/tasks/hdb-1 - Alpha.md").exists());
    assert!(!destination.join("AGENTS.md").exists());
    assert_eq!(
        fs::read_to_string(destination.join(hdb2_rel)).expect("preserved hdb-2"),
        hdb2_now
    );
    assert!(destination
        .join("backlog/tasks/hdb-99 - Local only.md")
        .is_file());
    for (rel, bytes) in &originals {
        assert_eq!(
            &fs::read(source.join(rel)).expect("source file"),
            bytes,
            "source must stay byte-identical: {rel}"
        );
    }
    assert_eq!(task_tuples(&source), source_tasks_before);

    // A second revert is a typed refusal and deletes nothing.
    let second = revert_rehearsal(&store, &plan, &destination)
        .await
        .expect_err("second revert must be refused");
    assert!(
        matches!(second, RehearsalError::DestinationNotRehearsal),
        "{second:?}"
    );
    assert_eq!(
        fs::read_to_string(destination.join(hdb2_rel)).expect("hdb-2 survives"),
        hdb2_now
    );
    let _ = fs::remove_dir_all(&base);
}
