//! No-write guarantees and per-project failure isolation:
//! dry runs and batch results that isolate failing projects.

use super::*;

#[tokio::test]
async fn ac3_dry_run_writes_nothing_including_staging_and_cursor() {
    let root = unique_project("dry-run");
    write_task(&root, "TASK-1", "Alpha");
    let token = preview(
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
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );
    // A real staged replica and cursor, loaded at the async edge
    // exactly as a caller would before invoking the merge.
    let store = SqliteOperationStore::in_memory().expect("store");
    let hrn = Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-a",
    )
    .expect("source hrn");
    let key = SyncCursorKey::new("acme", hrn, "refs/heads/main").expect("sync key");
    let revision = SourceRevision::git_sha(format!("{:064x}", 1u64), "HEAD").expect("revision");
    let staged = vec![RemoteEvent::tombstone(1, "TASK-99").expect("staged tombstone")];
    store
        .persist_fetch(&key, &staged, &revision, None, NOW, true, false)
        .await
        .expect("stage events");
    let cursor_before = store.load_cursor(&key).await.expect("cursor before");
    let before = snapshot_tree(&root);

    let policy = SyncPolicy::new(SyncMode::Manual).with_dry_run(true);
    let report = run_sync(&root, &token, &staged, &policy);
    assert_eq!(report["dryRun"], json!(true), "{report}");
    assert_eq!(
        item(&report, "TASK-1")["disposition"],
        json!("would-publish"),
        "{report}"
    );
    assert!(report["published"].is_null(), "{report}");
    assert!(report["previewToken"].is_null(), "{report}");

    assert_eq!(snapshot_tree(&root), before, "dry run wrote a project byte");
    let cursor_after = store.load_cursor(&key).await.expect("cursor after");
    assert_eq!(cursor_after, cursor_before, "dry run moved the cursor");
    assert_eq!(
        store.staged_events(&key).await.expect("staged after").len(),
        1,
        "dry run changed staging"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn ac3_sync_projects_returns_one_result_per_project_and_isolates_failures() {
    // Tenant A: presented binding says "local" but the job claims
    // tenant "acme" — refused before the project is touched.
    let root_a = unique_project("batch-a");
    write_task(&root_a, "TASK-1", "Alpha");
    let token_a = preview(
        &root_a,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    // Tenant B: a valid job that must succeed despite A and C.
    let root_b = unique_project("batch-b");
    write_task(&root_b, "TASK-1", "Alpha");
    let token_b = preview(
        &root_b,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root_b,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );
    // Tenant C: garbage token — isolated failure.
    let root_c = unique_project("batch-c");
    write_task(&root_c, "TASK-1", "Alpha");

    let job = |label: &str, tenant: &str, root: &Path, token: String| -> SyncProjectJob {
        SyncProjectJob {
            label: label.to_string(),
            tenant: tenant.to_string(),
            project: project(root),
            token,
            presented: binding(root),
            staged: Vec::new(),
            policy: SyncPolicy::new(SyncMode::Manual),
            now_unix: NOW,
        }
    };
    let outcomes = sync_projects(vec![
        job("a", "acme", &root_a, token_a),
        job("b", "local", &root_b, token_b),
        job("c", "local", &root_c, "hdbprev1-garbage".to_string()),
    ]);
    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes[0].label, "a");
    assert!(!outcomes[0].ok);
    assert_eq!(outcomes[0].code.as_deref(), Some("TENANT_MISMATCH"));
    assert!(
        outcomes[1].ok,
        "valid job isolated from neighbours: {:?}",
        outcomes[1]
    );
    assert_eq!(outcomes[2].label, "c");
    assert!(!outcomes[2].ok);
    assert_eq!(outcomes[2].code.as_deref(), Some("NOT_FOUND"));

    assert_eq!(load(&root_a, "TASK-1").title, "Alpha", "tenant A untouched");
    let merged_b = load(&root_b, "TASK-1");
    assert_eq!(merged_b.title, "Beta");
    assert_eq!(merged_b.status, "In Progress");
    assert_eq!(load(&root_c, "TASK-1").title, "Alpha");
    let _ = fs::remove_dir_all(&root_a);
    let _ = fs::remove_dir_all(&root_b);
    let _ = fs::remove_dir_all(&root_c);
}

#[test]
fn cli_all_workspace_returns_per_project_results_and_isolates_failures() {
    let ws = unique_project("cli-all-ws");
    let root_a = ws.join("a");
    let root_b = ws.join("b");
    for (root, title) in [(&root_a, "Alpha"), (&root_b, "Beta")] {
        for dir in [
            "backlog/tasks",
            "backlog/archive/tasks",
            "backlog/milestones",
            "backlog/archive/milestones",
            "backlog/drafts",
            "backlog/docs",
            "backlog/decisions",
        ] {
            fs::create_dir_all(root.join(dir)).expect("project dir");
        }
        fs::write(
            root.join("backlog/config.yml"),
            "\"project_name\": \"WS\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
        )
        .expect("config");
        write_task(root, "TASK-1", title);
    }
    fs::write(
        ws.join("backlog-workspace.yml"),
        "projects:\n  alpha: {path: a}\n  beta: {path: b}\n",
    )
    .expect("manifest");
    let token_a = preview(
        &root_a,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Alpha Local".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    remote_edit(
        &root_a,
        "TASK-1",
        EditTaskInput {
            status: Some("In Progress".to_string()),
            ..EditTaskInput::default()
        },
    );
    let token_b = preview(
        &root_b,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Beta Local".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );

    let manifest_arg = ws.join("backlog-workspace.yml");
    let (ok, stdout, stderr) = run_cli(
        &ws,
        &[
            "sync",
            "--all",
            "--yes",
            "--actor",
            "alice",
            "--workspace-file",
            manifest_arg.to_str().expect("manifest path"),
            "--token-for",
            &format!("alpha={token_a}"),
            "--token-for",
            &format!("beta={token_b}"),
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(ok, "stderr: {stderr} stdout: {stdout}");
    let report: Value = serde_json::from_str(&stdout).expect("json report");
    let results = report["results"].as_array().expect("results");
    assert_eq!(results.len(), 2, "{report}");
    assert_eq!(results[0]["label"], json!("alpha"));
    assert_eq!(results[0]["ok"], json!(true), "{report}");
    assert_eq!(results[1]["label"], json!("beta"));
    assert_eq!(results[1]["ok"], json!(true), "{report}");
    assert_eq!(load(&root_a, "TASK-1").title, "Alpha Local");
    assert_eq!(load(&root_a, "TASK-1").status, "In Progress");
    assert_eq!(load(&root_b, "TASK-1").title, "Beta Local");

    // Isolation: a broken beta token must not stop alpha, and the
    // run reports the failure per project with exit 1.
    let root_c = ws.join("c");
    let root_d = ws.join("d");
    for root in [&root_c, &root_d] {
        for dir in [
            "backlog/tasks",
            "backlog/archive/tasks",
            "backlog/milestones",
            "backlog/archive/milestones",
            "backlog/drafts",
            "backlog/docs",
            "backlog/decisions",
        ] {
            fs::create_dir_all(root.join(dir)).expect("project dir");
        }
        fs::write(
            root.join("backlog/config.yml"),
            "\"project_name\": \"WS2\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n",
        )
        .expect("config");
        write_task(root, "TASK-1", "Gamma");
    }
    fs::write(
        ws.join("backlog-workspace.yml"),
        "projects:\n  alpha: {path: c}\n  beta: {path: d}\n",
    )
    .expect("manifest 2");
    let token_c = preview(
        &root_c,
        vec![(
            "TASK-1".to_string(),
            ChangeEdit {
                title: Some("Gamma Local".to_string()),
                ..ChangeEdit::default()
            },
        )],
    );
    let (ok, stdout, stderr) = run_cli(
        &ws,
        &[
            "sync",
            "--all",
            "--yes",
            "--actor",
            "alice",
            "--workspace-file",
            manifest_arg.to_str().expect("manifest path"),
            "--token-for",
            &format!("alpha={token_c}"),
            "--token-for",
            "beta=hdbprev1-garbage",
            "--json",
            "--now",
            &NOW.to_string(),
        ],
    );
    assert!(!ok, "a failed project must fail the run: {stdout} {stderr}");
    let report: Value = serde_json::from_str(&stdout).expect("json report");
    let results = report["results"].as_array().expect("results");
    assert_eq!(results.len(), 2, "{report}");
    assert_eq!(results[0]["ok"], json!(true), "{report}");
    assert_eq!(results[1]["ok"], json!(false), "{report}");
    assert_eq!(
        load(&root_c, "TASK-1").title,
        "Gamma Local",
        "alpha still published"
    );
    assert_eq!(load(&root_d, "TASK-1").title, "Gamma", "beta untouched");
    let _ = fs::remove_dir_all(&ws);
}
