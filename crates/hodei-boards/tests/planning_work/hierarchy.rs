//! Native hierarchy is distinguished from dependencies,
//! and circular parent or dependency links are rejected
//! without writes.
use super::*;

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
