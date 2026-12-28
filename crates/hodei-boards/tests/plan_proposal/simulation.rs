//! Plan simulation tests: pure reporting of cycles, duplicates and
//! unknown dependencies, and agreement between simulation and apply
//! on the same revision.

use super::*;

#[test]
fn simulation_reports_cycle_and_duplicate_without_mutating_board() {
    let root = rehearsal_project("cycle-dup");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    write_task_with_dependencies(&root, "TASK-2", "Beta", &[]);
    write_task_with_dependencies(&root, "TASK-3", "Payments review", &[]);
    let before = board_snapshot(&root);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        edit_item(
            "source-a",
            "TASK-1",
            ChangeEdit {
                dependencies: Some(vec!["TASK-2".to_string()]),
                ..ChangeEdit::default()
            },
        ),
        edit_item(
            "source-a",
            "TASK-2",
            ChangeEdit {
                dependencies: Some(vec!["TASK-1".to_string()]),
                ..ChangeEdit::default()
            },
        ),
        create_item(
            "source-b",
            "new-payments",
            "  payments   REVIEW ",
            &["TASK-1"],
        ),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulation succeeds and reports findings");
    assert_eq!(simulation["mutated"], json!(false));
    assert_eq!(simulation["globalAtomicity"], json!(false));
    let cycles = string_array(&simulation["cycles"]);
    assert!(
        cycles.contains(&"TASK-1".to_string()) && cycles.contains(&"TASK-2".to_string()),
        "joint edit cycle must be reported, got {cycles:?}"
    );
    let duplicates = simulation["duplicateCandidates"]
        .as_array()
        .expect("duplicate candidates array");
    assert!(
        duplicates.iter().any(|entry| {
            entry.get("key").and_then(Value::as_str) == Some("new-payments")
                && entry.get("matchesTaskId").and_then(Value::as_str) == Some("TASK-3")
        }),
        "normalized-title duplicate must be reported, got {duplicates:?}"
    );
    assert_eq!(simulation["impact"]["creates"], json!(1));
    assert_eq!(simulation["impact"]["edits"], json!(2));
    assert_eq!(simulation["impact"]["dependencyEdgesAdded"], json!(3));
    assert_eq!(
        board_snapshot(&root),
        before,
        "simulation mutated the board"
    );
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    // Applying a cyclic member refuses before any effect.
    let cyclic = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["TASK-1".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    assert_eq!(plan_error_code(&cyclic), CODE_PLAN_CYCLIC);
    assert_eq!(
        board_snapshot(&root),
        before,
        "cyclic refusal mutated the board"
    );

    // Applying the duplicate create refuses before any effect.
    let duplicate = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-payments".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    assert_eq!(plan_error_code(&duplicate), CODE_PLAN_DUPLICATE);
    assert_eq!(
        board_snapshot(&root),
        before,
        "duplicate refusal mutated the board"
    );

    // The draft survived both refusals and stays consultable.
    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("draft receipts");
    assert_eq!(receipts["complete"], json!(false));
    assert_eq!(
        string_array(&receipts["pending"])
            .into_iter()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([
            "TASK-1".to_string(),
            "TASK-2".to_string(),
            "new-payments".to_string()
        ])
    );
}
#[test]
fn creation_cycle_refuses_before_effects() {
    let root = rehearsal_project("creation-cycle");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let before = board_snapshot(&root);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Cycle A", &["new-b"]),
        create_item("source-a", "new-b", "Cycle B", &["new-a"]),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulation reports the cycle");
    let cycles = string_array(&simulation["cycles"]);
    assert!(
        cycles.contains(&"new-a".to_string()) && cycles.contains(&"new-b".to_string()),
        "both cycle members must be reported, got {cycles:?}"
    );
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let refused = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None);
    assert_eq!(plan_error_code(&refused), CODE_PLAN_CYCLIC);
    assert_eq!(
        board_snapshot(&root),
        before,
        "cycle refusal mutated the board"
    );
    assert_eq!(loaded_tasks(&root).len(), 1);
}
#[test]
fn external_dependencies_close_against_board_or_refuse_unknown() {
    let root = rehearsal_project("external-deps");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-ext", "External follower", &["TASK-1"]),
        create_item("source-a", "new-unknown", "Unknown follower", &["TASK-99"]),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulation reports unknown references");
    let unknown = simulation["unknownDependencies"]
        .as_array()
        .expect("unknown dependencies array");
    assert!(
        unknown.iter().any(|entry| {
            entry.get("key").and_then(Value::as_str) == Some("new-unknown")
                && entry.get("reference").and_then(Value::as_str) == Some("TASK-99")
        }),
        "unknown external reference must be reported, got {unknown:?}"
    );
    assert!(
        !unknown
            .iter()
            .any(|entry| entry.get("key").and_then(Value::as_str) == Some("new-ext")),
        "board dependency is not unknown, got {unknown:?}"
    );
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    let refused = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-unknown".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    match &refused {
        Err(PlanError::DependencyClosure { missing }) => {
            assert_eq!(missing, &vec!["TASK-99".to_string()]);
        }
        other => panic!("expected closure refusal, got {other:?}"),
    }
    assert_eq!(plan_error_code(&refused), CODE_PLAN_CLOSURE);
    assert!(task_by_title(&root, "Unknown follower").is_none());

    let applied = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-ext".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("board dependency closes externally");
    assert_eq!(
        string_array(&applied["appliedNow"]),
        vec!["new-ext".to_string()]
    );
    let created = task_by_title(&root, "External follower").expect("external follower created");
    assert_eq!(created.dependencies, vec!["TASK-1".to_string()]);
}
#[test]
fn simulation_and_apply_agree_on_operations_closure_and_cycles() {
    // Operations and dependency order on the same revision:
    // the simulation fixes `orderedKeys`; apply executes
    // exactly that order as `appliedNow` over the same keys.
    let root = rehearsal_project("agree-order");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-c", "Chain C", &["new-b"]),
        create_item("source-a", "new-b", "Chain B", &["new-a"]),
        create_item("source-a", "new-a", "Chain A", &[]),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate reversed chain");
    let simulated_keys: BTreeSet<String> = simulation["items"]
        .as_array()
        .expect("simulated items")
        .iter()
        .filter_map(|entry| entry.get("key").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert_eq!(
        simulated_keys,
        BTreeSet::from([
            "new-a".to_string(),
            "new-b".to_string(),
            "new-c".to_string()
        ])
    );
    assert_eq!(
        string_array(&simulation["orderedKeys"]),
        vec![
            "new-a".to_string(),
            "new-b".to_string(),
            "new-c".to_string()
        ]
    );
    assert_eq!(
        string_array(&simulation["unorderedKeys"]),
        Vec::<String>::new()
    );
    assert_eq!(
        string_array(&simulation["missingDependencies"]),
        Vec::<String>::new()
    );
    assert_eq!(string_array(&simulation["cycles"]), Vec::<String>::new());
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let applied = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("apply reversed chain");
    assert_eq!(
        string_array(&applied["appliedNow"]),
        string_array(&simulation["orderedKeys"]),
        "apply must execute the order simulation identified"
    );
    let applied_keys: BTreeSet<String> = applied["items"]
        .as_array()
        .expect("applied items")
        .iter()
        .filter_map(|entry| entry.get("key").and_then(Value::as_str).map(str::to_string))
        .collect();
    assert_eq!(applied_keys, simulated_keys);

    // Cycles on the same revision: simulation reports the
    // cycle members and apply refuses with the same keys.
    let root = rehearsal_project("agree-cycles");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    write_task_with_dependencies(&root, "TASK-2", "Beta", &[]);
    let before = board_snapshot(&root);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        edit_item(
            "source-a",
            "TASK-1",
            ChangeEdit {
                dependencies: Some(vec!["TASK-2".to_string()]),
                ..ChangeEdit::default()
            },
        ),
        edit_item(
            "source-a",
            "TASK-2",
            ChangeEdit {
                dependencies: Some(vec!["TASK-1".to_string()]),
                ..ChangeEdit::default()
            },
        ),
    ];
    let simulation =
        simulate_plan(&project, &binding, &items, &claims, NOW, None).expect("simulate cycle");
    let simulated_cycles: BTreeSet<String> =
        string_array(&simulation["cycles"]).into_iter().collect();
    assert_eq!(
        simulated_cycles,
        BTreeSet::from(["TASK-1".to_string(), "TASK-2".to_string()])
    );
    assert_eq!(
        string_array(&simulation["orderedKeys"]),
        Vec::<String>::new()
    );
    assert_eq!(
        string_array(&simulation["unorderedKeys"])
            .into_iter()
            .collect::<BTreeSet<_>>(),
        simulated_cycles
    );
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let refused = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None);
    match &refused {
        Err(PlanError::CyclicDependencies { keys }) => {
            assert_eq!(
                keys.iter().cloned().collect::<BTreeSet<_>>(),
                simulated_cycles,
                "apply must refuse with the cycles simulation identified"
            );
        }
        other => panic!("expected cyclic refusal, got {other:?}"),
    }
    assert_eq!(
        board_snapshot(&root),
        before,
        "cycle refusal mutated the board"
    );

    // Closure on the same revision: simulation reports the
    // missing reference and apply refuses with the same key.
    let root = rehearsal_project("agree-closure");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![create_item(
        "source-a",
        "new-unknown",
        "Unknown follower",
        &["TASK-99"],
    )];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate unknown dependency");
    assert_eq!(
        string_array(&simulation["missingDependencies"]),
        vec!["TASK-99".to_string()]
    );
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let refused = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-unknown".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    match &refused {
        Err(PlanError::DependencyClosure { missing }) => {
            assert_eq!(
                missing,
                &vec!["TASK-99".to_string()],
                "apply must refuse with the closure gap simulation identified"
            );
        }
        other => panic!("expected closure refusal, got {other:?}"),
    }
    assert!(task_by_title(&root, "Unknown follower").is_none());
}
