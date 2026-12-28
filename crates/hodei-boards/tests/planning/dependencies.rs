//! Readiness and dependency graph: pending, missing, archived and
//! cyclic dependencies block or satisfy as documented, and a
//! filtered ready list still derives readiness from the full corpus.

use super::*;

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
