//! Integration tests for the HDB-10 project decisions and task questions surface:
//! decision lifecycle and configured statuses, ask/answer/needsFeedback,
//! idempotent promotion, interrupted-link recovery, reused identifiers and
//! workspace-compatible metadata preservation.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Decisions Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

fn unique_project(tag: &str, extra_config: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb10-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/decisions",
        "backlog/archive/decisions",
        "backlog/drafts",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        format!("{CONFIG}{extra_config}"),
    )
    .expect("write config");
    root
}

fn write_file(project: &Path, relative: &str, content: &str) -> PathBuf {
    let path = project.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(&path, content).expect("write fixture");
    path
}

fn write_bytes(project: &Path, relative: &str, content: &[u8]) -> PathBuf {
    let path = project.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(&path, content).expect("write fixture bytes");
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

fn read(project: &Path, relative: &str) -> String {
    fs::read_to_string(project.join(relative)).expect("read file")
}

fn ok_json(output: &Output) -> serde_json::Value {
    assert!(
        output.status.success(),
        "command failed: {}",
        stderr(output)
    );
    serde_json::from_str(&stdout(output)).expect("valid JSON output")
}

#[test]
fn decision_lifecycle_reproduces_sections_json_plain_and_errors() {
    let project = unique_project("decision-lifecycle", "");
    let created = run(
        &project,
        &[
            "decision",
            "create",
            "Use Postgres",
            "--context",
            "Need a database",
            "--decision",
            "Use Postgres",
            "--consequences",
            "One primary",
            "--alternatives",
            "SQLite",
            "-s",
            "accepted",
        ],
    );
    assert!(created.status.success(), "{}", stderr(&created));
    assert_eq!(stdout(&created), "Created decision decision-1\n");
    let plain = run(&project, &["decision", "view", "1", "--plain"]);
    let expected_plain = format!(
        "decision-1 - Use Postgres\nDate: {}\nStatus: accepted\n\n## Context\n\nNeed a database\n\n## Decision\n\nUse Postgres\n\n## Consequences\n\nOne primary\n\n## Alternatives\n\nSQLite\n\n",
        http_date(&project, "decision-1", "Use Postgres")
    );
    assert_eq!(stdout(&plain), expected_plain);
    let view = ok_json(&run(
        &project,
        &["decision", "view", "decision-1", "--json"],
    ));
    assert_eq!(view["schemaVersion"], 1);
    assert_eq!(view["kind"], "decision-view");
    assert_eq!(view["decision"]["status"], "accepted");
    assert_eq!(view["decision"]["supersededBy"], serde_json::Value::Null);
    let raw = view["decision"]["content"].as_str().expect("content");
    assert!(raw.contains("<!-- SECTION:CONTEXT:BEGIN -->"));
    assert!(raw.contains(
        "<!-- SECTION:ALTERNATIVES:BEGIN -->\nSQLite\n<!-- SECTION:ALTERNATIVES:END -->"
    ));
    assert!(!stdout(&plain).contains("<!-- SECTION:"));

    for (title, status) in [("Plain choice", "proposed"), ("Use Redis", "rejected")] {
        let args = if status == "proposed" {
            vec!["decision", "create", title]
        } else {
            vec!["decision", "create", title, "-s", status]
        };
        assert!(run(&project, &args).status.success());
    }
    let list = run(&project, &["decision", "list", "--plain"]);
    assert_eq!(
        stdout(&list),
        "decision-1 - Use Postgres (accepted)\ndecision-2 - Plain choice (proposed)\ndecision-3 - Use Redis (rejected)\n"
    );
    let page = ok_json(&run(
        &project,
        &[
            "decision",
            "list",
            "--skip",
            "1",
            "--max-count",
            "1",
            "--json",
        ],
    ));
    assert_eq!(page["total"], 3);
    assert_eq!(page["nextSkip"], 2);
    assert_eq!(page["decisions"].as_array().unwrap().len(), 1);
    let page_plain = run(&project, &["decision", "list", "--max-count", "2"]);
    assert!(stdout(&page_plain)
        .ends_with("Showing 1-2 of 3 items. Next: backlog decision list --max-count 2 --skip 2\n"));

    let edited = run(
        &project,
        &[
            "decision",
            "edit",
            "1",
            "--title",
            "Use Postgres 16",
            "--context",
            "Updated context",
            "--alternatives",
            "",
        ],
    );
    assert!(edited.status.success(), "{}", stderr(&edited));
    assert_eq!(stdout(&edited), "Updated decision decision-1\n");
    let updated = ok_json(&run(&project, &["decision", "view", "1", "--json"]));
    assert_eq!(updated["decision"]["title"], "Use Postgres 16");
    let content = updated["decision"]["content"].as_str().expect("content");
    assert!(content.contains("Updated context"));
    assert!(!content.contains("SQLite"));
    assert!(updated["decision"]["updatedAt"].is_string());

    let superseded = run(
        &project,
        &[
            "decision",
            "edit",
            "1",
            "-s",
            "superseded",
            "--superseded-by",
            "decision-3",
        ],
    );
    assert!(superseded.status.success(), "{}", stderr(&superseded));
    let listed = run(&project, &["decision", "list", "--plain"]);
    assert!(stdout(&listed)
        .contains("decision-1 - Use Postgres 16 (superseded) [superseded by decision-3]"));
    let cleared = run(&project, &["decision", "edit", "1", "--superseded-by", ""]);
    assert!(cleared.status.success(), "{}", stderr(&cleared));
    let superseded_json = ok_json(&run(&project, &["decision", "view", "1", "--json"]));
    assert_eq!(
        superseded_json["decision"]["supersededBy"],
        serde_json::Value::Null
    );
    let invalid = run(&project, &["decision", "edit", "1", "-s", "bogus"]);
    assert_eq!(invalid.status.code(), Some(1));
    assert_eq!(
        stderr(&invalid),
        "Invalid status: bogus. Valid statuses are: proposed, accepted, rejected, superseded\n"
    );

    let archived = run(&project, &["decision", "archive", "2"]);
    assert_eq!(stdout(&archived), "Archived decision decision-2\n");
    assert!(!stdout(&run(&project, &["decision", "list", "--plain"])).contains("Plain choice"));
    let archived_plain = run(&project, &["decision", "view", "2", "--plain"]);
    assert!(stdout(&archived_plain).contains("Archived — read-only. Restore before editing."));
    let archived_json = ok_json(&run(&project, &["decision", "view", "2", "--json"]));
    assert_eq!(archived_json["decision"]["archived"], true);
    let archived_edit = run(&project, &["decision", "edit", "2", "--title", "Nope"]);
    assert_eq!(archived_edit.status.code(), Some(1));
    assert!(stderr(&archived_edit).contains("backlog decision restore decision-2"));
    let archived_again = run(&project, &["decision", "archive", "2"]);
    assert_eq!(archived_again.status.code(), Some(1));
    assert!(run(&project, &["decision", "restore", "2"])
        .status
        .success());
    assert!(run(&project, &["decision", "archive", "2"])
        .status
        .success());
    let deleted = run(&project, &["decision", "delete", "2"]);
    assert_eq!(stdout(&deleted), "Deleted decision decision-2\n");
    let reused = run(&project, &["decision", "create", "Reused id"]);
    assert_eq!(stdout(&reused), "Created decision decision-4\n");
    assert!(run(&project, &["decision", "archive", "4"])
        .status
        .success());
    let deleted_top = run(&project, &["decision", "delete", "4"]);
    assert_eq!(stdout(&deleted_top), "Deleted decision decision-4\n");
    let reused_again = run(&project, &["decision", "create", "Reused id again"]);
    assert_eq!(stdout(&reused_again), "Created decision decision-4\n");

    let missing = run(&project, &["decision", "view", "99", "--plain"]);
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(stderr(&missing), "Decision 99 not found.\n");
    let empty = run(&project, &["decision", "create", ""]);
    assert_eq!(empty.status.code(), Some(1));
    assert_eq!(stderr(&empty), "Decision title cannot be empty.\n");
    let absent = run(&project, &["decision", "create"]);
    assert_eq!(absent.status.code(), Some(1));
    assert_eq!(
        stderr(&absent),
        "error: missing required argument 'title'\nRun with --help to see accepted fields and examples.\n"
    );
}

fn http_date(project: &Path, id: &str, title: &str) -> String {
    let view = ok_json(&run(project, &["decision", "view", id, "--json"]));
    assert_eq!(view["decision"]["title"], title);
    view["decision"]["date"].as_str().expect("date").to_string()
}

#[test]
fn configured_statuses_and_frontmatter_workspace_metadata_are_preserved() {
    let project = unique_project(
        "status-config",
        "decision_statuses: [\"Reviewing\", \"Proposed\", \"see #12\"]\n",
    );
    let config_get = run(&project, &["config", "get", "decisionStatuses"]);
    assert_eq!(stdout(&config_get), "Reviewing, Proposed, see #12\n");
    let config_list = run(&project, &["config", "list"]);
    assert!(stdout(&config_list).contains("decisionStatuses: [Reviewing, Proposed, see #12]"));
    let config_set = run(&project, &["config", "set", "decisionStatuses", "[]"]);
    assert_eq!(config_set.status.code(), Some(1));
    assert!(stderr(&config_set).contains("decisionStatuses cannot be set directly"));

    assert!(run(&project, &["decision", "create", "Defaults"])
        .status
        .success());
    let invalid_create = run(&project, &["decision", "create", "Bad", "-s", "accepted"]);
    assert_eq!(invalid_create.status.code(), Some(1));
    assert_eq!(
        stderr(&invalid_create),
        "Invalid status: accepted. Valid statuses are: Reviewing, Proposed, see #12\n"
    );
    assert_eq!(
        stdout(&run(&project, &["decision", "list", "--plain"])),
        "decision-1 - Defaults (Proposed)\n"
    );
    assert!(run(
        &project,
        &["decision", "edit", "DECISION-001", "-s", "reviewing"]
    )
    .status
    .success());
    assert_eq!(
        stdout(&run(&project, &["decision", "list", "--plain"])),
        "decision-1 - Defaults (Reviewing)\n"
    );
    assert!(run(
        &project,
        &["decision", "edit", "decision-1", "-s", "see #12"]
    )
    .status
    .success());
    let file = project.join("backlog/decisions/decision-1 - Defaults.md");
    assert!(fs::read_to_string(&file)
        .unwrap()
        .contains("status: 'see #12'\n"));
    let before_invalid = fs::read(&file).unwrap();
    let invalid_edit = run(&project, &["decision", "edit", "1", "-s", "elsewhere"]);
    assert_eq!(invalid_edit.status.code(), Some(1));
    assert_eq!(fs::read(&file).unwrap(), before_invalid);

    let crlf_path = write_bytes(
        &project,
        "backlog/decisions/decision-2 - Crlf.md",
        "\u{feff}---\r\nid: decision-2\r\ntitle: Crlf\r\nstatus: accepted\r\nowner: team\r\n---\r\n\r\n## Context\r\n".as_bytes(),
    );
    assert!(run(&project, &["decision", "edit", "2", "-s", "Reviewing"])
        .status
        .success());
    let crlf = fs::read(&crlf_path).unwrap();
    assert!(crlf.starts_with("\u{feff}---\r\n".as_bytes()));
    let crlf_text = String::from_utf8(crlf).unwrap();
    assert!(crlf_text.contains("status: Reviewing\r\n"));
    assert!(crlf_text.contains("owner: team\r\n"));
    assert!(!crlf_text.replace("\r\n", "").contains('\n'));
    assert!(!crlf_text.replace("\r\n", "").contains('\r'));

    let legacy_before = "---\nid: decision-3\ntitle: Legacy\ndate: '2026-01-01'\nstatus: accepted\nowner: platform-team\nreview:\n  cadence: yearly\n---\n\n## Context\n\nLegacy body.\n\n## Revisit trigger\n\nLater.\n";
    let legacy_path = write_file(
        &project,
        "backlog/decisions/decision-3 - Legacy.md",
        legacy_before,
    );
    assert!(run(&project, &["decision", "edit", "3", "-s", "Reviewing"])
        .status
        .success());
    let migrated = fs::read_to_string(&legacy_path).unwrap();
    assert!(migrated.contains("status: Reviewing"));
    assert!(migrated.contains("owner: platform-team"));
    assert!(migrated.contains("cadence: yearly"));
    assert!(migrated.contains("## Revisit trigger"));
    assert!(migrated.contains("<!-- SECTION:CONTEXT:BEGIN -->"));
    assert!(run(&project, &["decision", "edit", "3", "-s", "Reviewing"])
        .status
        .success());
    assert_eq!(fs::read_to_string(&legacy_path).unwrap(), migrated);

    let promo = "22222222-2222-4222-8222-222222222222";
    let metadata = format!(
        "---\n# Keep this decision header note\n\nid: decision-4\ntitle: Moved choice\ndate: '2026-01-01T00:00:00Z'\nstatus: accepted\nowner: team # keep\nsource_question: TASK-1#q1\nanswer_promotion: {promo}\nsource_project: api\nsource_decision: decision-9\ncustom_map:\n  nested: value\n---\n## Context\n\n<!-- SECTION:CONTEXT:BEGIN -->\nFrom workspace\n<!-- SECTION:CONTEXT:END -->\n\n## Decision\n\n<!-- SECTION:DECISION:BEGIN -->\nKeep provenance.\n<!-- SECTION:DECISION:END -->\n\n## Consequences\n\n<!-- SECTION:CONSEQUENCES:BEGIN -->\n<!-- SECTION:CONSEQUENCES:END -->\n"
    );
    let metadata_path = write_file(
        &project,
        "backlog/decisions/decision-4 - Moved-choice.md",
        &metadata,
    );
    write_file(
        &project,
        "backlog/tasks/task-1 - Moved-source.md",
        &format!(
            "---\nid: TASK-1\ntitle: Moved source\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nordinal: 1000\n---\n\n## Questions & answers\n\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01T00:00:00Z\n\n> Which store?\n\nAnswered 2026-01-01T00:00:00Z\n\n> Shared store.\n\nDecision: decision-4 <!-- promotion: {promo} -->\n<!-- SECTION:QUESTIONS:END -->\n"
        ),
    );
    let workspace_plain = run(&project, &["decision", "view", "4", "--plain"]);
    assert!(stdout(&workspace_plain).contains("Source question: api/TASK-1#q1"));
    let workspace_json = ok_json(&run(&project, &["decision", "view", "4", "--json"]));
    assert_eq!(workspace_json["decision"]["sourceProject"], "api");
    assert_eq!(workspace_json["decision"]["sourceDecisionId"], "decision-9");
    assert_eq!(
        workspace_json["decision"]["sourceQuestion"]["taskId"],
        "TASK-1"
    );
    assert!(run(
        &project,
        &["decision", "edit", "4", "--context", "Edited context"]
    )
    .status
    .success());
    let edited = fs::read_to_string(&metadata_path).unwrap();
    assert!(edited.contains("# Keep this decision header note"));
    assert!(edited.contains("owner: team # keep"));
    assert!(edited.contains("source_project: api"));
    assert!(edited.contains("source_decision: decision-9"));
    assert!(edited.contains("nested: value"));
    assert!(edited.contains("Edited context"));
    assert!(run(&project, &["decision", "archive", "4"])
        .status
        .success());
    let archived_view = ok_json(&run(&project, &["decision", "view", "4", "--json"]));
    assert_eq!(archived_view["decision"]["archived"], true);
    assert_eq!(archived_view["decision"]["sourceProject"], "api");
    assert!(run(&project, &["decision", "restore", "4"])
        .status
        .success());
    assert_eq!(
        fs::read_to_string(&metadata_path)
            .unwrap()
            .contains("source_decision: decision-9"),
        true
    );
}

#[test]
fn ask_answer_needs_feedback_and_promotion_are_idempotent() {
    let project = unique_project("questions", "");
    let task = run(&project, &["task", "create", "Fix login", "--plain"]);
    assert!(task.status.success(), "{}", stderr(&task));
    let ask_one = run(
        &project,
        &[
            "task",
            "ask",
            "TASK-1",
            "What now?",
            "--author",
            "@sam",
            "--plain",
        ],
    );
    assert_eq!(stdout(&ask_one), "Asked Q1 on TASK-1.\n");
    let ask_two = run(
        &project,
        &[
            "task",
            "ask",
            "TASK-1",
            "First line\nSecond line",
            "--plain",
        ],
    );
    assert_eq!(stdout(&ask_two), "Asked Q2 on TASK-1.\n");
    let task_path = project.join("backlog/tasks/task-1 - Fix-login.md");
    let body = fs::read_to_string(&task_path).unwrap();
    assert!(body.contains("<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1"));
    assert!(body.contains("Asked "));
    assert!(body.contains(" by @sam\n\n> What now?"));
    assert!(body.contains("### Q2"));
    assert!(body.contains("> First line\n> Second line"));

    let asked_json = ok_json(&run(&project, &["task", "view", "TASK-1", "--json"]));
    assert_eq!(asked_json["task"]["needsFeedback"], true);
    let questions = asked_json["task"]["questions"]
        .as_array()
        .expect("questions");
    assert_eq!(questions.len(), 2);
    assert_eq!(questions[0]["index"], 1);
    assert_eq!(questions[0]["body"], "What now?");
    assert_eq!(questions[0]["author"], "@sam");
    assert_eq!(questions[0]["answer"], serde_json::Value::Null);
    assert!(questions[0].get("decisionId").is_none());

    let needs = run(&project, &["task", "list", "--needs-feedback", "--plain"]);
    assert!(stdout(&needs).contains("TASK-1 - Fix login"));
    let missing_q = run(&project, &["task", "answer", "TASK-1", "9", "Nope"]);
    assert_eq!(missing_q.status.code(), Some(1));
    assert_eq!(stderr(&missing_q), "Question Q9 not found on TASK-1.\n");
    let answer_one = run(
        &project,
        &[
            "task", "answer", "TASK-1", "1", "Do it", "--author", "@alex", "--plain",
        ],
    );
    assert_eq!(stdout(&answer_one), "Answered Q1 on TASK-1.\n");
    let repeated = run(&project, &["task", "answer", "TASK-1", "1", "Again"]);
    assert_eq!(repeated.status.code(), Some(1));
    assert_eq!(stderr(&repeated), "Question Q1 already has an answer.\n");
    assert!(stdout(&run(
        &project,
        &["task", "list", "--needs-feedback", "--plain"]
    ))
    .contains("TASK-1 - Fix login"));
    assert_eq!(
        stdout(&run(
            &project,
            &["task", "answer", "TASK-1", "2", "Use UTC", "--plain"]
        )),
        "Answered Q2 on TASK-1.\n"
    );
    assert_eq!(
        stdout(&run(
            &project,
            &["task", "list", "--needs-feedback", "--plain"]
        )),
        "No tasks found.\n"
    );
    assert_eq!(
        ok_json(&run(&project, &["task", "view", "TASK-1", "--json"]))["task"]["needsFeedback"],
        false
    );
    assert_eq!(
        stdout(&run(
            &project,
            &["task", "ask", "TASK-1", "Still open?", "--plain"]
        )),
        "Asked Q3 on TASK-1.\n"
    );
    assert!(stdout(&run(
        &project,
        &["task", "list", "--needs-feedback", "--plain"]
    ))
    .contains("TASK-1 - Fix login"));
    let promote_unanswered = run(
        &project,
        &["task", "promote-answer", "TASK-1", "3", "--plain"],
    );
    assert_eq!(promote_unanswered.status.code(), Some(1));
    assert_eq!(
        stderr(&promote_unanswered),
        "Task TASK-1 has no answered question Q3.\n"
    );
    assert!(run(
        &project,
        &["task", "answer", "TASK-1", "3", "Final", "--plain"]
    )
    .status
    .success());
    assert_eq!(
        stdout(&run(
            &project,
            &["task", "list", "--needs-feedback", "--plain"]
        )),
        "No tasks found.\n"
    );

    let promoted = run(
        &project,
        &[
            "task",
            "promote-answer",
            "TASK-1",
            "1",
            "--title",
            "Store dates in UTC",
            "--decision",
            "Store and export dates in UTC.",
            "--plain",
        ],
    );
    assert_eq!(stdout(&promoted), "decision-1 - Store dates in UTC\n");
    let linked = fs::read_to_string(&task_path).unwrap();
    assert!(linked.contains("Decision: decision-1 <!-- promotion: "));
    let decision_text = read(
        &project,
        "backlog/decisions/decision-1 - Store-dates-in-UTC.md",
    );
    assert!(decision_text.contains("source_question: TASK-1#q1"));
    assert!(decision_text.contains("answer_promotion: "));
    assert!(decision_text.contains("Store and export dates in UTC."));
    assert!(
        run(&project, &["decision", "edit", "1", "--title", "New title"])
            .status
            .success()
    );
    let repeated_promote = run(
        &project,
        &[
            "task",
            "promote-answer",
            "TASK-1",
            "1",
            "--title",
            "Do not overwrite",
            "--plain",
        ],
    );
    assert_eq!(stdout(&repeated_promote), "decision-1 - New title\n");
    assert_eq!(
        stdout(&run(&project, &["decision", "list", "--plain"])),
        "decision-1 - New title (proposed)\n"
    );
    let task_plain = run(&project, &["task", "view", "TASK-1", "--plain"]);
    assert!(stdout(&task_plain).contains("Project decision: decision-1"));
}

#[test]
fn interrupted_promotion_recovers_and_reused_ids_never_relink_old_answers() {
    let project = unique_project("promotion-recovery", "");
    let promo = "11111111-1111-4111-8111-111111111111";
    let pending_task = format!(
        "---\nid: TASK-1\ntitle: Export dates\nstatus: In Progress\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nordinal: 1000\n---\n\n## Questions & answers\n\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01T00:00:00Z by @agent\n\n> Which timezone?\n\nAnswered 2026-01-01T00:00:00Z by @alex\n\n> Use UTC.\n\nPromoting to: decision-1 <!-- promotion: {promo} -->\n<!-- SECTION:QUESTIONS:END -->\n"
    );
    let published = format!(
        "---\nid: decision-1\ntitle: The new rule\nstatus: proposed\ndate: '2026-01-01T00:00:00Z'\nsource_question: TASK-1#q1\nanswer_promotion: {promo}\n---\n## Context\n\n<!-- SECTION:CONTEXT:BEGIN -->\n<!-- SECTION:CONTEXT:END -->\n\n## Decision\n\n<!-- SECTION:DECISION:BEGIN -->\nUse UTC.\n<!-- SECTION:DECISION:END -->\n\n## Consequences\n\n<!-- SECTION:CONSEQUENCES:BEGIN -->\n<!-- SECTION:CONSEQUENCES:END -->\n"
    );
    let task_path = write_file(
        &project,
        "backlog/tasks/task-1 - Export-dates.md",
        &pending_task,
    );
    let decision_path = write_file(
        &project,
        "backlog/decisions/decision-1 - The-new-rule.md",
        &published,
    );
    let recovered = run(
        &project,
        &["task", "promote-answer", "TASK-1", "1", "--plain"],
    );
    assert_eq!(stdout(&recovered), "decision-1 - The new rule\n");
    assert_eq!(fs::read_to_string(&decision_path).unwrap(), published);
    let linked = fs::read_to_string(&task_path).unwrap();
    assert!(linked.contains(&format!("Decision: decision-1 <!-- promotion: {promo} -->")));
    assert!(!linked.contains("Promoting to:"));
    let repeated = run(
        &project,
        &["task", "promote-answer", "TASK-1", "1", "--plain"],
    );
    assert_eq!(stdout(&repeated), "decision-1 - The new rule\n");
    assert_eq!(
        stdout(&run(&project, &["decision", "list", "--plain"])),
        "decision-1 - The new rule (proposed)\n"
    );

    let reused_project = unique_project("reused-decision", "");
    write_file(
        &reused_project,
        "backlog/tasks/task-1 - Reused-decision-link.md",
        &pending_task
            .replace("Promoting to: decision-1", "Decision: decision-1")
            .replace("Action", "Action"),
    );
    write_file(
        &reused_project,
        "backlog/decisions/decision-1 - Unrelated.md",
        "---\nid: decision-1\ntitle: Unrelated\nstatus: proposed\ndate: '2026-01-01T00:00:00Z'\n---\n## Context\n\n<!-- SECTION:CONTEXT:BEGIN -->\n<!-- SECTION:CONTEXT:END -->\n\n## Decision\n\n<!-- SECTION:DECISION:BEGIN -->\nSomething else.\n<!-- SECTION:DECISION:END -->\n\n## Consequences\n\n<!-- SECTION:CONSEQUENCES:BEGIN -->\n<!-- SECTION:CONSEQUENCES:END -->\n",
    );
    let refused = run(
        &reused_project,
        &["task", "promote-answer", "TASK-1", "1", "--plain"],
    );
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(
        stderr(&refused),
        "The project decision linked from TASK-1#q1 (decision-1) is no longer available for this answer.\n"
    );
    let task_plain = run(&reused_project, &["task", "view", "TASK-1", "--plain"]);
    assert!(stdout(&task_plain).contains("Project decision unavailable"));
    let task_json = ok_json(&run(&reused_project, &["task", "view", "TASK-1", "--json"]));
    assert!(task_json["task"]["questions"][0]
        .get("decisionId")
        .is_none());
    assert!(run(&reused_project, &["decision", "archive", "1"])
        .status
        .success());
    assert!(run(&reused_project, &["decision", "delete", "1"])
        .status
        .success());
    assert_eq!(
        stdout(&run(
            &reused_project,
            &["decision", "create", "Replacement reused"]
        )),
        "Created decision decision-1\n"
    );
    let refused_again = run(
        &reused_project,
        &["task", "promote-answer", "TASK-1", "1", "--plain"],
    );
    assert_eq!(refused_again.status.code(), Some(1));
    assert_eq!(
        stderr(&refused_again),
        "The project decision linked from TASK-1#q1 (decision-1) is no longer available for this answer.\n"
    );
    assert!(stdout(&run(
        &reused_project,
        &["task", "view", "TASK-1", "--plain"]
    ))
    .contains("Project decision unavailable"));

    let reused_task_project = unique_project("reused-task", "");
    write_file(
        &reused_task_project,
        "backlog/tasks/task-1 - Different-task.md",
        "---\nid: TASK-1\ntitle: Different task\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-02T00:00:00Z'\nlabels: []\ndependencies: []\nordinal: 1000\n---\n\n## Questions & answers\n\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-02T00:00:00Z\n\n> Another question?\n\nAnswered 2026-01-02T00:00:00Z\n\n> Another answer.\n<!-- SECTION:QUESTIONS:END -->\n",
    );
    write_file(
        &reused_task_project,
        "backlog/decisions/decision-1 - Old.md",
        &published,
    );
    let old_plain = run(&reused_task_project, &["decision", "view", "1", "--plain"]);
    assert!(!stdout(&old_plain).contains("Source question:"));
    let old_json = ok_json(&run(
        &reused_task_project,
        &["decision", "view", "1", "--json"],
    ));
    assert!(old_json["decision"].get("sourceQuestion").is_none());
}

#[test]
fn decision_edit_rewrites_a_flow_style_header_as_block_entries() {
    let project = unique_project("decision-flow", "");
    let source = "---\n{ id: decision-6, title: Flow, status: accepted }\n---\n\n## Context\n\n";
    write_file(&project, "backlog/decisions/decision-6 - Flow.md", source);
    write_file(
        &project,
        "backlog/decisions/decision-1 - Anchor.md",
        "---\nid: decision-1\ntitle: Anchor\nstatus: accepted\n---\n\n## Context\n\n",
    );
    // A status change cannot rewrite a flow mapping in place and must not mutate it.
    let refused = run(&project, &["decision", "edit", "6", "-s", "superseded"]);
    assert_eq!(refused.status.code(), Some(1));
    assert_eq!(
        stderr(&refused),
        "Cannot save decision-6: the \"status\" entry cannot be changed without rewriting other metadata. Edit the reference or its anchor in the file, then try again.\n"
    );
    assert_eq!(
        read(&project, "backlog/decisions/decision-6 - Flow.md"),
        source
    );

    let edited = run(&project, &["decision", "edit", "6", "--title", "Renamed 6"]);
    assert!(edited.status.success(), "{}", stderr(&edited));
    assert_eq!(stdout(&edited), "Updated decision decision-6\n");
    let renamed = read(&project, "backlog/decisions/decision-6 - Renamed-6.md");
    let header: Vec<&str> = renamed.lines().take(5).collect();
    assert_eq!(header[0], "---");
    assert!(header[1].starts_with("updated_date: '"), "{}", header[1]);
    assert_eq!(header[2], "title: Renamed 6");
    assert_eq!(header[3], "id: decision-6");
    assert_eq!(header[4], "status: accepted ");
    assert!(!renamed.contains("{ id: decision-6"), "{}", renamed);
    // The decision keeps its identity and stays addressable after the rewrite.
    let view = run(&project, &["decision", "view", "6", "--plain"]);
    assert!(view.status.success(), "{}", stderr(&view));
    assert!(
        stdout(&view).starts_with("decision-6 - Renamed 6\n"),
        "{}",
        stdout(&view)
    );
    assert!(!project
        .join("backlog/decisions/decision-6 - Flow.md")
        .exists());

    // The rewritten header keeps accepting the other metadata keys.
    let context = run(
        &project,
        &["decision", "edit", "6", "--context", "Fresh context"],
    );
    assert!(context.status.success(), "{}", stderr(&context));
    let superseded = run(&project, &["decision", "edit", "6", "--superseded-by", "1"]);
    assert!(superseded.status.success(), "{}", stderr(&superseded));
    let view = run(&project, &["decision", "view", "6", "--plain"]);
    assert!(view.status.success(), "{}", stderr(&view));
    assert!(
        stdout(&view).contains("Superseded by: decision-1"),
        "{}",
        stdout(&view)
    );
    assert!(stdout(&view).contains("Fresh context"), "{}", stdout(&view));
}

#[test]
fn a_corrupt_decision_keeps_its_slot_and_reserves_its_identifier() {
    let project = unique_project("decision-corrupt", "");
    write_file(
        &project,
        "backlog/decisions/decision-1 - Corrupt.md",
        "not yaml\n",
    );
    let listed = run(&project, &["decision", "list", "--plain"]);
    assert!(listed.status.success(), "{}", stderr(&listed));
    assert_eq!(stdout(&listed), " -  (proposed)\n");

    let viewed = run(&project, &["decision", "view", "1"]);
    assert_eq!(viewed.status.code(), Some(1));
    assert_eq!(stderr(&viewed), "Decision 1 not found.\n");

    let created = run(&project, &["decision", "create", "Fresh"]);
    assert!(created.status.success(), "{}", stderr(&created));
    assert_eq!(stdout(&created), "Created decision decision-2\n");
    assert!(project
        .join("backlog/decisions/decision-1 - Corrupt.md")
        .exists());
}

#[test]
fn a_decision_file_that_is_not_utf8_is_read_lossily_and_refused_on_write() {
    let project = unique_project("decision-utf8", "");
    write_bytes(
        &project,
        "backlog/decisions/decision-1 - Bad.md",
        b"---\nid: decision-1\ntitle: Bad \xff\xfe bytes\nstatus: proposed\n---\n\n## Context\n",
    );
    let listed = run(&project, &["decision", "list", "--plain"]);
    assert!(listed.status.success(), "{}", stderr(&listed));
    assert!(
        stdout(&listed).contains("decision-1 - Bad"),
        "{}",
        stdout(&listed)
    );

    let edited = run(&project, &["decision", "edit", "1", "--title", "Renamed"]);
    assert_eq!(edited.status.code(), Some(1));
    assert_eq!(
        stderr(&edited),
        "Cannot save decision-1: its file is not valid UTF-8 text.\n"
    );
}

#[test]
fn a_negative_question_number_is_reported_as_an_invalid_number() {
    let project = unique_project("question-negative", "");
    write_file(
        &project,
        "backlog/tasks/task-1 - Demo.md",
        "---\nid: TASK-1\ntitle: Demo\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nordinal: 1000\n---\n\n## Questions & answers\n\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01T00:00:00Z\n\n> Which timezone?\n\n<!-- SECTION:QUESTIONS:END -->\n",
    );
    let answered = run(&project, &["task", "answer", "TASK-1", "-1", "Hi"]);
    assert_eq!(answered.status.code(), Some(1));
    assert_eq!(
        stderr(&answered),
        "Question number must be a positive integer (1 or greater). Try 'backlog task answer --help' for options.\n"
    );
    let promoted = run(&project, &["task", "promote-answer", "TASK-1", "-1"]);
    assert_eq!(promoted.status.code(), Some(1));
    assert_eq!(
        stderr(&promoted),
        "Question number must be a positive integer (1 or greater). Try 'backlog task promote-answer --help' for options.\n"
    );
}

#[test]
fn a_task_with_a_corrupt_decision_link_is_reported_as_missing() {
    let project = unique_project("question-corrupt-link", "");
    write_file(
        &project,
        "backlog/tasks/task-1 - Demo.md",
        "---\nid: TASK-1\ntitle: Demo\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nordinal: 1000\n---\n\n## Questions & answers\n\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01T00:00:00Z\n\n> Which timezone?\n\nAnswered 2026-01-01T00:00:00Z\n\n> Use UTC.\n\nDecision: bogus\n<!-- SECTION:QUESTIONS:END -->\n",
    );
    // A file whose questions cannot be parsed never reaches the board, so every
    // question command reports the task as missing.
    let asked = run(&project, &["task", "ask", "TASK-1", "Another question"]);
    assert_eq!(asked.status.code(), Some(1));
    assert_eq!(stderr(&asked), "Task not found: TASK-1\n");

    let answered = run(&project, &["task", "answer", "TASK-1", "1", "New"]);
    assert_eq!(answered.status.code(), Some(1));
    assert_eq!(stderr(&answered), "Task not found: TASK-1\n");

    let promoted = run(&project, &["task", "promote-answer", "TASK-1", "1"]);
    assert_eq!(promoted.status.code(), Some(1));
    assert_eq!(stderr(&promoted), "Task not found: TASK-1\n");

    // A readable task next to the broken one keeps working.
    write_file(
        &project,
        "backlog/tasks/task-2 - Other.md",
        "---\nid: TASK-2\ntitle: Other\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nordinal: 1000\n---\n\n## Description\n\nBody.\n",
    );
    let asked_other = run(&project, &["task", "ask", "TASK-2", "Another question"]);
    assert!(asked_other.status.success(), "{}", stderr(&asked_other));
    assert_eq!(stdout(&asked_other), "Asked Q1 on TASK-2.\n");
}

#[test]
fn duplicated_decision_ids_keep_the_order_the_directory_reports() {
    let project = unique_project("decision-duplicate", "");
    for title in ["A", "B"] {
        write_file(
            &project,
            &format!("backlog/decisions/decision-1 - {title}.md"),
            &format!(
                "---\nid: decision-1\ntitle: {title}\nstatus: proposed\n---\n\n## Context\n\n"
            ),
        );
    }
    let expected: Vec<String> = fs::read_dir(project.join("backlog/decisions"))
        .expect("read decisions dir")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .map(|name| {
            let title = name
                .trim_end_matches(".md")
                .rsplit(" - ")
                .next()
                .unwrap_or("");
            format!("decision-1 - {title} (proposed)")
        })
        .collect();
    let listed = run(&project, &["decision", "list", "--plain"]);
    assert!(listed.status.success(), "{}", stderr(&listed));
    assert_eq!(stdout(&listed), format!("{}\n", expected.join("\n")));
}
