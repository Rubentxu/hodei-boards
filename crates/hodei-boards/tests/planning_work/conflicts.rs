//! Incompatible planning shapes (flow style, duplicated
//! fields, nested blocks, tab indentation, duplicated root
//! keys) preview and declare as conflicts or
//! not-interpreted, and are never written.
use super::*;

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
