//! Planning read views: a Kanban project without iterations
//! stays untouched, and iteration views follow the configured
//! statuses without leaking tasks across projects.
use super::*;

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
