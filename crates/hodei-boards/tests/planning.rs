//! Integration tests for HDB-11 planning behavior: readiness and dependency
//! graph, subtasks/ordering/windows, configuration in another language,
//! milestone file management and due-date handling.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn config_english() -> &'static str {
    "project_name: \"Planning Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n"
}

fn config_spanish() -> &'static str {
    "project_name: \"Planificacion\"\ndefault_status: \"Pendiente\"\nstatuses: [\"Pendiente\", \"En curso\", \"Hecho\"]\nlabels: []\npriorities: [\"Alta\", \"Media\", \"Baja\"]\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n"
}

fn unique_project(tag: &str, config: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb11-{tag}-{}-{nanos}-{counter}",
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

fn write_file(project: &Path, relative: &str, content: &str) {
    let path = project.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(&path, content).expect("write fixture");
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

fn parse_json(output: &Output) -> serde_json::Value {
    serde_json::from_str(&stdout(output)).unwrap_or_else(|error| {
        panic!("invalid JSON ({error}): {}", stdout(output));
    })
}

fn seed_graph(project: &Path) {
    let created = "created_date: '2026-01-01T00:00:00Z'";
    let task = |id: &str, title: &str, fields: &str| {
        format!(
            "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\n{created}\nlabels: []\ndependencies: {deps}\n{fields}---\n\n## Description\n\n{title} body.\n",
            status = "To Do",
            deps = "[]",
        )
    };
    write_file(
        project,
        "backlog/tasks/task-1 - Parent Epic.md",
        &task(
            "TASK-1",
            "Parent Epic",
            "priority: high\nordinal: 2\nmilestone: m-0\n",
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-2 - Second Child.md",
        &task(
            "TASK-2",
            "Second Child",
            "priority: low\nordinal: 1\nparent_task_id: TASK-1\nmilestone: m-0\n",
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-3 - First Child.md",
        &format!(
            "---\nid: TASK-3\ntitle: First Child\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-4\npriority: high\nordinal: 3\nparent_task_id: TASK-1\nmilestone: Release Two\n---\n\n## Description\n\nFirst Child body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-4 - Completed Foundation.md",
        &format!(
            "---\nid: TASK-4\ntitle: Completed Foundation\nstatus: Done\nassignee: []\n{created}\nlabels: []\ndependencies: []\npriority: medium\nordinal: 5\nmilestone: m-1\n---\n\n## Description\n\nDone body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-5 - Ready Root.md",
        &format!(
            "---\nid: TASK-5\ntitle: Ready Root\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-4\npriority: low\nordinal: 10\nmilestone: m-1\n---\n\n## Description\n\nReady body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-6 - Pending Dependency.md",
        &format!(
            "---\nid: TASK-6\ntitle: Pending Dependency\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-5\npriority: medium\nordinal: 4\nmilestone: m-1\n---\n\n## Description\n\nPending body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-7 - Missing Dependency.md",
        &format!(
            "---\nid: TASK-7\ntitle: Missing Dependency\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-99\npriority: high\nordinal: 6\nmilestone: Release One\n---\n\n## Description\n\nMissing body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-8 - Archived Terminal Dependent.md",
        &format!(
            "---\nid: TASK-8\ntitle: Archived Terminal Dependent\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-10\npriority: low\nordinal: 7\n---\n\n## Description\n\nTerminal body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-9 - Archived Open Dependent.md",
        &format!(
            "---\nid: TASK-9\ntitle: Archived Open Dependent\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-11\npriority: medium\nordinal: 8\n---\n\n## Description\n\nOpen body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-12 - Cycle Alpha.md",
        &format!(
            "---\nid: TASK-12\ntitle: Cycle Alpha\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-13\npriority: medium\nordinal: 11\n---\n\n## Description\n\nCycle body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-13 - Cycle Beta.md",
        &format!(
            "---\nid: TASK-13\ntitle: Cycle Beta\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-12\npriority: medium\nordinal: 12\n---\n\n## Description\n\nCycle body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-14 - In Progress Work.md",
        &format!(
            "---\nid: TASK-14\ntitle: In Progress Work\nstatus: In Progress\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-4\npriority: low\nordinal: 9\n---\n\n## Description\n\nStarted body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-15 - Done Terminal.md",
        &format!(
            "---\nid: TASK-15\ntitle: Done Terminal\nstatus: Done\nassignee: []\n{created}\nlabels: []\ndependencies: []\npriority: medium\nordinal: 13\nmilestone: m-1\n---\n\n## Description\n\nDone body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-16 - Filtered Ready.md",
        &format!(
            "---\nid: TASK-16\ntitle: Filtered Ready\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-15\npriority: high\nordinal: 14\nmilestone: m-0\n---\n\n## Description\n\nFiltered body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-17 - Filtered Blocked.md",
        &format!(
            "---\nid: TASK-17\ntitle: Filtered Blocked\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-6\npriority: low\nordinal: 15\nmilestone: m-0\n---\n\n## Description\n\nFiltered blocked body.\n"
        ),
    );
    write_file(
        project,
        "backlog/tasks/task-18 - Mixed Blockers.md",
        &format!(
            "---\nid: TASK-18\ntitle: Mixed Blockers\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-5\n  - TASK-99\npriority: medium\nordinal: 16\nmilestone: m-0\n---\n\n## Description\n\nMixed body.\n"
        ),
    );
    write_file(
        project,
        "backlog/archive/tasks/task-10 - Archived Done.md",
        &format!(
            "---\nid: TASK-10\ntitle: Archived Done\nstatus: Done\nassignee: []\n{created}\nlabels: []\ndependencies: []\n---\n\n## Description\n\nArchived done body.\n"
        ),
    );
    write_file(
        project,
        "backlog/archive/tasks/task-11 - Archived Open.md",
        &format!(
            "---\nid: TASK-11\ntitle: Archived Open\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies: []\n---\n\n## Description\n\nArchived open body.\n"
        ),
    );
    write_file(
        project,
        "backlog/milestones/m-0 - Release One.md",
        "---\nid: m-0\ntitle: \"Release One\"\ndue_date: \"2026-06-30\"\n---\n\nMilestone: Release One\n",
    );
    write_file(
        project,
        "backlog/milestones/m-1 - Release Two.md",
        "---\nid: m-1\ntitle: \"Release Two\"\n---\n\nMilestone: Release Two\n",
    );
    write_file(
        project,
        "backlog/archive/milestones/m-2 - Legacy.md",
        "---\nid: m-2\ntitle: \"Legacy\"\ndue_date: \"2025-12-31\"\n---\n\nMilestone: Legacy\n",
    );
}

#[test]
fn readiness_handles_pending_missing_archived_cycles_and_mixed_blockers() {
    let project = unique_project("readiness", config_english());
    seed_graph(&project);

    let ready = run(
        &project,
        &["task", "list", "--ready", "--plain", "--sort", "id"],
    );
    assert!(ready.status.success(), "stderr: {}", stderr(&ready));
    let plain = stdout(&ready);
    for id in ["TASK-1", "TASK-2", "TASK-3", "TASK-5", "TASK-8", "TASK-16"] {
        assert!(plain.contains(id), "ready list must include {id}: {plain}");
    }
    for id in [
        "TASK-6", "TASK-7", "TASK-9", "TASK-12", "TASK-14", "TASK-15", "TASK-17", "TASK-18",
    ] {
        assert!(!plain.contains(id), "ready list must exclude {id}: {plain}");
    }

    // Pending, missing and archived-open dependencies all block, and archived
    // terminal dependencies satisfy like any other completed task.
    let missing = run(&project, &["task", "view", "TASK-7", "--json"]);
    assert!(missing.status.success());
    let missing = parse_json(&missing);
    assert_eq!(missing["task"]["readiness"]["isReady"], false);
    assert_eq!(missing["task"]["readiness"]["isBlocked"], true);
    assert_eq!(
        missing["task"]["readiness"]["missingDependencies"][0],
        "TASK-99"
    );
    assert_eq!(
        missing["task"]["dependencyGraph"]["nodes"][1]["state"],
        "missing"
    );

    let archived_terminal = run(&project, &["task", "view", "TASK-8", "--json"]);
    let archived_terminal = parse_json(&archived_terminal);
    assert_eq!(archived_terminal["task"]["isReady"], true);
    assert_eq!(archived_terminal["task"]["readiness"]["isBlocked"], false);

    let archived_open = run(&project, &["task", "view", "TASK-9", "--json"]);
    let archived_open = parse_json(&archived_open);
    assert_eq!(archived_open["task"]["isReady"], false);
    assert_eq!(
        archived_open["task"]["readiness"]["blockingDependencies"][0],
        "TASK-11"
    );

    let mixed = parse_json(&run(&project, &["task", "view", "TASK-18", "--json"]));
    assert_eq!(
        mixed["task"]["readiness"]["blockingDependencies"][0],
        "TASK-5"
    );
    assert_eq!(
        mixed["task"]["readiness"]["missingDependencies"][0],
        "TASK-99"
    );
    let mixed_plain = stdout(&run(&project, &["task", "view", "TASK-18", "--plain"]));
    assert!(
        mixed_plain.contains("Depends on (2 direct"),
        "{mixed_plain}"
    );

    // Cycles keep their graph: both nodes stay resolved and the edges survive.
    let cycle = parse_json(&run(&project, &["task", "view", "TASK-12", "--json"]));
    let nodes = cycle["task"]["dependencyGraph"]["nodes"]
        .as_array()
        .expect("nodes");
    assert_eq!(nodes.len(), 2, "{nodes:?}");
    let states: Vec<&str> = nodes
        .iter()
        .map(|node| node["state"].as_str().expect("state"))
        .collect();
    assert_eq!(states, vec!["resolved", "resolved"]);
    let edges = cycle["task"]["dependencyGraph"]["edges"]
        .as_array()
        .expect("edges");
    assert_eq!(edges.len(), 2, "{edges:?}");
    assert_eq!(cycle["task"]["isReady"], false);

    // A terminal task or already started work is neither ready nor blocked.
    let done = parse_json(&run(&project, &["task", "view", "TASK-15", "--json"]));
    assert_eq!(done["task"]["isReady"], false);
    assert_eq!(done["task"]["readiness"]["isBlocked"], false);
    let started = parse_json(&run(&project, &["task", "view", "TASK-14", "--json"]));
    assert_eq!(started["task"]["isReady"], false);
    assert_eq!(started["task"]["readiness"]["isBlocked"], false);
}

#[test]
fn filtered_ready_list_keeps_full_corpus_readiness() {
    let project = unique_project("filtered-ready", config_english());
    seed_graph(&project);

    let filtered = run(
        &project,
        &[
            "task",
            "list",
            "--ready",
            "--milestone",
            "m-0",
            "--plain",
            "--sort",
            "id",
        ],
    );
    assert!(filtered.status.success(), "stderr: {}", stderr(&filtered));
    let plain = stdout(&filtered);
    // TASK-16 depends on TASK-15 (m-1), outside the milestone filter; its
    // readiness must come from the whole corpus, never from the narrowed list.
    assert!(plain.contains("TASK-16"), "{plain}");
    assert!(!plain.contains("TASK-17"), "{plain}");
    assert!(!plain.contains("TASK-18"), "{plain}");

    let json = parse_json(&run(
        &project,
        &[
            "task",
            "list",
            "--ready",
            "--milestone",
            "m-0",
            "--json",
            "--sort",
            "id",
        ],
    ));
    let tasks = json["tasks"].as_array().expect("tasks");
    let ids: Vec<&str> = tasks
        .iter()
        .map(|task| task["id"].as_str().expect("id"))
        .collect();
    assert_eq!(ids, vec!["TASK-1", "TASK-2", "TASK-16"]);
    assert!(tasks.iter().all(|task| task["isReady"] == true));
}

#[test]
fn subtasks_ordering_windows_and_parent_errors_match_the_contract() {
    let project = unique_project("ordering", config_english());
    seed_graph(&project);

    let ordinal = stdout(&run(
        &project,
        &[
            "task", "list", "--parent", "TASK-1", "--plain", "--sort", "ordinal",
        ],
    ));
    let two = ordinal.find("TASK-2").expect("TASK-2 in ordinal listing");
    let three = ordinal.find("TASK-3").expect("TASK-3 in ordinal listing");
    assert!(two < three, "{ordinal}");

    let priority = stdout(&run(
        &project,
        &[
            "task", "list", "--parent", "TASK-1", "--plain", "--sort", "priority",
        ],
    ));
    let three = priority.find("TASK-3").expect("TASK-3 in priority listing");
    let two = priority.find("TASK-2").expect("TASK-2 in priority listing");
    assert!(three < two, "{priority}");

    let empty = run(&project, &["task", "list", "--parent", "TASK-4", "--plain"]);
    assert!(empty.status.success());
    assert_eq!(
        stdout(&empty).trim(),
        "No child tasks found for parent task TASK-4."
    );

    let missing = run(
        &project,
        &["task", "list", "--parent", "TASK-999", "--plain"],
    );
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("Parent task TASK-999 not found."));
    let blank = run(&project, &["task", "list", "--parent", "", "--plain"]);
    assert_eq!(blank.status.code(), Some(1));
    assert!(stderr(&blank).contains("Cannot use an empty value with --parent."));

    let window = run(
        &project,
        &[
            "task",
            "list",
            "--sort",
            "id",
            "--max-count",
            "3",
            "--plain",
        ],
    );
    let window_text = stdout(&window);
    assert!(
        window_text.contains("Showing 1-3 of 16 items."),
        "{window_text}"
    );
    assert!(
        window_text.contains("Next: backlog task list --sort id --max-count 3 --plain --skip 3"),
        "{window_text}"
    );
    let page = run(
        &project,
        &[
            "task",
            "list",
            "--sort",
            "id",
            "--max-count",
            "3",
            "--skip",
            "15",
            "--plain",
        ],
    );
    let page_text = stdout(&page);
    assert!(
        page_text.contains("Showing 16-16 of 16 items."),
        "{page_text}"
    );
    assert!(!page_text.contains("Next:"), "{page_text}");

    let count = run(
        &project,
        &[
            "task",
            "list",
            "--sort",
            "id",
            "--count",
            "--max-count",
            "3",
            "--skip",
            "10",
            "--plain",
        ],
    );
    assert_eq!(stdout(&count).trim(), "3");

    let json = parse_json(&run(
        &project,
        &[
            "task",
            "list",
            "--sort",
            "id",
            "--json",
            "--max-count",
            "3",
            "--skip",
            "3",
        ],
    ));
    assert_eq!(json["total"], 16);
    assert_eq!(json["nextSkip"], 6);
    assert_eq!(json["tasks"].as_array().expect("tasks").len(), 3);
}

#[test]
fn non_english_configuration_preserves_priority_order_limit_and_ready() {
    let project = unique_project("i18n", config_spanish());
    let created = "created_date: '2026-01-01T00:00:00Z'";
    let write = |name: &str, body: String| {
        write_file(&project, &format!("backlog/tasks/{name}.md"), &body);
    };
    write(
        "task-1 - Tarea Inicial",
        format!("---\nid: TASK-1\ntitle: Tarea Inicial\nstatus: Pendiente\nassignee: []\n{created}\nlabels: []\ndependencies: []\npriority: media\nordinal: 3\nmilestone: m-0\n---\n\n## Description\n\nBody.\n"),
    );
    write(
        "task-2 - Tarea Prioritaria",
        format!("---\nid: TASK-2\ntitle: Tarea Prioritaria\nstatus: Pendiente\nassignee: []\n{created}\nlabels: []\ndependencies: []\npriority: alta\nordinal: 1\nmilestone: m-0\n---\n\n## Description\n\nBody.\n"),
    );
    write(
        "task-3 - Tarea Baja",
        format!("---\nid: TASK-3\ntitle: Tarea Baja\nstatus: Pendiente\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-5\npriority: baja\nordinal: 2\n---\n\n## Description\n\nBody.\n"),
    );
    write(
        "task-4 - Tarea Alta Dos",
        format!("---\nid: TASK-4\ntitle: Tarea Alta Dos\nstatus: Pendiente\nassignee: []\n{created}\nlabels: []\ndependencies: []\npriority: alta\nordinal: 4\n---\n\n## Description\n\nBody.\n"),
    );
    write(
        "task-5 - Tarea Hecha",
        format!("---\nid: TASK-5\ntitle: Tarea Hecha\nstatus: Hecho\nassignee: []\n{created}\nlabels: []\ndependencies: []\npriority: media\nordinal: 5\nmilestone: m-0\n---\n\n## Description\n\nBody.\n"),
    );
    write(
        "task-6 - Tarea En Curso",
        format!("---\nid: TASK-6\ntitle: Tarea En Curso\nstatus: En curso\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-2\npriority: alta\nordinal: 6\nmilestone: m-0\n---\n\n## Description\n\nBody.\n"),
    );
    write_file(
        &project,
        "backlog/milestones/m-0 - Hito Inicial.md",
        "---\nid: m-0\ntitle: \"Hito Inicial\"\ndue_date: \"2026-05-15\"\n---\n\nMilestone: Hito Inicial\n",
    );

    let sorted = run(&project, &["task", "list", "--sort", "priority", "--plain"]);
    assert!(sorted.status.success(), "stderr: {}", stderr(&sorted));
    let text = stdout(&sorted);
    let order: Vec<&str> = ["TASK-2", "TASK-4", "TASK-6", "TASK-1", "TASK-5", "TASK-3"].to_vec();
    let positions: Vec<usize> = order
        .iter()
        .map(|id| {
            text.find(id)
                .unwrap_or_else(|| panic!("missing {id}: {text}"))
        })
        .collect();
    for pair in positions.windows(2) {
        assert!(pair[0] < pair[1], "priority order broken: {text}");
    }

    let limited = stdout(&run(
        &project,
        &[
            "task", "list", "--sort", "priority", "--limit", "3", "--plain",
        ],
    ));
    assert!(
        limited.contains("TASK-2") && limited.contains("TASK-4") && limited.contains("TASK-6"),
        "{limited}"
    );
    assert!(!limited.contains("TASK-1"), "{limited}");

    let ready = run(
        &project,
        &["task", "list", "--ready", "--plain", "--sort", "id"],
    );
    let ready_text = stdout(&ready);
    for id in ["TASK-1", "TASK-2", "TASK-3", "TASK-4"] {
        assert!(
            ready_text.contains(id),
            "ready must include {id}: {ready_text}"
        );
    }
    for id in ["TASK-5", "TASK-6"] {
        assert!(
            !ready_text.contains(id),
            "ready must exclude {id}: {ready_text}"
        );
    }

    let priority_filter = run(
        &project,
        &[
            "task",
            "list",
            "--priority",
            "Alta",
            "--plain",
            "--sort",
            "id",
        ],
    );
    assert!(
        priority_filter.status.success(),
        "stderr: {}",
        stderr(&priority_filter)
    );
    let filtered = stdout(&priority_filter);
    assert!(
        filtered.contains("TASK-2") && filtered.contains("TASK-4") && filtered.contains("TASK-6")
    );
    assert!(!filtered.contains("TASK-1"));

    let invalid = run(
        &project,
        &["task", "list", "--priority", "Urgente", "--plain"],
    );
    assert_eq!(invalid.status.code(), Some(1));
    assert!(
        stderr(&invalid).contains("Valid values are: Alta, Media, Baja"),
        "{}",
        stderr(&invalid)
    );
}

#[test]
fn milestone_lifecycle_manages_files_due_dates_and_tasks() {
    let project = unique_project("milestones", config_english());
    seed_graph(&project);

    let list = run(&project, &["milestone", "list", "--plain"]);
    assert!(list.status.success(), "stderr: {}", stderr(&list));
    let listing = stdout(&list);
    assert!(
        listing.contains("m-0: Release One (0/6 done, due 2026-06-30)"),
        "{listing}"
    );
    assert!(listing.contains("m-1: Release Two (2/5 done)"), "{listing}");
    assert!(listing.contains("Active milestones (2):"), "{listing}");

    let alias = run(&project, &["milestones", "list", "--plain"]);
    assert_eq!(stdout(&alias), listing);

    let added = run(
        &project,
        &[
            "milestone",
            "add",
            "Release Three",
            "--description",
            "Third release scope",
            "--due-date",
            "2026-09-30",
        ],
    );
    assert!(added.status.success(), "stderr: {}", stderr(&added));
    assert!(
        stdout(&added).contains("Created milestone \"Release Three\" (m-3)."),
        "{}",
        stdout(&added)
    );
    let milestone_path = project.join("backlog/milestones/m-3 - release-three.md");
    assert!(milestone_path.is_file());
    let content = fs::read_to_string(&milestone_path).expect("milestone file");
    assert!(content.contains("id: m-3"), "{content}");
    assert!(content.contains("title: \"Release Three\""), "{content}");
    assert!(content.contains("due_date: \"2026-09-30\""), "{content}");
    assert!(content.contains("Third release scope"), "{content}");

    let conflict = run(&project, &["milestone", "add", "release three"]);
    assert_eq!(conflict.status.code(), Some(1));
    assert!(
        stderr(&conflict).contains("Milestone alias conflict: \"release three\" matches existing milestone \"Release Three\" (m-3)."),
        "{}",
        stderr(&conflict)
    );

    let invalid_due = run(
        &project,
        &["milestone", "add", "Bad Due", "--due-date", "2026-13-01"],
    );
    assert_eq!(invalid_due.status.code(), Some(1));
    assert!(
        stderr(&invalid_due).contains("Due date must be a date in YYYY-MM-DD format"),
        "{}",
        stderr(&invalid_due)
    );

    let created = run(
        &project,
        &[
            "task",
            "create",
            "Milestone Task",
            "--milestone",
            "Release Three",
            "--description",
            "Created",
        ],
    );
    assert!(created.status.success(), "stderr: {}", stderr(&created));
    assert!(
        stdout(&created).contains("Created task TASK-19"),
        "{}",
        stdout(&created)
    );
    let task_text = fs::read_to_string(project.join("backlog/tasks/task-19 - Milestone-Task.md"))
        .expect("task file");
    assert!(task_text.contains("milestone: m-3"), "{task_text}");

    let unknown = run(
        &project,
        &["task", "edit", "TASK-2", "--milestone", "Unknown Milestone"],
    );
    assert!(unknown.status.success(), "stderr: {}", stderr(&unknown));
    let unknown_task = fs::read_to_string(project.join("backlog/tasks/task-2 - Second Child.md"))
        .expect("task file");
    assert!(
        unknown_task.contains("milestone: Unknown Milestone"),
        "{unknown_task}"
    );

    let exact = run(
        &project,
        &["task", "edit", "TASK-1", "--milestone", "Release Three"],
    );
    assert!(exact.status.success(), "stderr: {}", stderr(&exact));
    let resolved_task = fs::read_to_string(project.join("backlog/tasks/task-1 - Parent Epic.md"))
        .expect("task file");
    assert!(resolved_task.contains("milestone: m-3"), "{resolved_task}");

    let renamed = run(
        &project,
        &[
            "milestone",
            "rename",
            "Release Three",
            "Release Prime",
            "--due-date",
            "2026-10-15",
        ],
    );
    assert!(renamed.status.success(), "stderr: {}", stderr(&renamed));
    let renamed_text = stdout(&renamed);
    assert!(
        renamed_text
            .contains("Renamed milestone \"Release Three\" (m-3) → \"Release Prime\" (m-3)."),
        "{renamed_text}"
    );
    assert!(
        renamed_text.contains("Updated 2 local tasks: TASK-1, TASK-19"),
        "{renamed_text}"
    );
    assert!(project
        .join("backlog/milestones/m-3 - release-prime.md")
        .is_file());
    assert!(!project
        .join("backlog/milestones/m-3 - release-three.md")
        .exists());

    let cleared = run(
        &project,
        &[
            "milestone",
            "rename",
            "Release Prime",
            "Release Final",
            "--clear-due-date",
            "--no-update-tasks",
        ],
    );
    assert!(cleared.status.success(), "stderr: {}", stderr(&cleared));
    let cleared_text = stdout(&cleared);
    assert!(
        cleared_text.contains("Cleared milestone due date."),
        "{cleared_text}"
    );
    assert!(
        cleared_text.contains("Skipped updating tasks (updateTasks=false)."),
        "{cleared_text}"
    );
    let final_file = fs::read_to_string(project.join("backlog/milestones/m-3 - release-final.md"))
        .expect("renamed file");
    assert!(!final_file.contains("due_date:"), "{final_file}");

    let conflict_due = run(
        &project,
        &[
            "milestone",
            "rename",
            "Release Final",
            "Other",
            "--due-date",
            "2026-10-15",
            "--clear-due-date",
        ],
    );
    assert_eq!(conflict_due.status.code(), Some(1));
    assert!(
        stderr(&conflict_due).contains("Cannot use --due-date and --clear-due-date together."),
        "{}",
        stderr(&conflict_due)
    );

    let removed = run(&project, &["milestone", "remove", "Release Final"]);
    assert!(removed.status.success(), "stderr: {}", stderr(&removed));
    let removed_text = stdout(&removed);
    assert!(
        removed_text.contains("Removed milestone \"Release Final\" (m-3)."),
        "{removed_text}"
    );
    assert!(
        removed_text.contains("Cleared milestone for 2 local tasks: TASK-1, TASK-19"),
        "{removed_text}"
    );
    assert!(project
        .join("backlog/archive/milestones/m-3 - release-final.md")
        .is_file());
    let cleared_task =
        fs::read_to_string(project.join("backlog/tasks/task-19 - Milestone-Task.md"))
            .expect("task file");
    assert!(!cleared_task.contains("milestone:"), "{cleared_task}");

    let keep_add = run(&project, &["milestone", "add", "Keep Me"]);
    assert!(keep_add.status.success(), "stderr: {}", stderr(&keep_add));
    let keep_edit = run(
        &project,
        &["task", "edit", "TASK-3", "--milestone", "Keep Me"],
    );
    assert!(keep_edit.status.success(), "stderr: {}", stderr(&keep_edit));
    let keep_remove = run(
        &project,
        &["milestone", "remove", "Keep Me", "--task-handling", "keep"],
    );
    assert!(
        keep_remove.status.success(),
        "stderr: {}",
        stderr(&keep_remove)
    );
    assert!(
        stdout(&keep_remove).contains("Kept task milestone values unchanged"),
        "{}",
        stdout(&keep_remove)
    );
    let kept_task = fs::read_to_string(project.join("backlog/tasks/task-3 - First Child.md"))
        .expect("task file");
    assert!(kept_task.contains("milestone: m-4"), "{kept_task}");

    let target = run(&project, &["milestone", "add", "Reassign Target"]);
    assert!(target.status.success(), "stderr: {}", stderr(&target));
    let source = run(&project, &["milestone", "add", "Reassign Source"]);
    assert!(source.status.success(), "stderr: {}", stderr(&source));
    let source_edit = run(
        &project,
        &["task", "edit", "TASK-3", "--milestone", "Reassign Source"],
    );
    assert!(
        source_edit.status.success(),
        "stderr: {}",
        stderr(&source_edit)
    );
    let moved = run(
        &project,
        &[
            "milestone",
            "remove",
            "Reassign Source",
            "--task-handling",
            "reassign",
            "--reassign-to",
            "Reassign Target",
        ],
    );
    assert!(moved.status.success(), "stderr: {}", stderr(&moved));
    let moved_text = stdout(&moved);
    assert!(
        moved_text.contains("Reassigned 1 local task to \"Reassign Target\" (m-5): TASK-3"),
        "{moved_text}"
    );
    let reassigned_task = fs::read_to_string(project.join("backlog/tasks/task-3 - First Child.md"))
        .expect("task file");
    assert!(
        reassigned_task.contains("milestone: m-5"),
        "{reassigned_task}"
    );

    let invalid_mode = run(
        &project,
        &[
            "milestone",
            "remove",
            "Reassign Target",
            "--task-handling",
            "punt",
        ],
    );
    assert_eq!(invalid_mode.status.code(), Some(1));
    assert!(
        stderr(&invalid_mode)
            .contains("Invalid task handling: punt. Valid values are: clear, keep, reassign"),
        "{}",
        stderr(&invalid_mode)
    );
    let missing_target = run(
        &project,
        &[
            "milestone",
            "remove",
            "Reassign Target",
            "--task-handling",
            "reassign",
        ],
    );
    assert_eq!(missing_target.status.code(), Some(1));
    assert!(
        stderr(&missing_target).contains("reassignTo is required when taskHandling is reassign.")
    );
    let ghost_target = run(
        &project,
        &[
            "milestone",
            "remove",
            "Reassign Target",
            "--task-handling",
            "reassign",
            "--reassign-to",
            "Ghost",
        ],
    );
    assert_eq!(ghost_target.status.code(), Some(1));
    assert!(
        stderr(&ghost_target).contains("Target milestone not found: \"Ghost\""),
        "{}",
        stderr(&ghost_target)
    );
    let same_target = run(
        &project,
        &[
            "milestone",
            "remove",
            "Reassign Target",
            "--task-handling",
            "reassign",
            "--reassign-to",
            "Reassign Target",
        ],
    );
    assert_eq!(same_target.status.code(), Some(1));
    assert!(
        stderr(&same_target).contains("reassignTo must be different from the removed milestone.")
    );

    let archived = run(&project, &["milestone", "archive", "Reassign Target"]);
    assert!(archived.status.success(), "stderr: {}", stderr(&archived));
    assert!(
        stdout(&archived).contains("Archived milestone \"Reassign Target\" (m-5)."),
        "{}",
        stdout(&archived)
    );
    assert!(project
        .join("backlog/archive/milestones/m-5 - reassign-target.md")
        .is_file());
    let missing = run(&project, &["milestone", "archive", "Ghost"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        stderr(&missing).contains("Milestone not found: \"Ghost\""),
        "{}",
        stderr(&missing)
    );

    let config_get = run(&project, &["config", "get", "milestones"]);
    assert!(
        config_get.status.success(),
        "stderr: {}",
        stderr(&config_get)
    );
    assert!(stdout(&config_get).contains("m-0"));
    let config_set = run(&project, &["config", "set", "milestones", "m-9"]);
    assert_eq!(config_set.status.code(), Some(1));
    assert!(
        stderr(&config_set).contains("milestones cannot be set directly."),
        "{}",
        stderr(&config_set)
    );

    let unknown_command = run(&project, &["milestone", "bogus"]);
    assert_eq!(unknown_command.status.code(), Some(1));
    assert!(
        stderr(&unknown_command).contains(
            "error: unknown command 'bogus'\nRun with --help to see accepted fields and examples."
        ),
        "{}",
        stderr(&unknown_command)
    );
}

#[test]
fn due_dates_normalize_and_reject_invalid_values() {
    let project = unique_project("due-dates", config_english());
    seed_graph(&project);

    let set = run(
        &project,
        &[
            "task",
            "edit",
            "TASK-1",
            "--due-date",
            "2026-08-10T12:30:00Z",
        ],
    );
    assert!(set.status.success(), "stderr: {}", stderr(&set));
    let task = fs::read_to_string(project.join("backlog/tasks/task-1 - Parent Epic.md"))
        .expect("task file");
    assert!(
        task.contains("due_date: '2026-08-10'") || task.contains("due_date: 2026-08-10"),
        "{task}"
    );

    let invalid = run(
        &project,
        &["task", "edit", "TASK-1", "--due-date", "2026-02-30"],
    );
    assert_eq!(invalid.status.code(), Some(1));
    assert!(
        stderr(&invalid)
            .contains("Due date must be a date in YYYY-MM-DD format (for example, 2026-08-10)."),
        "{}",
        stderr(&invalid)
    );
    let conflict = run(
        &project,
        &[
            "task",
            "edit",
            "TASK-1",
            "--due-date",
            "2026-08-10",
            "--clear-due-date",
        ],
    );
    assert_eq!(conflict.status.code(), Some(1));
    assert!(
        stderr(&conflict).contains("Cannot use --due-date and --clear-due-date together."),
        "{}",
        stderr(&conflict)
    );

    let cleared = run(&project, &["task", "edit", "TASK-1", "--clear-due-date"]);
    assert!(cleared.status.success(), "stderr: {}", stderr(&cleared));
    let task = fs::read_to_string(project.join("backlog/tasks/task-1 - Parent Epic.md"))
        .expect("task file");
    assert!(!task.contains("due_date:"), "{task}");
}
