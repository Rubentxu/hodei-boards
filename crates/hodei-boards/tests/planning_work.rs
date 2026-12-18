//! HDB-40 (UX-02) integration: a Kanban project works without
//! iterations and arming planning rewrites only extension lines,
//! assignment preserves foreign frontmatter, known extension
//! identity/links, unknown extension fields and body sections,
//! native hierarchy is distinguished from dependencies, circular
//! parent/dependency links are rejected without writes, the
//! iteration view follows configured statuses with unassigned and
//! not-interpreted work declared (and no invented metrics), and
//! the bulk iteration change previews per task with conflicts
//! kept per task and idempotent retries.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str, config: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb40-{tag}-{}-{nanos}-{counter}",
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
    fs::write(root.join("backlog/config.yml"), config).expect("write config");
    root
}

const CONFIG_EN: &str = "project_name: \"Planning Work Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n";

const CONFIG_ES: &str = "project_name: \"Planificacion\"\ndefault_status: \"Pendiente\"\nstatuses: [\"Pendiente\", \"En curso\", \"Hecho\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\n";

fn write_task(project: &Path, name: &str, content: &str) -> PathBuf {
    let path = project.join("backlog/tasks").join(name);
    fs::write(&path, content).expect("write task fixture");
    path
}

fn task_file(
    id: &str,
    title: &str,
    status: &str,
    assignee_block: &str,
    extra_frontmatter: &str,
    body_extra: &str,
) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\n{assignee_block}created_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n{extra_frontmatter}---\n\n## Description\n\nBody of {id}.\n{body_extra}"
    )
}

fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .env("TMPDIR", std::env::temp_dir())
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

fn run_json(project: &Path, args: &[&str]) -> Value {
    let output = run(project, args);
    assert!(output.status.success(), "{} {:?}", stderr(&output), args);
    serde_json::from_str(&stdout(&output))
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {}", stdout(&output)))
}

fn snapshot(project: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let tasks_dir = project.join("backlog/tasks");
    for entry in fs::read_dir(&tasks_dir).expect("read tasks dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "md") {
            out.insert(
                path.strip_prefix(project).expect("relative").to_path_buf(),
                fs::read(&path).expect("read task bytes"),
            );
        }
    }
    out
}

fn lines(content: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(content)
        .lines()
        .map(str::to_string)
        .collect()
}

fn groups_by_key(view: &Value) -> BTreeMap<String, Value> {
    view["groups"]
        .as_array()
        .expect("groups array")
        .iter()
        .map(|group| {
            (
                group["key"].as_str().expect("group key").to_string(),
                group.clone(),
            )
        })
        .collect()
}

fn item_ids(group: &Value) -> Vec<String> {
    group["items"]
        .as_array()
        .expect("items array")
        .iter()
        .map(|item| item["taskId"].as_str().expect("taskId").to_string())
        .collect()
}

#[test]
fn kanban_project_without_iterations_is_untouched_by_planning() {
    let project = unique_project("kanban", CONFIG_ES);
    let criteria = "\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Mantener criterios\n<!-- AC:END -->\n";
    let first = task_file(
        "TASK-1",
        "Primera",
        "Pendiente",
        "assignee: []\n",
        "",
        criteria,
    );
    write_task(&project, "task-1 - Primera.md", &first);
    write_task(
        &project,
        "task-2 - Segunda.md",
        &task_file("TASK-2", "Segunda", "En curso", "assignee: []\n", "", ""),
    );
    let before = snapshot(&project);

    // The plain Kanban flow works with no iteration configured.
    let listed = run(&project, &["task", "list"]);
    assert!(listed.status.success(), "{}", stderr(&listed));
    assert!(stdout(&listed).contains("TASK-1"), "{}", stdout(&listed));

    // Reading planning views writes nothing.
    let backlog = run_json(&project, &["plan", "backlog", "--json"]);
    assert_eq!(backlog["mode"], "backlog");
    assert_eq!(backlog["totalItems"], 2);
    let groups = groups_by_key(&backlog);
    assert_eq!(item_ids(&groups["unassigned"]), vec!["TASK-1", "TASK-2"]);
    assert_eq!(snapshot(&project), before, "read views must not write");

    // Arming planning on one task changes only its extension lines.
    let assigned = run_json(
        &project,
        &[
            "plan",
            "assign",
            "TASK-1",
            "--iteration",
            "2026-12",
            "--json",
        ],
    );
    assert_eq!(assigned["changed"], true);
    let after = snapshot(&project);
    for (path, bytes) in &before {
        if path.to_string_lossy().contains("task-1") {
            continue;
        }
        assert_eq!(
            after.get(path),
            Some(bytes),
            "other task rewritten: {path:?}"
        );
    }
    let first_after = after
        .iter()
        .find(|(path, _)| path.to_string_lossy().contains("task-1"))
        .expect("task 1 file")
        .1
        .clone();
    let first_after_lines = lines(&first_after);
    let inserted_lines: Vec<&String> = first_after_lines
        .iter()
        .filter(|line| {
            line.starts_with("hodei:")
                || line.starts_with("  schemaVersion:")
                || line.starts_with("  planning:")
                || line.starts_with("    iteration:")
        })
        .collect();
    assert_eq!(
        inserted_lines.len(),
        4,
        "inserted block: {inserted_lines:?}"
    );
    let without_block: Vec<String> = lines(&first_after)
        .into_iter()
        .filter(|line| {
            !line.starts_with("hodei:")
                && !line.starts_with("  schemaVersion:")
                && !line.starts_with("  planning:")
                && !line.starts_with("    iteration:")
        })
        .collect();
    assert_eq!(
        without_block,
        lines(first.as_bytes()),
        "baseline lines must survive verbatim"
    );
    let text = String::from_utf8_lossy(&first_after).into_owned();
    assert!(text.contains("status: Pendiente"), "{text}");
    assert!(text.contains("#1 Mantener criterios"), "{text}");

    let view = run_json(&project, &["plan", "iteration", "2026-12", "--json"]);
    assert_eq!(view["totalItems"], 1);
    assert_eq!(view["groups"][0]["items"][0]["taskId"], "TASK-1");
}

#[test]
fn assign_preserves_foreign_extension_and_document() {
    let project = unique_project("preserve", CONFIG_EN);
    let foreign = "approval:\n  origin:\n    app: example-capture\n  state: awaiting\n  # Keep this comment and the written values.\n  version: 1.10\n  checks: [one, 'two']\n  note: |\n    title: text inside a value\n    ---\nreviewed: 2026-02-01\ncode: 007\nvalues: [one, 'two'] # keep flow style\n";
    let extension = "hodei:\n  schemaVersion: 1\n  identity:\n    account: 'acme'\n    sourceId: 'home-repo'\n    taskId: 'TASK-1'\n    incarnation: 'inc-01'\n  links:\n    - relation: 'evidence'\n      target: 'hrn:hodei:boards:global:acme:WorkItem/TASK-2'\n      provenance: 'https://example.invalid/run/1'\n      revision: 'sha256:abc123'\n  planning:\n    team: 'core'\n    iteration: '2026-11'\n  reviewed_by: keeper\n  delegate: factory\n";
    let body_extra = "\n## Extra Notes\n\nKeep this section byte for byte.\n";
    let original = task_file(
        "TASK-1",
        "Original",
        "To Do",
        "assignee: [@alex]\n",
        &format!("{foreign}{extension}"),
        body_extra,
    );
    let path = write_task(&project, "task-1 - Original.md", &original);

    let report = run_json(
        &project,
        &[
            "plan",
            "assign",
            "TASK-1",
            "--iteration",
            "2027-01",
            "--work-type",
            "bug",
            "--json",
        ],
    );
    assert_eq!(report["changed"], true);
    assert_eq!(report["after"]["iteration"], "2027-01");
    assert_eq!(report["after"]["team"], "core");
    assert_eq!(report["after"]["workType"], "bug");
    let patched = fs::read_to_string(&path).expect("read patched task");
    for kept in [
        "  # Keep this comment and the written values.",
        "    title: text inside a value",
        "    ---",
        "reviewed: 2026-02-01",
        "code: 007",
        "values: [one, 'two'] # keep flow style",
        "    account: 'acme'",
        "    incarnation: 'inc-01'",
        "      target: 'hrn:hodei:boards:global:acme:WorkItem/TASK-2'",
        "  reviewed_by: keeper",
        "  delegate: factory",
        "status: To Do",
        "## Extra Notes",
        "Keep this section byte for byte.",
    ] {
        assert!(patched.contains(kept), "lost content: {kept}\n{patched}");
    }
    // Only the iteration line changed; the workType line is the
    // single insertion inside the planning block.
    let before_lines = lines(original.as_bytes());
    let after_lines = lines(patched.as_bytes());
    assert_eq!(after_lines.len(), before_lines.len() + 1, "{patched}");
    assert!(patched.contains("    workType: 'bug'"), "{patched}");
    assert!(patched.contains("    iteration: '2027-01'"), "{patched}");
    assert!(!patched.contains("2026-11"), "{patched}");

    // The portable export still reads the same identity and the
    // new planning without loss of the known fields.
    let export = run_json(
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
    assert_eq!(export["extension"]["planning"]["iteration"], "2027-01");
    assert_eq!(export["extension"]["planning"]["team"], "core");
    assert_eq!(export["extension"]["identity"]["incarnation"], "inc-01");

    // Repeating the same assignment is a byte-stable no-op.
    let again = run_json(
        &project,
        &[
            "plan",
            "assign",
            "TASK-1",
            "--iteration",
            "2027-01",
            "--work-type",
            "bug",
            "--json",
        ],
    );
    assert_eq!(again["changed"], false);
    assert_eq!(fs::read_to_string(&path).expect("read again"), patched);

    // Clearing one field removes only its line.
    let cleared = run_json(
        &project,
        &["plan", "assign", "TASK-1", "--clear-iteration", "--json"],
    );
    assert_eq!(cleared["changed"], true);
    assert_eq!(cleared["after"]["iteration"], Value::Null);
    assert_eq!(cleared["after"]["team"], "core");
    let final_text = fs::read_to_string(&path).expect("read final");
    assert!(!final_text.contains("iteration:"), "{final_text}");
    assert!(final_text.contains("    team: 'core'"), "{final_text}");
    assert!(final_text.contains("  reviewed_by: keeper"), "{final_text}");
}

#[test]
fn hierarchy_cli_distinguishes_parent_from_dependencies() {
    let project = unique_project("hierarchy", CONFIG_EN);
    write_task(
        &project,
        "task-1 - Parent.md",
        &task_file("TASK-1", "Parent", "To Do", "assignee: []\n", "", ""),
    );
    let child = "---\nid: TASK-2\ntitle: Child\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies:\n  - TASK-3\nparent_task_id: TASK-1\n---\n\n## Description\n\nChild body.\n";
    write_task(&project, "task-2 - Child.md", child);
    write_task(
        &project,
        "task-3 - Blocker.md",
        &task_file("TASK-3", "Blocker", "Done", "assignee: []\n", "", ""),
    );

    let child_view = run_json(&project, &["plan", "hierarchy", "TASK-2", "--json"]);
    assert_eq!(child_view["parentTaskId"], "TASK-1");
    assert_eq!(child_view["ancestors"], serde_json::json!(["TASK-1"]));
    assert_eq!(child_view["childrenTaskIds"], serde_json::json!([]));
    let deps = child_view["dependencies"].as_array().expect("dependencies");
    assert_eq!(deps.len(), 1);
    assert_eq!(deps[0]["taskId"], "TASK-3");
    assert_eq!(deps[0]["resolvedTaskId"], "TASK-3");
    assert_eq!(deps[0]["state"], "resolved-completed");
    assert!(
        !deps.iter().any(|dep| dep["resolvedTaskId"] == "TASK-1"),
        "the parent must never be reported as a dependency: {deps:?}"
    );

    let parent_view = run_json(&project, &["plan", "hierarchy", "TASK-1", "--json"]);
    assert_eq!(
        parent_view["childrenTaskIds"],
        serde_json::json!(["TASK-2"])
    );
    assert_eq!(parent_view["descendants"], serde_json::json!(["TASK-2"]));
    assert_eq!(parent_view["dependencies"], serde_json::json!([]));

    let blocker_view = run_json(&project, &["plan", "hierarchy", "TASK-3", "--json"]);
    assert_eq!(blocker_view["dependents"], serde_json::json!(["TASK-2"]));
    assert_eq!(blocker_view["childrenTaskIds"], serde_json::json!([]));
    assert_eq!(blocker_view["parentTaskId"], Value::Null);

    // The backlog items keep the same distinction.
    let backlog = run_json(&project, &["plan", "backlog", "--json"]);
    let groups = groups_by_key(&backlog);
    let child_item = groups["unassigned"]["items"]
        .as_array()
        .expect("unassigned items")
        .iter()
        .find(|item| item["taskId"] == "TASK-2")
        .expect("child item")
        .clone();
    assert_eq!(child_item["parentTaskId"], "TASK-1");
    assert_eq!(child_item["dependencies"][0]["taskId"], "TASK-3");

    let missing = run(&project, &["plan", "hierarchy", "TASK-99"]);
    assert!(!missing.status.success());
    assert!(
        stderr(&missing).contains("task not found"),
        "{}",
        stderr(&missing)
    );
}

#[test]
fn circular_parent_and_dependency_links_are_rejected_without_writes() {
    let project = unique_project("cycles", CONFIG_EN);
    let planned = |id: &str, parent: &str| {
        format!(
            "---\nid: {id}\ntitle: {id} title\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nparent_task_id: {parent}\nhodei:\n  schemaVersion: 1\n  planning:\n    iteration: '2026-12'\n---\n\n## Description\n\n{id} body.\n"
        )
    };
    write_task(&project, "task-1 - One.md", &planned("TASK-1", "TASK-2"));
    write_task(&project, "task-2 - Two.md", &planned("TASK-2", "TASK-1"));
    let before = snapshot(&project);
    let view = run(&project, &["plan", "iteration", "2026-12"]);
    assert!(!view.status.success(), "{}", stdout(&view));
    assert!(
        stderr(&view).contains("circular parent link"),
        "{}",
        stderr(&view)
    );
    assert!(stderr(&view).contains("TASK-1"), "{}", stderr(&view));
    assert_eq!(snapshot(&project), before, "a rejected view writes nothing");

    // Dependency cycles through the CLI edit path are rejected
    // with the file left unchanged.
    let project2 = unique_project("depcycle", CONFIG_EN);
    write_task(
        &project2,
        "task-1 - One.md",
        &task_file("TASK-1", "One", "To Do", "assignee: []\n", "", ""),
    );
    write_task(
        &project2,
        "task-2 - Two.md",
        &task_file("TASK-2", "Two", "To Do", "assignee: []\n", "", ""),
    );
    let first_edit = run(
        &project2,
        &["task", "edit", "TASK-2", "--depends-on", "TASK-1"],
    );
    assert!(first_edit.status.success(), "{}", stderr(&first_edit));
    let before2 = snapshot(&project2);
    let cyclic_edit = run(
        &project2,
        &["task", "edit", "TASK-1", "--depends-on", "TASK-2"],
    );
    assert!(!cyclic_edit.status.success(), "{}", stdout(&cyclic_edit));
    assert!(
        stderr(&cyclic_edit).contains("cycle"),
        "{}",
        stderr(&cyclic_edit)
    );
    assert_eq!(
        snapshot(&project2),
        before2,
        "a rejected edit writes nothing"
    );

    // A hand-written dependency cycle also rejects the hierarchy
    // view instead of looping.
    let project3 = unique_project("depcyclefile", CONFIG_EN);
    let cyclic = |id: &str, dep: &str| {
        format!(
            "---\nid: {id}\ntitle: {id} title\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: [{dep}]\n---\n\n## Description\n\n{id} body.\n"
        )
    };
    write_task(&project3, "task-1 - One.md", &cyclic("TASK-1", "TASK-2"));
    write_task(&project3, "task-2 - Two.md", &cyclic("TASK-2", "TASK-1"));
    let hierarchy = run(&project3, &["plan", "hierarchy", "TASK-1"]);
    assert!(!hierarchy.status.success(), "{}", stdout(&hierarchy));
    assert!(
        stderr(&hierarchy).contains("circular dependency link"),
        "{}",
        stderr(&hierarchy)
    );
}

#[test]
fn iteration_view_uses_configured_statuses_and_declares_absent_data() {
    let project = unique_project("statuses", CONFIG_ES);
    let planned = |id: &str, title: &str, status: &str, assignee: &str| {
        format!(
            "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: [{assignee}]\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nhodei:\n  schemaVersion: 1\n  planning:\n    iteration: '2026-12'\n---\n\n## Description\n\n{id} body.\n"
        )
    };
    write_task(
        &project,
        "task-1 - Pendiente.md",
        &planned("TASK-1", "Pendiente", "Pendiente", ""),
    );
    write_task(
        &project,
        "task-2 - En curso.md",
        &planned("TASK-2", "En curso", "En curso", ""),
    );
    write_task(
        &project,
        "task-3 - Hecha.md",
        &planned("TASK-3", "Hecha", "Hecho", ""),
    );
    write_task(
        &project,
        "task-4 - Rara.md",
        &planned("TASK-4", "Rara", "Revisando", ""),
    );
    write_task(
        &project,
        "task-5 - Sin asignar.md",
        &task_file(
            "TASK-5",
            "Sin asignar",
            "Pendiente",
            "assignee:\n  - '@alice'\n",
            "",
            "",
        ),
    );
    let unknown_version = "---\nid: TASK-6\ntitle: Futura\nstatus: Pendiente\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nhodei:\n  schemaVersion: 2\n  planning:\n    iteration: '2026-12'\n---\n\n## Description\n\nTASK-6 body.\n";
    write_task(&project, "task-6 - Futura.md", unknown_version);

    let view = run_json(&project, &["plan", "iteration", "2026-12", "--json"]);
    assert_eq!(
        view["configuredStatuses"],
        serde_json::json!(["Pendiente", "En curso", "Hecho"])
    );
    assert_eq!(view["terminalStatus"], "Hecho");
    let groups = groups_by_key(&view);
    assert_eq!(groups["Pendiente"]["class"], "pending");
    assert_eq!(item_ids(&groups["Pendiente"]), vec!["TASK-1"]);
    assert_eq!(groups["En curso"]["class"], "pending");
    assert_eq!(item_ids(&groups["En curso"]), vec!["TASK-2"]);
    assert_eq!(groups["Hecho"]["class"], "completed");
    assert_eq!(item_ids(&groups["Hecho"]), vec!["TASK-3"]);
    assert_eq!(groups["Revisando"]["kind"], "unconfigured-status");
    assert_eq!(item_ids(&groups["Revisando"]), vec!["TASK-4"]);
    // The unknown-version task is not interpreted into the iteration.
    assert_eq!(view["totalItems"], 4);
    for absent in [
        "capacity",
        "storyPoints",
        "individualProductivity",
        "velocity",
    ] {
        assert!(
            view["absentData"]
                .as_array()
                .expect("absentData")
                .iter()
                .any(|value| value == absent),
            "absentData must declare {absent}"
        );
    }
    for group in view["groups"].as_array().expect("groups") {
        for item in group["items"].as_array().expect("items") {
            let object = item.as_object().expect("item object");
            for forbidden in ["storyPoints", "points", "capacity", "velocity"] {
                assert!(
                    !object.contains_key(forbidden),
                    "invented metric {forbidden} on {item}"
                );
            }
        }
    }

    let backlog = run_json(&project, &["plan", "backlog", "--json"]);
    let backlog_groups = groups_by_key(&backlog);
    assert_eq!(
        item_ids(&backlog_groups["2026-12"]),
        vec!["TASK-1", "TASK-2", "TASK-3", "TASK-4"]
    );
    assert_eq!(item_ids(&backlog_groups["unassigned"]), vec!["TASK-5"]);
    assert_eq!(
        item_ids(&backlog_groups["planning-not-interpreted"]),
        vec!["TASK-6"]
    );

    // Planning assignment is never confused with own work: the
    // unassigned-iteration task reaches My Work by assignee only,
    // and planned tasks of others never enter it.
    let mine = run_json(&project, &["work", "my-work", "--actor", "alice", "--json"]);
    let mine_ids: Vec<String> = mine["items"]
        .as_array()
        .expect("my work items")
        .iter()
        .map(|item| item["taskId"].as_str().expect("taskId").to_string())
        .collect();
    assert_eq!(mine_ids, vec!["TASK-5"]);
}

#[test]
fn iteration_view_in_other_project_does_not_show_foreign_tasks() {
    let project_a = unique_project("scope-a", CONFIG_EN);
    write_task(
        &project_a,
        "task-1 - Alpha only.md",
        &task_file(
            "TASK-1",
            "Alpha only",
            "To Do",
            "assignee: []\n",
            "hodei:\n  schemaVersion: 1\n  planning:\n    iteration: '2026-12'\n",
            "",
        ),
    );
    let project_b = unique_project("scope-b", CONFIG_EN);
    write_task(
        &project_b,
        "task-1 - Beta only.md",
        &task_file("TASK-1", "Beta only", "To Do", "assignee: []\n", "", ""),
    );
    let view_b = run_json(&project_b, &["plan", "iteration", "2026-12", "--json"]);
    assert_eq!(view_b["totalItems"], 0);
    assert!(!stdout(&run(&project_b, &["plan", "iteration", "2026-12"])).contains("Alpha only"));
    let backlog_b = run_json(&project_b, &["plan", "backlog", "--json"]);
    let titles: Vec<String> = backlog_b["groups"]
        .as_array()
        .expect("groups")
        .iter()
        .flat_map(|group| group["items"].as_array().expect("items").iter())
        .map(|item| item["title"].as_str().expect("title").to_string())
        .collect();
    assert_eq!(titles, vec!["Beta only"]);
}

#[test]
fn bulk_move_preview_and_per_task_conflicts() {
    let project = unique_project("bulk", CONFIG_EN);
    let open_plain = task_file("TASK-1", "Open plain", "To Do", "assignee: []\n", "", "");
    write_task(&project, "task-1 - Open plain.md", &open_plain);
    let with_iteration = |id: &str, title: &str, status: &str, iteration: &str, extra: &str| {
        format!(
            "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n{extra}hodei:\n  schemaVersion: 1\n  planning:\n    iteration: '{iteration}'\n---\n\n## Description\n\n{id} body.\n"
        )
    };
    write_task(
        &project,
        "task-2 - Open planned.md",
        &with_iteration("TASK-2", "Open planned", "To Do", "2026-11", ""),
    );
    write_task(
        &project,
        "task-3 - Already there.md",
        &with_iteration("TASK-3", "Already there", "To Do", "2026-12", ""),
    );
    write_task(
        &project,
        "task-4 - Completed.md",
        &with_iteration("TASK-4", "Completed", "Done", "2026-11", ""),
    );
    let unknown_version = "---\nid: TASK-5\ntitle: Future version\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nhodei:\n  schemaVersion: 2\n  planning:\n    iteration: '2026-11'\n---\n\n## Description\n\nTASK-5 body.\n";
    write_task(&project, "task-5 - Future version.md", unknown_version);
    write_task(
        &project,
        "task-6 - Cyclic one.md",
        &with_iteration(
            "TASK-6",
            "Cyclic one",
            "To Do",
            "2026-11",
            "parent_task_id: TASK-7\n",
        ),
    );
    write_task(
        &project,
        "task-7 - Cyclic two.md",
        &with_iteration(
            "TASK-7",
            "Cyclic two",
            "To Do",
            "2026-11",
            "parent_task_id: TASK-6\n",
        ),
    );

    let before = snapshot(&project);
    let requested = [
        "plan",
        "move-iteration",
        "2026-12",
        "--tasks",
        "TASK-1,TASK-2,TASK-3,TASK-4,TASK-5,TASK-6,TASK-99",
        "--json",
    ];
    let preview = run_json(&project, &requested);
    assert_eq!(preview["previewOnly"], true);
    assert_eq!(preview["targetIteration"], "2026-12");
    let by_id: BTreeMap<String, Value> = preview["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            (
                entry["taskId"].as_str().expect("taskId").to_string(),
                entry.clone(),
            )
        })
        .collect();
    assert_eq!(by_id["TASK-1"]["action"], "apply");
    assert_eq!(by_id["TASK-1"]["fromIteration"], Value::Null);
    assert_eq!(by_id["TASK-2"]["action"], "apply");
    assert_eq!(by_id["TASK-2"]["fromIteration"], "2026-11");
    assert_eq!(by_id["TASK-3"]["action"], "unchanged");
    assert_eq!(by_id["TASK-4"]["action"], "conflict");
    assert!(
        by_id["TASK-4"]["reason"]
            .as_str()
            .expect("reason")
            .contains("completed"),
        "{:?}",
        by_id["TASK-4"]
    );
    assert_eq!(by_id["TASK-5"]["action"], "conflict");
    assert!(
        by_id["TASK-5"]["reason"]
            .as_str()
            .expect("reason")
            .contains("not interpreted"),
        "{:?}",
        by_id["TASK-5"]
    );
    assert_eq!(by_id["TASK-6"]["action"], "conflict");
    assert!(
        by_id["TASK-6"]["reason"]
            .as_str()
            .expect("reason")
            .contains("circular"),
        "{:?}",
        by_id["TASK-6"]
    );
    assert_eq!(by_id["TASK-99"]["action"], "conflict");
    assert_eq!(snapshot(&project), before, "preview must write nothing");

    let applied = run_json(
        &project,
        &[
            "plan",
            "move-iteration",
            "2026-12",
            "--tasks",
            "TASK-1,TASK-2,TASK-3,TASK-4,TASK-5,TASK-6,TASK-99",
            "--apply",
            "--json",
        ],
    );
    assert_eq!(applied["previewOnly"], false);
    let applied_by_id: BTreeMap<String, Value> = applied["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            (
                entry["taskId"].as_str().expect("taskId").to_string(),
                entry.clone(),
            )
        })
        .collect();
    assert_eq!(applied_by_id["TASK-1"]["action"], "applied");
    assert_eq!(applied_by_id["TASK-2"]["action"], "applied");
    assert_eq!(applied_by_id["TASK-3"]["action"], "unchanged");
    assert_eq!(applied_by_id["TASK-4"]["action"], "conflict");
    assert_eq!(applied_by_id["TASK-5"]["action"], "conflict");
    assert_eq!(applied_by_id["TASK-6"]["action"], "conflict");
    assert_eq!(applied_by_id["TASK-99"]["action"], "conflict");

    let after_apply = snapshot(&project);
    for (path, bytes) in &before {
        let name = path.to_string_lossy().into_owned();
        if name.contains("task-4")
            || name.contains("task-5")
            || name.contains("task-6")
            || name.contains("task-7")
            || name.contains("task-3")
        {
            assert_eq!(
                after_apply.get(path),
                Some(bytes),
                "conflict/unchanged task rewritten: {path:?}"
            );
        }
    }
    // TASK-2 kept every line except its iteration value.
    let task2_before = before
        .iter()
        .find(|(path, _)| path.to_string_lossy().contains("task-2"))
        .expect("task 2 before")
        .1
        .clone();
    let task2_after = after_apply
        .iter()
        .find(|(path, _)| path.to_string_lossy().contains("task-2"))
        .expect("task 2 after")
        .1
        .clone();
    let task2_before_lines = lines(&task2_before);
    let task2_after_lines = lines(&task2_after);
    let changed: Vec<(&String, &String)> = task2_before_lines
        .iter()
        .zip(task2_after_lines.iter())
        .filter(|(left, right)| left != right)
        .collect();
    assert_eq!(
        changed.len(),
        1,
        "only the iteration line may change: {changed:?}"
    );
    assert!(changed[0].1.contains("2026-12"), "{changed:?}");

    // Retrying the same bulk move is byte-stable: moved tasks
    // now report unchanged and no file changes.
    let retried = run_json(
        &project,
        &[
            "plan",
            "move-iteration",
            "2026-12",
            "--tasks",
            "TASK-1,TASK-2,TASK-3,TASK-4,TASK-5,TASK-6,TASK-99",
            "--apply",
            "--json",
        ],
    );
    let retried_by_id: BTreeMap<String, Value> = retried["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .map(|entry| {
            (
                entry["taskId"].as_str().expect("taskId").to_string(),
                entry.clone(),
            )
        })
        .collect();
    assert_eq!(retried_by_id["TASK-1"]["action"], "unchanged");
    assert_eq!(retried_by_id["TASK-2"]["action"], "unchanged");
    assert_eq!(retried_by_id["TASK-4"]["action"], "conflict");
    assert_eq!(snapshot(&project), after_apply, "retry must write nothing");

    // The plain preview also names the conflicts per task.
    let plain = run(
        &project,
        &[
            "plan",
            "move-iteration",
            "2027-01",
            "--task",
            "TASK-4",
            "--task",
            "TASK-1",
        ],
    );
    assert!(plain.status.success(), "{}", stderr(&plain));
    let text = stdout(&plain);
    assert!(text.contains("TASK-4: conflict"), "{text}");
    assert!(text.contains("completed"), "{text}");
}

#[test]
fn bulk_preview_conflicts_on_surgical_shapes() {
    // P2-1: a flow-style, duplicated-field or nested planning
    // block previews as conflict with the writer's own reason
    // (the same reason apply reports), never as apply; only
    // the well-formed task moves.
    let project = unique_project("bulk-surgical", CONFIG_EN);
    let flow = task_file(
        "TASK-1",
        "Flow",
        "To Do",
        "assignee: []\n",
        "hodei:\n  schemaVersion: 1\n  planning: {iteration: '2026-11'}\n",
        "",
    );
    write_task(&project, "task-1 - Flow.md", &flow);
    let duplicated = task_file(
        "TASK-2",
        "Duplicated",
        "To Do",
        "assignee: []\n",
        "hodei:\n  schemaVersion: 1\n  planning:\n    iteration: '2026-11'\n    iteration: '2026-10'\n",
        "",
    );
    write_task(&project, "task-2 - Duplicated.md", &duplicated);
    let nested = task_file(
        "TASK-3",
        "Nested",
        "To Do",
        "assignee: []\n",
        "hodei:\n  schemaVersion: 1\n  planning:\n    iteration:\n      sub: '2026-11'\n",
        "",
    );
    write_task(&project, "task-3 - Nested.md", &nested);
    let well_formed = task_file(
        "TASK-4",
        "Well formed",
        "To Do",
        "assignee: []\n",
        "hodei:\n  schemaVersion: 1\n  planning:\n    iteration: '2026-11'\n",
        "",
    );
    write_task(&project, "task-4 - Well formed.md", &well_formed);

    let by_id = |report: &Value| -> BTreeMap<String, Value> {
        report["entries"]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| {
                (
                    entry["taskId"].as_str().expect("taskId").to_string(),
                    entry.clone(),
                )
            })
            .collect()
    };
    let before = snapshot(&project);
    let preview = run_json(
        &project,
        &[
            "plan",
            "move-iteration",
            "2027-01",
            "--tasks",
            "TASK-1,TASK-2,TASK-3,TASK-4",
            "--json",
        ],
    );
    let preview_by_id = by_id(&preview);
    assert_eq!(preview_by_id["TASK-1"]["action"], "conflict");
    assert!(
        preview_by_id["TASK-1"]["reason"]
            .as_str()
            .expect("reason")
            .contains("flow style"),
        "{:?}",
        preview_by_id["TASK-1"]
    );
    assert_eq!(preview_by_id["TASK-2"]["action"], "conflict");
    assert!(
        preview_by_id["TASK-2"]["reason"]
            .as_str()
            .expect("reason")
            .contains("duplicate planning field 'iteration'"),
        "{:?}",
        preview_by_id["TASK-2"]
    );
    assert_eq!(preview_by_id["TASK-3"]["action"], "conflict");
    assert!(
        preview_by_id["TASK-3"]["reason"]
            .as_str()
            .expect("reason")
            .contains("nested"),
        "{:?}",
        preview_by_id["TASK-3"]
    );
    assert_eq!(preview_by_id["TASK-4"]["action"], "apply");
    assert_eq!(snapshot(&project), before, "preview must write nothing");

    let applied = run_json(
        &project,
        &[
            "plan",
            "move-iteration",
            "2027-01",
            "--tasks",
            "TASK-1,TASK-2,TASK-3,TASK-4",
            "--apply",
            "--json",
        ],
    );
    let applied_by_id = by_id(&applied);
    for id in ["TASK-1", "TASK-2", "TASK-3"] {
        assert_eq!(applied_by_id[id]["action"], "conflict", "{id}");
        assert_eq!(
            applied_by_id[id]["reason"], preview_by_id[id]["reason"],
            "apply reason must match preview for {id}"
        );
    }
    assert_eq!(applied_by_id["TASK-4"]["action"], "applied");
    let after = snapshot(&project);
    for (path, bytes) in &before {
        let name = path.to_string_lossy().into_owned();
        if name.contains("task-1") || name.contains("task-2") || name.contains("task-3") {
            assert_eq!(
                after.get(path),
                Some(bytes),
                "refused task rewritten: {path:?}"
            );
        }
    }
}

#[test]
fn backlog_declares_flow_tabs_and_duplicate_root_not_interpreted() {
    // P2-2/P2-3: flow planning, tab-indented blocks and a
    // duplicated top-level extension key are declared
    // planning-not-interpreted (never unassigned) and are
    // never written through the planning writer.
    let project = unique_project("shape-views", CONFIG_EN);
    let flow = task_file(
        "TASK-1",
        "Flow",
        "To Do",
        "assignee: []\n",
        "hodei:\n  schemaVersion: 1\n  planning: {iteration: '2026-12', team: 'core'}\n",
        "",
    );
    write_task(&project, "task-1 - Flow.md", &flow);
    let tabs = task_file(
        "TASK-2",
        "Tabs",
        "To Do",
        "assignee: []\n",
        "hodei:\n\tschemaVersion: 1\n\tplanning:\n\t\titeration: '2026-12'\n",
        "",
    );
    write_task(&project, "task-2 - Tabs.md", &tabs);
    let dup_root = task_file(
        "TASK-3",
        "Dup root",
        "To Do",
        "assignee: []\n",
        "hodei:\n  schemaVersion: 1\n  planning:\n    iteration: '2026-12'\nhodei:\n  schemaVersion: 1\n  planning:\n    iteration: '2026-11'\n",
        "",
    );
    write_task(&project, "task-3 - Dup root.md", &dup_root);
    let plain = task_file("TASK-4", "Plain", "To Do", "assignee: []\n", "", "");
    write_task(&project, "task-4 - Plain.md", &plain);
    let planned = task_file(
        "TASK-5",
        "Planned",
        "To Do",
        "assignee: []\n",
        "hodei:\n  schemaVersion: 1\n  planning:\n    iteration: '2026-12'\n",
        "",
    );
    write_task(&project, "task-5 - Planned.md", &planned);

    let sorted_ids = |group: &Value| -> Vec<String> {
        let mut ids = item_ids(group);
        ids.sort();
        ids
    };
    let backlog = run_json(&project, &["plan", "backlog", "--json"]);
    let groups = groups_by_key(&backlog);
    assert_eq!(sorted_ids(&groups["unassigned"]), vec!["TASK-4"]);
    assert_eq!(
        sorted_ids(&groups["planning-not-interpreted"]),
        vec!["TASK-1", "TASK-2", "TASK-3"]
    );
    assert_eq!(sorted_ids(&groups["2026-12"]), vec!["TASK-5"]);
    assert!(
        groups["planning-not-interpreted"]["explanation"]
            .as_str()
            .expect("explanation")
            .contains("not interpreted"),
        "{:?}",
        groups["planning-not-interpreted"]
    );

    let view = run_json(&project, &["plan", "iteration", "2026-12", "--json"]);
    assert_eq!(view["totalItems"], 1);
    assert_eq!(item_ids(&groups_by_key(&view)["To Do"]), vec!["TASK-5"]);

    for (id, file) in [
        ("TASK-1", "task-1 - Flow.md"),
        ("TASK-2", "task-2 - Tabs.md"),
        ("TASK-3", "task-3 - Dup root.md"),
    ] {
        let path = project.join("backlog/tasks").join(file);
        let before = fs::read(&path).expect("read fixture");
        let refused = run(
            &project,
            &["plan", "assign", id, "--iteration", "2027-01", "--json"],
        );
        assert!(
            !refused.status.success(),
            "assign to {id} must refuse: {}",
            stdout(&refused)
        );
        assert_eq!(
            fs::read(&path).expect("reread fixture"),
            before,
            "assign to {id} must write nothing"
        );
    }
}
