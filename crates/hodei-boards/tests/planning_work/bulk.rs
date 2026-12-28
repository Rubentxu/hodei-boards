//! Bulk iteration move: preview and apply report per-task
//! actions and conflicts, conflicts write nothing, and a
//! retry of the same move is byte-stable.
use super::*;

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
