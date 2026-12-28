//! Plan apply tests: dependency closure, head-first ordering,
//! sibling duplicates and receipts grouped by source.

use super::*;

#[test]
fn subset_requires_closure_then_applies_idempotently_with_receipts_by_source() {
    let root = rehearsal_project("closure-idem");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Alpha followup", &[]),
        create_item("source-b", "new-b", "Beta followup", &["new-a"]),
        edit_item(
            "source-a",
            "TASK-1",
            ChangeEdit {
                title: Some("Alpha v2".to_string()),
                ..ChangeEdit::default()
            },
        ),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate closure plan");
    assert_eq!(string_array(&simulation["cycles"]), Vec::<String>::new());
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    // new-b without its new-a dependency inside the subset refuses.
    let refused = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    match &refused {
        Err(PlanError::DependencyClosure { missing }) => {
            assert_eq!(missing, &vec!["new-a".to_string()]);
        }
        other => panic!("expected closure refusal, got {other:?}"),
    }
    assert_eq!(plan_error_code(&refused), CODE_PLAN_CLOSURE);
    assert_eq!(
        loaded_tasks(&root).len(),
        1,
        "closure refusal created a task"
    );

    // The closed subset applies; the draft survived the refusal.
    let applied = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string(), "new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply closed subset");
    assert_eq!(applied["receipt"]["confirmed"], json!(2));
    assert_eq!(applied["globalAtomicity"], json!(false));
    let new_a = task_by_title(&root, "Alpha followup").expect("new-a created");
    let new_b = task_by_title(&root, "Beta followup").expect("new-b created");
    assert!(
        new_b.dependencies.contains(&new_a.id),
        "new-b must depend on the real id of new-a, got {:?}",
        new_b.dependencies
    );
    let first_operations: Vec<String> = applied["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|entry| {
            entry
                .get("operationId")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();

    // Repeating the same confirmation creates nothing twice.
    let repeated = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string(), "new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("repeat confirmation");
    let repeated_operations: Vec<String> = repeated["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|entry| {
            entry
                .get("operationId")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    assert_eq!(repeated_operations, first_operations);
    assert_eq!(repeated["receipt"]["confirmed"], json!(2));
    assert_eq!(loaded_tasks(&root).len(), 3, "repeat duplicated a creation");

    // The remaining edit applies on the same stored draft.
    let edited = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["TASK-1".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply remaining edit");
    assert_eq!(edited["receipt"]["confirmed"], json!(1));
    assert_eq!(
        task_by_title(&root, "Alpha v2").expect("edited task").id,
        "TASK-1"
    );

    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("plan receipts");
    assert_eq!(receipts["complete"], json!(true));
    assert_eq!(string_array(&receipts["pending"]), Vec::<String>::new());
    assert_eq!(receipts["receipts"].as_array().expect("receipts").len(), 3);
    let sources: Vec<String> = receipts["bySource"]
        .as_array()
        .expect("by source")
        .iter()
        .filter_map(|entry| {
            entry
                .get("source")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    assert_eq!(
        sources,
        vec!["source-a".to_string(), "source-b".to_string()]
    );
}
#[test]
fn receipts_and_pending_by_source_after_partial_apply() {
    let root = rehearsal_project("by-source");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Alpha followup", &[]),
        create_item("source-b", "new-b", "Beta followup", &["new-a"]),
        edit_item(
            "source-a",
            "TASK-1",
            ChangeEdit {
                title: Some("Alpha v2".to_string()),
                ..ChangeEdit::default()
            },
        ),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate by-source plan");
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    // Apply only source-a's edit: source-b stays fully pending.
    apply_plan(
        &project,
        &plan_id,
        &binding,
        &["TASK-1".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply source-a edit");

    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("partial receipts");
    assert_eq!(receipts["globalAtomicity"], json!(false));
    assert_eq!(receipts["complete"], json!(false));
    let by_source = receipts["bySource"].as_array().expect("by source");
    let source_a = by_source
        .iter()
        .find(|entry| entry.get("source").and_then(Value::as_str) == Some("source-a"))
        .expect("source-a group");
    let source_b = by_source
        .iter()
        .find(|entry| entry.get("source").and_then(Value::as_str) == Some("source-b"))
        .expect("source-b group");
    assert_eq!(
        string_array(&source_a["pending"]),
        vec!["new-a".to_string()],
        "source-a pending holds only its unapplied creation"
    );
    assert_eq!(
        string_array(&source_b["pending"]),
        vec!["new-b".to_string()],
        "source-b pending holds its whole origin"
    );
    let edited_entry = source_a["items"]
        .as_array()
        .expect("source-a items")
        .iter()
        .find(|entry| entry.get("key").and_then(Value::as_str) == Some("TASK-1"))
        .expect("edited entry");
    assert_eq!(edited_entry["status"], json!("confirmed"));
    assert!(
        edited_entry["receipt"].is_object(),
        "confirmed entry must carry its receipt"
    );
    assert_eq!(
        string_array(&receipts["pending"])
            .into_iter()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["new-a".to_string(), "new-b".to_string()])
    );

    // Applying source-a's creation advances only that source.
    apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply source-a creation");
    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("receipts after");
    let by_source = receipts["bySource"].as_array().expect("by source");
    let source_b = by_source
        .iter()
        .find(|entry| entry.get("source").and_then(Value::as_str) == Some("source-b"))
        .expect("source-b group");
    assert_eq!(
        string_array(&source_b["pending"]),
        vec!["new-b".to_string()]
    );
    assert_eq!(
        string_array(&receipts["pending"]),
        vec!["new-b".to_string()]
    );
}
#[test]
fn reversed_chain_applies_head_first() {
    let root = rehearsal_project("reversed-chain");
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
    assert_eq!(string_array(&simulation["cycles"]), Vec::<String>::new());
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let applied = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("apply reversed chain");
    assert_eq!(
        string_array(&applied["appliedNow"]),
        vec![
            "new-a".to_string(),
            "new-b".to_string(),
            "new-c".to_string()
        ],
        "reversed chain must execute head-first"
    );
    let chain_b = task_by_title(&root, "Chain B").expect("chain B created");
    let chain_c = task_by_title(&root, "Chain C").expect("chain C created");
    assert!(chain_c.dependencies.contains(&chain_b.id));
    assert!(chain_b
        .dependencies
        .contains(&task_by_title(&root, "Chain A").expect("chain A created").id));
}
#[test]
fn diamond_applies_in_sweep_tie_break_order() {
    let root = rehearsal_project("diamond");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-d", "Diamond D", &["new-b", "new-c"]),
        create_item("source-a", "new-c", "Diamond C", &["new-a"]),
        create_item("source-a", "new-b", "Diamond B", &["new-a"]),
        create_item("source-a", "new-a", "Diamond A", &[]),
    ];
    let simulation =
        simulate_plan(&project, &binding, &items, &claims, NOW, None).expect("simulate diamond");
    assert_eq!(string_array(&simulation["cycles"]), Vec::<String>::new());
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let applied = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("apply diamond");
    // The former sweep order for pending [d, c, b, a] emits a in
    // the first pass, then c and b in pending position order.
    assert_eq!(
        string_array(&applied["appliedNow"]),
        vec![
            "new-a".to_string(),
            "new-c".to_string(),
            "new-b".to_string(),
            "new-d".to_string()
        ]
    );
    let diamond_d = task_by_title(&root, "Diamond D").expect("diamond D created");
    let mut deps = diamond_d.dependencies.clone();
    deps.sort();
    let mut expected = vec![
        task_by_title(&root, "Diamond B").expect("B").id,
        task_by_title(&root, "Diamond C").expect("C").id,
    ];
    expected.sort();
    assert_eq!(deps, expected);
}
#[test]
fn omitted_dependency_refuses_then_applied_dependency_closes() {
    let root = rehearsal_project("omitted-node");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Omitted A", &[]),
        create_item("source-a", "new-b", "Omitted B", &["new-a"]),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate omitted plan");
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    // A selected key that does not exist in the plan is invalid.
    let ghost = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["ghost".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    match &ghost {
        Err(PlanError::Invalid(message)) => {
            assert!(message.contains("unknown plan key ghost"), "got {message}");
        }
        other => panic!("expected invalid-selection refusal, got {other:?}"),
    }

    // Omitting the dependency from the subset refuses closure.
    let refused = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    match &refused {
        Err(PlanError::DependencyClosure { missing }) => {
            assert_eq!(missing, &vec!["new-a".to_string()]);
        }
        other => panic!("expected closure refusal, got {other:?}"),
    }
    assert_eq!(plan_error_code(&refused), CODE_PLAN_CLOSURE);
    assert!(task_by_title(&root, "Omitted B").is_none());

    // Once applied, the omitted node closes the subset instead
    // of blocking its ordering.
    apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply omitted dependency first");
    let applied = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("applied dependency closes the subset");
    assert_eq!(
        string_array(&applied["appliedNow"]),
        vec!["new-b".to_string()]
    );
    assert!(task_by_title(&root, "Omitted B").is_some());
}
#[test]
fn sibling_duplicate_creations_refuse_together() {
    let root = rehearsal_project("sibling-duplicate");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let before = board_snapshot(&root);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Same Title", &[]),
        create_item("source-a", "new-b", "  same   TITLE ", &[]),
    ];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulation flags both siblings");
    let flags: Vec<bool> = simulation["items"]
        .as_array()
        .expect("simulated items")
        .iter()
        .map(|entry| entry["duplicateCandidate"] == json!(true))
        .collect();
    assert_eq!(flags, vec![true, true]);
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    // Applying both together refuses with both keys, exactly
    // the identification the simulation reported.
    let refused = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None);
    match &refused {
        Err(PlanError::DuplicateCandidate { keys }) => {
            assert_eq!(keys, &vec!["new-a".to_string(), "new-b".to_string()]);
        }
        other => panic!("expected duplicate refusal, got {other:?}"),
    }
    assert_eq!(plan_error_code(&refused), CODE_PLAN_DUPLICATE);
    assert_eq!(
        board_snapshot(&root),
        before,
        "duplicate refusal created a task"
    );
    // A single sibling still applies; the other then refuses
    // against the title now present on the board.
    apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply one sibling");
    let refused = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    );
    match &refused {
        Err(PlanError::DuplicateCandidate { keys }) => {
            assert_eq!(keys, &vec!["new-b".to_string()]);
        }
        other => panic!("expected board duplicate refusal, got {other:?}"),
    }
    assert_eq!(loaded_tasks(&root).len(), 2);
}
