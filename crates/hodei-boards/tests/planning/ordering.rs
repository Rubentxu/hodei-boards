//! Listing order and windows: subtask ordering by ordinal and
//! priority, parent errors, pagination windows, and the same
//! guarantees under a non-English configuration.

use super::*;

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
fn board_move_and_reorder_match_cli_edit_and_preserve_dependencies() {
    let project = unique_project("parity-hdb237", config_english());
    let created = "created_date: '2026-01-01T00:00:00Z'";
    write_file(
        &project,
        "backlog/tasks/task-1 - Anchor.md",
        &format!("---\nid: TASK-1\ntitle: Anchor\nstatus: In Progress\nassignee: []\n{created}\nlabels: []\ndependencies: []\nordinal: 1000\n---\n\n## Description\n\nAnchor.\n"),
    );
    write_file(
        &project,
        "backlog/tasks/task-2 - Dependent.md",
        &format!("---\nid: TASK-2\ntitle: Dependent\nstatus: To Do\nassignee: []\n{created}\nlabels: []\ndependencies:\n  - TASK-1\nordinal: 1000\n---\n\n## Description\n\nDependent.\n"),
    );
    write_file(
        &project,
        "backlog/tasks/task-3 - Existing Second.md",
        &format!("---\nid: TASK-3\ntitle: Existing Second\nstatus: In Progress\nassignee: []\n{created}\nlabels: []\ndependencies: []\nordinal: 2000\n---\n\n## Description\n\nSecond.\n"),
    );

    let ctx = hodei_boards_backlog::project::ProjectContext::open(&project).expect("open project");
    let reorder = hodei_boards_backlog::board_order::reorder_task(
        &ctx,
        "TASK-2",
        "In Progress",
        &[
            "TASK-1".to_string(),
            "TASK-2".to_string(),
            "TASK-3".to_string(),
        ],
        None,
    )
    .expect("reorder should succeed");
    assert_eq!(reorder.updated_task.status, "In Progress");
    assert_eq!(reorder.updated_task.ordinal, Some(1500));
    assert_eq!(reorder.updated_task.dependencies, vec!["TASK-1"]);

    // Verify CLI/agent edit view sees the exact same status, ordinal, and declared dependency.
    let view = parse_json(&run(&project, &["task", "view", "TASK-2", "--json"]));
    assert_eq!(view["task"]["status"], "In Progress");
    assert_eq!(view["task"]["ordinal"], 1500);
    assert_eq!(view["task"]["dependencies"][0], "TASK-1");

    // Existing lane neighbors keep their explicit ordinals untouched.
    let first = parse_json(&run(&project, &["task", "view", "TASK-1", "--json"]));
    let second = parse_json(&run(&project, &["task", "view", "TASK-3", "--json"]));
    assert_eq!(first["task"]["ordinal"], 1000);
    assert_eq!(second["task"]["ordinal"], 2000);
}
