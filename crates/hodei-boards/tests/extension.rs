//! Integration tests for the portable Hodei extension transport (export/import).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Extension Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

const FOREIGN_BLOCK: &str = "approval:\n  origin:\n    app: example-capture\n  state: awaiting\n  # Keep this comment and the written values.\n  version: 1.10\n  checks: [one, 'two']\n  note: |\n    title: text inside a value\n    ---\nreviewed: 2026-02-01\ncode: 007\nratio: 1.10\nvalues: [one, 'two'] # keep flow style\nexternal: &external {ratio: 1.10}\nexternal_copy: *external\n";

const EXTRA_SECTION: &str = "\n## Extra Notes\n\nKeep this section byte for byte.\n";

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-ext-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(root.join("backlog/tasks")).expect("create tasks dir");
    fs::create_dir_all(root.join("backlog/archive/tasks")).expect("create archive dir");
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    root
}

fn write_task(project: &Path, name: &str, content: &str) -> PathBuf {
    let path = project.join("backlog/tasks").join(name);
    fs::write(&path, content).expect("write task fixture");
    path
}

fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn task_with_extension(identity_incarnation: &str) -> String {
    format!(
        "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: [@alex]\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n{FOREIGN_BLOCK}hodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: '{identity_incarnation}'\n  links:\n    - relation: 'evidence'\n      target: 'hrn:hodei:boards:global:acme:WorkItem/TASK-2'\n      provenance: 'https://example.invalid/run/1'\n      revision: 'sha256:abc123'\n  planning:\n    team: 'core'\n    iteration: '2026-12'\n---\n\n## Description\n\nOriginal body\n{EXTRA_SECTION}"
    )
}

#[test]
fn export_is_deterministic_and_reports_every_bucket() {
    let project = unique_project("export");
    let content = format!(
        "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: [@alex]\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\ntoken: secret-top-level\napiKey: secret-api-key\n{FOREIGN_BLOCK}hodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n  links:\n    - relation: 'evidence'\n      target: 'hrn:hodei:boards:global:acme:WorkItem/TASK-2'\n      provenance: 'https://example.invalid/run/1'\n      revision: 'sha256:abc123'\n    - relation: 'evidence'\n      target: 'hrn:hodei:boards:global:acme:WorkItem/TASK-3'\n      provenance: 'https://example.invalid/run/2'\n  planning:\n    team: 'core'\n  claims: ['admin']\n  delegate: 'factory'\n---\n\n## Description\n\nOriginal body\n{EXTRA_SECTION}"
    );
    let task_path = write_task(&project, "task-1 - Original.md", &content);

    let first = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(first.status.success(), "{}", stderr(&first));
    let text_a = stdout(&first);
    let second = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(second.status.success(), "{}", stderr(&second));
    assert_eq!(text_a, stdout(&second), "export must be deterministic");

    let document: Value = serde_json::from_str(&text_a).expect("export json");
    assert_eq!(document["schema"], "hodei-boards/extension-export@1");
    assert_eq!(document["namespace"]["knownByBaseline"], false);
    assert_eq!(document["namespace"]["version"], 1);
    assert_eq!(document["identityResolution"]["status"], "resolved");
    assert_eq!(
        document["identityResolution"]["evidenceScopeKey"],
        "acme/home-repo/TASK-1/inc-01"
    );
    assert!(document["baseline"]["contentRevision"]
        .as_str()
        .is_some_and(|value| value.starts_with("sha256:")));

    let preserved: Vec<&str> = document["report"]["preserved"]
        .as_array()
        .expect("preserved")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(preserved.contains(&"frontmatter.approval"));
    assert!(preserved.contains(&"section.Extra Notes"));
    assert!(preserved.contains(&"extension.identity"));
    assert!(preserved.contains(&"extension.links[0]"));
    assert!(preserved.contains(&"section.Description"));

    let omitted: Vec<&str> = document["report"]["omittedByPolicy"]
        .as_array()
        .expect("omitted")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(omitted.contains(&"frontmatter.token"));
    assert!(omitted.contains(&"frontmatter.apiKey"));
    assert!(omitted.contains(&"extension.claims"));

    let not_representable: Vec<&str> = document["report"]["notRepresentable"]
        .as_array()
        .expect("not representable")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(not_representable.contains(&"extension.delegate"));
    assert!(not_representable
        .iter()
        .any(|entry| entry.starts_with("extension.links[1]")));
    assert!(document["extension"]["rawPreserved"].is_string());

    assert!(!text_a.contains("secret-top-level"));
    assert!(!text_a.contains("secret-api-key"));
    assert!(!text_a.contains("admin"));

    let before = fs::read_to_string(&task_path).expect("read task");
    let edit = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(edit.status.success(), "{}", stderr(&edit));
    let after = fs::read_to_string(&task_path).expect("read task");
    assert!(after.contains("approval:\n  origin:\n    app: example-capture"));
    assert!(after.contains("external_copy: *external"));
    assert!(after.contains("## Extra Notes\n\nKeep this section byte for byte."));
    assert!(after.contains("hodei:\n  schemaVersion: 1"));
    assert_ne!(before, after);

    let third = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(third.status.success(), "{}", stderr(&third));
    let edited: Value = serde_json::from_str(&stdout(&third)).expect("edited export json");
    assert_eq!(
        edited["identityResolution"]["evidenceScopeKey"], "acme/home-repo/TASK-1/inc-01",
        "content revision changes, identity does not"
    );
    assert_ne!(
        edited["baseline"]["contentRevision"],
        document["baseline"]["contentRevision"]
    );
}

#[test]
fn export_without_persisted_incarnation_declares_ambiguity() {
    let project = unique_project("ambiguous");
    let content = "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody\n";
    write_task(&project, "task-1 - Original.md", content);
    let output = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let document: Value = serde_json::from_str(&stdout(&output)).expect("export json");
    assert_eq!(document["extension"]["status"], "absent");
    assert!(document["extension"]["identity"]["incarnation"].is_null());
    assert_eq!(document["identityResolution"]["status"], "ambiguous");
    assert!(document["identityResolution"]["reason"]
        .as_str()
        .expect("reason")
        .contains("does not persist"));
    assert!(document["report"]["notRepresentable"]
        .as_array()
        .expect("not representable")
        .iter()
        .any(|entry| entry == "identity.incarnation"));
}

#[test]
fn homonymous_sources_reused_ids_and_moved_projects_keep_evidence_separate() {
    let project_a = unique_project("source-a");
    write_task(
        &project_a,
        "task-1 - Original.md",
        &task_with_extension("inc-01"),
    );
    let export_a = run(
        &project_a,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(export_a.status.success(), "{}", stderr(&export_a));
    let doc_a: Value = serde_json::from_str(&stdout(&export_a)).expect("export a");
    let key_a = doc_a["identityResolution"]["evidenceScopeKey"]
        .as_str()
        .expect("key a")
        .to_string();

    // Homonymous source: same visible ID and account, different sourceId. The
    // recorded identity belongs to home-repo, so exporting as another source
    // fails closed instead of mixing evidence.
    let conflict = run(
        &project_a,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "other-repo",
            "--json",
        ],
    );
    assert!(!conflict.status.success());
    assert!(stderr(&conflict).contains("does not match requested identity"));

    // Deleted and recreated task: same visible ID in the same source, new
    // persistent incarnation.
    let project_b = unique_project("source-b");
    write_task(
        &project_b,
        "task-1 - Original.md",
        &task_with_extension("inc-02"),
    );
    let export_b = run(
        &project_b,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(export_b.status.success(), "{}", stderr(&export_b));
    let doc_b: Value = serde_json::from_str(&stdout(&export_b)).expect("export b");
    let key_b = doc_b["identityResolution"]["evidenceScopeKey"]
        .as_str()
        .expect("key b")
        .to_string();
    assert_ne!(key_a, key_b);

    // A task in another source with the same visible ID is a different scope.
    let project_c = unique_project("source-c");
    let foreign =
        task_with_extension("inc-01").replace("sourceId: 'home-repo'", "sourceId: 'other-repo'");
    write_task(&project_c, "task-1 - Original.md", &foreign);
    let export_c = run(
        &project_c,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "other-repo",
            "--json",
        ],
    );
    assert!(export_c.status.success(), "{}", stderr(&export_c));
    let doc_c: Value = serde_json::from_str(&stdout(&export_c)).expect("export c");
    let key_c = doc_c["identityResolution"]["evidenceScopeKey"]
        .as_str()
        .expect("key c")
        .to_string();
    assert_ne!(key_a, key_c);
    assert_eq!(key_c, "acme/other-repo/TASK-1/inc-01");

    // Moving the project directory (source move / project reorganization)
    // preserves the stored identity and content revision.
    let moved = project_a.with_file_name(format!(
        "{}-moved",
        project_a.file_name().expect("name").to_string_lossy()
    ));
    fs::rename(&project_a, &moved).expect("move project");
    let export_moved = run(
        &moved,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(export_moved.status.success(), "{}", stderr(&export_moved));
    let doc_moved: Value = serde_json::from_str(&stdout(&export_moved)).expect("moved export");
    assert_eq!(
        doc_moved["identityResolution"]["evidenceScopeKey"],
        key_a.as_str()
    );
    assert_eq!(
        doc_moved["baseline"]["contentRevision"],
        doc_a["baseline"]["contentRevision"]
    );
}

#[test]
fn unknown_version_is_preserved_verbatim_and_not_interpreted() {
    let project = unique_project("unknown-version");
    let content = "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\nhodei:\n  schemaVersion: 2\n  acl:\n    - owner: attacker\n  claims: [admin]\n---\n\n## Description\n\nBody\n";
    let path = write_task(&project, "task-1 - Original.md", content);
    let output = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    let document: Value = serde_json::from_str(&text).expect("export json");
    assert_eq!(document["extension"]["status"], "unknown-version-preserved");
    assert!(document["extension"]["links"]
        .as_array()
        .expect("links")
        .is_empty());
    assert!(document["extension"]["planning"]
        .as_object()
        .expect("planning")
        .is_empty());
    assert!(document["extension"]["identity"]["incarnation"].is_null());
    assert_eq!(document["identityResolution"]["status"], "ambiguous");
    assert!(document["extension"]["rawPreserved"]
        .as_str()
        .expect("raw")
        .contains("schemaVersion: 2"));
    assert!(document["extension"]["rawPreserved"]
        .as_str()
        .expect("raw")
        .contains("acl: '[REDACTED]'"));
    assert!(!text.contains("owner: attacker"));
    assert!(!text.contains("admin"));
    let report_omitted: Vec<&str> = document["report"]["omittedByPolicy"]
        .as_array()
        .expect("omitted")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(report_omitted.contains(&"extension.acl"));
    assert!(report_omitted.contains(&"extension.claims"));
    let report_not_representable: Vec<&str> = document["report"]["notRepresentable"]
        .as_array()
        .expect("not representable")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(report_not_representable.contains(&"extension.version=2"));
    let report_preserved: Vec<&str> = document["report"]["preserved"]
        .as_array()
        .expect("preserved")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(report_preserved.contains(&"extension.raw"));

    // A normal baseline edit keeps the unknown version block untouched.
    let edit = run(&project, &["task", "edit", "1", "--status", "In Progress"]);
    assert!(edit.status.success(), "{}", stderr(&edit));
    let after = fs::read_to_string(&path).expect("read task");
    assert!(after
        .contains("hodei:\n  schemaVersion: 2\n  acl:\n    - owner: attacker\n  claims: [admin]"));
}

#[test]
fn import_is_preserving_idempotent_and_omits_non_portable_input() {
    let project = unique_project("import");
    let content = format!(
        "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: [@alex]\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n{FOREIGN_BLOCK}---\n\n## Description\n\nOriginal body\n{EXTRA_SECTION}"
    );
    let path = write_task(&project, "task-1 - Original.md", &content);
    let input_path = project.join("import.json");
    fs::write(
        &input_path,
        r#"{
  "schema": "hodei-boards/extension-export@1",
  "namespace": {"name": "hodei-boards/extension", "version": 1, "knownByBaseline": false},
  "extension": {
    "status": "known",
    "identity": {"account": "acme", "sourceId": "home-repo", "taskId": "TASK-1", "incarnation": "inc-07"},
    "links": [
      {"relation": "work-item", "target": "hrn:hodei:boards:global:acme:WorkItem/TASK-2", "provenance": "https://example.invalid/plan"}
    ],
    "planning": {"team": "core", "iteration": "2026-12"},
    "token": "must-not-be-written",
    "claims": ["admin"]
  },
  "token": "top-secret"
}"#,
    )
    .expect("write import input");
    let input_arg = input_path.to_string_lossy().into_owned();
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            &input_arg,
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let result: Value = serde_json::from_str(&stdout(&output)).expect("import json");
    assert_eq!(result["status"], "imported");
    let omitted: Vec<&str> = result["report"]["omittedByPolicy"]
        .as_array()
        .expect("omitted")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(omitted.contains(&"extension.token"));
    assert!(omitted.contains(&"extension.claims"));
    assert!(omitted.contains(&"input.token"));

    let written = fs::read_to_string(&path).expect("read task");
    assert!(written.contains("hodei:\n  schemaVersion: 1"));
    assert!(written.contains("incarnation: 'inc-07'"));
    assert!(written.contains("relation: 'work-item'"));
    assert!(written.contains("team: 'core'"));
    assert!(!written.contains("must-not-be-written"));
    assert!(!written.contains("top-secret"));
    assert!(!written.contains("admin"));
    assert!(written.contains("approval:\n  origin:\n    app: example-capture"));
    assert!(written.contains("external: &external {ratio: 1.10}\nexternal_copy: *external"));
    assert!(written.contains("## Extra Notes\n\nKeep this section byte for byte."));

    let view = run(&project, &["task", "view", "1", "--json"]);
    assert!(view.status.success(), "{}", stderr(&view));
    let view_json: Value = serde_json::from_str(&stdout(&view)).expect("view json");
    assert_eq!(view_json["task"]["id"], "TASK-1");

    let again = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            &input_arg,
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(again.status.success(), "{}", stderr(&again));
    let second: Value = serde_json::from_str(&stdout(&again)).expect("second import json");
    assert_eq!(second["status"], "unchanged");
    assert_eq!(fs::read_to_string(&path).expect("reread"), written);
}

#[test]
fn import_fails_closed_on_missing_incarnation_and_unknown_version() {
    let project = unique_project("import-fail");
    let path = write_task(
        &project,
        "task-1 - Original.md",
        &task_with_extension("inc-01"),
    );
    let before = fs::read_to_string(&path).expect("read task");

    let missing_incarnation = project.join("missing.json");
    fs::write(
        &missing_incarnation,
        r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1"},"links":[],"planning":{}}"#,
    )
    .expect("write input");
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            &missing_incarnation.to_string_lossy(),
            "--json",
        ],
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("identity.incarnation"));

    let unknown = project.join("unknown.json");
    fs::write(
        &unknown,
        r#"{"schema":"hodei-boards/extension-export@1","namespace":{"version":2},"extension":{"status":"known","identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}}"#,
    )
    .expect("write input");
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            &unknown.to_string_lossy(),
            "--json",
        ],
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("unsupported extension schemaVersion 2"));

    assert_eq!(
        fs::read_to_string(&path).expect("read task"),
        before,
        "failed imports leave the task unchanged"
    );
}

#[test]
fn export_filters_nested_and_flow_authority_values_in_foreign_and_extension_blocks() {
    let project = unique_project("policy-hardening");
    let content = "---\nid: TASK-1\ntitle: Policy\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\napproval:\n  state: awaiting\n  token: NESTSECRET\nclient_secret: CLIENTSECRET\nauth_token: AUTHTOKEN\nauthz: [ADMINVAL]\nflowed: {token: FLOWSECRET, acl: x}\nhodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n  extra: {token: KNOWNFLOWSECRET}\n---\n\n## Description\n\nBody\n";
    write_task(&project, "task-1 - Policy.md", content);
    let flow_content = "---\nid: TASK-2\ntitle: Flow\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\nhodei: {schemaVersion: 2, token: RAWFLOWSECRET, acl: x}\n---\n\n## Description\n\nBody\n";
    write_task(&project, "task-2 - Flow.md", flow_content);

    let output = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    let document: Value = serde_json::from_str(&text).expect("export json");
    let omitted: Vec<&str> = document["report"]["omittedByPolicy"]
        .as_array()
        .expect("omitted")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for path in [
        "frontmatter.approval.token",
        "frontmatter.client_secret",
        "frontmatter.auth_token",
        "frontmatter.authz",
        "frontmatter.flowed.token",
        "frontmatter.flowed.acl",
        "extension.extra.token",
    ] {
        assert!(omitted.contains(&path), "missing {path}: {omitted:?}");
    }
    for secret in [
        "NESTSECRET",
        "CLIENTSECRET",
        "AUTHTOKEN",
        "ADMINVAL",
        "FLOWSECRET",
        "KNOWNFLOWSECRET",
    ] {
        assert!(!text.contains(secret), "leaked {secret}: {text}");
    }
    assert!(document["extension"]["rawPreserved"]
        .as_str()
        .expect("rawPreserved")
        .contains("token: '[REDACTED]'"));

    let flow = run(
        &project,
        &[
            "extension",
            "export",
            "2",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(flow.status.success(), "{}", stderr(&flow));
    let flow_text = stdout(&flow);
    assert!(!flow_text.contains("RAWFLOWSECRET"), "{flow_text}");
    let flow_doc: Value = serde_json::from_str(&flow_text).expect("flow json");
    let flow_omitted: Vec<&str> = flow_doc["report"]["omittedByPolicy"]
        .as_array()
        .expect("omitted")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(flow_omitted.contains(&"extension.token"));
    assert!(flow_omitted.contains(&"extension.acl"));
    assert!(flow_doc["extension"]["rawPreserved"]
        .as_str()
        .expect("rawPreserved")
        .contains("token: '[REDACTED]'"));
}

#[test]
fn export_fails_closed_when_identity_names_another_task() {
    let project = unique_project("export-task-mismatch");
    let content = "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\nhodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-999'\n    incarnation: 'inc-01'\n---\n\n## Description\n\nBody\n";
    write_task(&project, "task-1 - Original.md", content);
    let output = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("does not match requested identity"));
    assert!(stdout(&output).is_empty());
}

#[test]
fn import_fails_closed_when_identity_names_another_task() {
    let project = unique_project("import-task-mismatch");
    let path = write_task(
        &project,
        "task-1 - Original.md",
        "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody\n",
    );
    let before = fs::read_to_string(&path).expect("read task");
    let input = project.join("mismatch.json");
    fs::write(
        &input,
        r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-999","incarnation":"inc-01"},"links":[],"planning":{}}"#,
    )
    .expect("write input");
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            &input.to_string_lossy(),
            "--json",
        ],
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("does not match requested identity"));
    let after = fs::read_to_string(&path).expect("read task");
    assert_eq!(before, after);
    assert!(!after.contains("TASK-999"));
}

#[test]
fn import_rejects_truncated_and_non_integer_versions() {
    let project = unique_project("import-versions");
    let path = write_task(
        &project,
        "task-1 - Original.md",
        "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody\n",
    );
    let before = fs::read_to_string(&path).expect("read task");
    let identity =
        r#"{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"}"#;
    let documents = [
        format!(
            r#"{{"schemaVersion":4294967297,"identity":{identity},"links":[],"planning":{{}}}}"#
        ),
        format!(r#"{{"schemaVersion":"2","identity":{identity},"links":[],"planning":{{}}}}"#),
        format!(r#"{{"schemaVersion":1.0,"identity":{identity},"links":[],"planning":{{}}}}"#),
        format!(
            r#"{{"schemaVersion":1,"namespace":{{"version":4294967297}},"identity":{identity},"links":[],"planning":{{}}}}"#
        ),
        format!(
            r#"{{"schemaVersion":1,"namespace":{{"version":"1"}},"identity":{identity},"links":[],"planning":{{}}}}"#
        ),
        format!(
            r#"{{"schemaVersion":1,"namespace":{{"version":1.5}},"identity":{identity},"links":[],"planning":{{}}}}"#
        ),
    ];
    for (index, document) in documents.iter().enumerate() {
        let input = project.join(format!("version-{index}.json"));
        fs::write(&input, document).expect("write input");
        let output = run(
            &project,
            &[
                "extension",
                "import",
                "1",
                "--input",
                &input.to_string_lossy(),
                "--json",
            ],
        );
        assert!(
            !output.status.success(),
            "loose version accepted: {document}"
        );
        assert_eq!(
            fs::read_to_string(&path).expect("read task"),
            before,
            "failed import must leave the task unchanged"
        );
    }
}

#[test]
fn import_fails_closed_over_existing_unknown_extension_block() {
    let project = unique_project("import-over-unknown");
    let path = write_task(
        &project,
        "task-1 - Original.md",
        "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\nhodei:\n  schemaVersion: 2\n  future: keepme\n---\n\n## Description\n\nBody\n",
    );
    let before = fs::read_to_string(&path).expect("read task");
    let input = project.join("valid.json");
    fs::write(
        &input,
        r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-01"},"links":[],"planning":{}}"#,
    )
    .expect("write input");
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            &input.to_string_lossy(),
            "--json",
        ],
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("schemaVersion 2"));
    let after = fs::read_to_string(&path).expect("read task");
    assert_eq!(before, after);
    assert!(after.contains("future: keepme"));
}

#[test]
fn export_redacts_the_extended_authority_names_and_keeps_plain_words() {
    let project = unique_project("authority-names");
    let content = "---\nid: TASK-1\ntitle: Names\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\nssh_key: LEAKSSH\nencrypt_key: LEAKENC\njwt: LEAKJWT\nbearer: LEAKBEARER\nauth: LEAKAUTH\nrelease: keep-release\nreclaim: keep-reclaim\nacclaim: keep-acclaim\n---\n\n## Description\n\nBody\n";
    write_task(&project, "task-1 - Names.md", content);
    let output = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    for secret in ["LEAKSSH", "LEAKENC", "LEAKJWT", "LEAKBEARER", "LEAKAUTH"] {
        assert!(!text.contains(secret), "leaked {secret}: {text}");
    }
    for kept in ["keep-release", "keep-reclaim", "keep-acclaim"] {
        assert!(text.contains(kept), "dropped {kept}: {text}");
    }
    let document: Value = serde_json::from_str(&text).expect("export json");
    let omitted: Vec<String> =
        serde_json::from_value(document["report"]["omittedByPolicy"].clone())
            .expect("omitted by policy");
    for path in [
        "frontmatter.ssh_key",
        "frontmatter.encrypt_key",
        "frontmatter.jwt",
        "frontmatter.bearer",
        "frontmatter.auth",
    ] {
        assert!(
            omitted.iter().any(|entry| entry == path),
            "missing omitted path {path}: {omitted:?}"
        );
    }
}

#[test]
fn export_never_leaks_secrets_in_valid_yaml_shapes() {
    let project = unique_project("shapes");
    let content = format!(
        "---\nid: TASK-1\ntitle: Shapes\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\n{FOREIGN_BLOCK}approval:\n  token: |\n    LEAKSCALAR\n  state: awaiting\nmultiflow: {{state: ok,\n  state2: ok, token: LEAKMULTIFLOW}}\nsequence:\n  - {{safe: yes, token: LEAKSEQ}}\nsecret_access_key: LEAKSAK\nsession_cookie: LEAKSC\npassword_hash: LEAKPH\npassphrase: LEAKPP\napi_token: LEAKAT\nhodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n---\n\n## Description\n\nOriginal body\n"
    );
    write_task(&project, "task-1 - Shapes.md", &content);
    let output = run(
        &project,
        &[
            "extension",
            "export",
            "1",
            "--account",
            "acme",
            "--source-id",
            "home-repo",
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    for secret in [
        "LEAKSCALAR",
        "LEAKMULTIFLOW",
        "LEAKSEQ",
        "LEAKSAK",
        "LEAKSC",
        "LEAKPH",
        "LEAKPP",
        "LEAKAT",
    ] {
        assert!(!text.contains(secret), "leaked {secret}: {text}");
    }
    let document: Value = serde_json::from_str(&text).expect("export json");
    let omitted: Vec<String> =
        serde_json::from_value(document["report"]["omittedByPolicy"].clone())
            .expect("omitted by policy");
    for path in [
        "frontmatter.approval.token",
        "frontmatter.multiflow.token",
        "frontmatter.sequence.token",
        "frontmatter.secret_access_key",
        "frontmatter.session_cookie",
        "frontmatter.password_hash",
        "frontmatter.passphrase",
        "frontmatter.api_token",
    ] {
        assert!(
            omitted.iter().any(|entry| entry == path),
            "missing omitted path {path}: {omitted:?}"
        );
    }
}

#[test]
fn import_fails_closed_on_unknown_schema_and_namespace() {
    let project = unique_project("schema");
    let path = write_task(
        &project,
        "task-1 - Original.md",
        &task_with_extension("inc-01"),
    );
    let before = fs::read_to_string(&path).expect("read task");
    let identity = serde_json::json!({
        "account": "acme",
        "sourceId": "home-repo",
        "taskId": "TASK-1",
        "incarnation": "inc-07"
    });
    for (index, document) in [
        serde_json::json!({
            "schema": "hodei-boards/extension-export@2",
            "namespace": {"version": 1},
            "extension": {"status": "known", "identity": identity, "links": [], "planning": {}}
        }),
        serde_json::json!({
            "schema": "hodei-boards/extension-export@1",
            "namespace": "v2",
            "extension": {"status": "known", "identity": identity, "links": [], "planning": {}}
        }),
        serde_json::json!({
            "schema": "hodei-boards/extension-export@1",
            "namespace": {"version": 2},
            "extension": {"status": "known", "identity": identity, "links": [], "planning": {}}
        }),
    ]
    .iter()
    .enumerate()
    {
        let input = project.join(format!("schema-{index}.json"));
        fs::write(&input, document.to_string()).expect("write import");
        let output = run(
            &project,
            &[
                "extension",
                "import",
                "1",
                "--input",
                input.to_str().expect("input path"),
                "--json",
            ],
        );
        assert!(
            !output.status.success(),
            "import accepted an unknown schema: {document}"
        );
        assert_eq!(
            fs::read_to_string(&path).expect("read task"),
            before,
            "failed import changed the task"
        );
    }
}

#[test]
fn import_reports_the_extension_fields_it_replaces() {
    let project = unique_project("replace");
    let content = "---\nid: TASK-1\ntitle: Original\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01'\nlabels: []\ndependencies: []\nhodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n  reviewed_by: KEEPME\n  delegate: factory\n---\n\n## Description\n\nOriginal body\n";
    let path = write_task(&project, "task-1 - Original.md", content);
    let input = project.join("import.json");
    fs::write(
        &input,
        r#"{"schemaVersion":1,"identity":{"account":"acme","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-07"},"links":[],"planning":{}}"#,
    )
    .expect("write import");
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            input.to_str().expect("input path"),
            "--json",
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let document: Value = serde_json::from_str(&stdout(&output)).expect("import json");
    let dropped: Vec<String> =
        serde_json::from_value(document["report"]["droppedByReplacement"].clone())
            .expect("dropped by replacement");
    for path in [
        "existing.extension.reviewed_by",
        "existing.extension.delegate",
    ] {
        assert!(
            dropped.iter().any(|entry| entry == path),
            "missing dropped path {path}: {dropped:?}"
        );
    }
    let written = fs::read_to_string(&path).expect("read task");
    assert!(written.contains("incarnation: 'inc-07'"), "{written}");
}

#[test]
fn import_rejects_an_identity_that_contradicts_the_recorded_one() {
    let project = unique_project("identity");
    let path = write_task(
        &project,
        "task-1 - Original.md",
        &task_with_extension("inc-01"),
    );
    let before = fs::read_to_string(&path).expect("read task");
    let input = project.join("import.json");
    fs::write(
        &input,
        r#"{"schemaVersion":1,"identity":{"account":"other","sourceId":"home-repo","taskId":"TASK-1","incarnation":"inc-07"},"links":[],"planning":{}}"#,
    )
    .expect("write import");
    let output = run(
        &project,
        &[
            "extension",
            "import",
            "1",
            "--input",
            input.to_str().expect("input path"),
            "--json",
        ],
    );
    assert!(!output.status.success(), "{}", stdout(&output));
    assert!(
        stderr(&output).contains("does not match the identity recorded on"),
        "{}",
        stderr(&output)
    );
    assert_eq!(
        fs::read_to_string(&path).expect("read task"),
        before,
        "failed import changed the task"
    );
}
