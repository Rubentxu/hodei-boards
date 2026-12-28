//! Plan persistence and recovery tests: stale-base refusals, races
//! after a partial apply and resuming after an interruption
//! without duplicating operations.

use super::*;

#[test]
fn stale_base_rejected_and_draft_reusable_after_restore() {
    let root = rehearsal_project("stale-base");
    let path = write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let original_bytes = fs::read(&path).expect("read original bytes");
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![edit_item(
        "source-a",
        "TASK-1",
        ChangeEdit {
            title: Some("Alpha v2".to_string()),
            ..ChangeEdit::default()
        },
    )];
    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
        .expect("simulate stale-base plan");
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    // Another writer moves the targeted task after simulation.
    edit_task(
        &project,
        "TASK-1",
        EditTaskInput {
            description: Some("Intervening body.".to_string()),
            ..EditTaskInput::default()
        },
    )
    .expect("intervening edit");
    let refused = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None);
    match &refused {
        Err(PlanError::StaleBase { keys }) => {
            assert_eq!(keys, &vec!["TASK-1".to_string()]);
        }
        other => panic!("expected stale-base refusal, got {other:?}"),
    }
    assert_eq!(plan_error_code(&refused), CODE_PLAN_STALE_BASE);
    assert_eq!(
        task_by_title(&root, "Alpha")
            .expect("task is still the intervening one")
            .description,
        "Intervening body."
    );

    // The refusal preserved the draft: still pending, still loadable.
    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("draft preserved");
    assert_eq!(
        string_array(&receipts["pending"]),
        vec!["TASK-1".to_string()]
    );
    assert_eq!(receipts["complete"], json!(false));

    // Restoring the simulated bytes makes the same draft applicable.
    fs::write(&path, &original_bytes).expect("restore simulated bytes");
    let applied = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["TASK-1".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("draft reusable after restore");
    assert_eq!(applied["receipt"]["confirmed"], json!(1));
    assert!(task_by_title(&root, "Alpha v2").is_some());
}
#[test]
fn race_after_partial_apply_preserves_prior_receipts() {
    let root = rehearsal_project("race-receipts");
    let task_one_path = write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    write_task_with_dependencies(&root, "TASK-2", "Beta", &[]);
    let original_bytes = fs::read(&task_one_path).expect("read original bytes");
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Race A", &[]),
        edit_item(
            "source-a",
            "TASK-1",
            ChangeEdit {
                title: Some("Alpha v2".to_string()),
                ..ChangeEdit::default()
            },
        ),
        edit_item(
            "source-a",
            "TASK-2",
            ChangeEdit {
                title: Some("Beta v2".to_string()),
                ..ChangeEdit::default()
            },
        ),
    ];
    let simulation =
        simulate_plan(&project, &binding, &items, &claims, NOW, None).expect("simulate race plan");
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    let first = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply first operation");
    assert_eq!(first["receipt"]["confirmed"], json!(1));
    let first_operation = first["items"][0]["operationId"]
        .as_str()
        .expect("first operation id")
        .to_string();

    // A race after validation: another writer moves TASK-1.
    edit_task(
        &project,
        "TASK-1",
        EditTaskInput {
            description: Some("Intervening body.".to_string()),
            ..EditTaskInput::default()
        },
    )
    .expect("intervening edit");
    let refused = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None);
    match &refused {
        Err(PlanError::StaleBase { keys }) => {
            assert_eq!(keys, &vec!["TASK-1".to_string()]);
        }
        other => panic!("expected stale-base refusal, got {other:?}"),
    }
    // The conditional effects stopped: TASK-2 kept its title
    // and the intervening body is untouched.
    assert_eq!(
        task_by_title(&root, "Beta")
            .expect("TASK-2 unchanged")
            .title,
        "Beta"
    );
    assert_eq!(
        task_by_title(&root, "Alpha")
            .expect("intervening task")
            .description,
        "Intervening body."
    );
    // Prior receipts are conserved, not disguised as success
    // for the refused subset.
    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("receipts");
    assert_eq!(receipts["complete"], json!(false));
    assert_eq!(
        string_array(&receipts["pending"]),
        vec!["TASK-1".to_string(), "TASK-2".to_string()]
    );
    let recorded = receipts["receipts"].as_array().expect("recorded receipts");
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["operationId"], json!(first_operation));
    assert_eq!(recorded[0]["state"], json!("confirmed"));

    // Restoring the simulated bytes makes the draft applicable
    // again, reusing the first receipt instead of duplicating.
    fs::write(&task_one_path, &original_bytes).expect("restore simulated bytes");
    let applied = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("apply after restore");
    assert_eq!(applied["receipt"]["confirmed"], json!(3));
    assert_eq!(
        string_array(&applied["appliedNow"]),
        vec!["TASK-1".to_string(), "TASK-2".to_string()]
    );
    assert_eq!(
        loaded_tasks(&root).len(),
        3,
        "resume duplicated the creation"
    );
    assert!(task_by_title(&root, "Race A").is_some());
    assert!(task_by_title(&root, "Alpha v2").is_some());
    assert!(task_by_title(&root, "Beta v2").is_some());
    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("final receipts");
    assert_eq!(receipts["complete"], json!(true));
    assert_eq!(string_array(&receipts["pending"]), Vec::<String>::new());
}
#[test]
fn resume_after_interruption_after_second_operation_without_duplicates() {
    let root = rehearsal_project("resume-crash");
    write_task_with_dependencies(&root, "TASK-1", "Alpha", &[]);
    let project = ProjectContext::open(&root).expect("open project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        create_item("source-a", "new-a", "Resume A", &[]),
        create_item("source-a", "new-b", "Resume B", &["new-a"]),
        create_item("source-a", "new-c", "Resume C", &["new-b"]),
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
        .expect("simulate resume plan");
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();

    // First two operations in dependency order complete and
    // persist their operation receipts.
    let first = apply_plan(
        &project,
        &plan_id,
        &binding,
        &["new-a".to_string(), "new-b".to_string()],
        None,
        &claims,
        NOW,
        None,
    )
    .expect("apply first two operations");
    assert_eq!(
        string_array(&first["appliedNow"]),
        vec!["new-a".to_string(), "new-b".to_string()]
    );
    let first_operations: BTreeMap<String, String> = first["items"]
        .as_array()
        .expect("first items")
        .iter()
        .filter_map(|entry| {
            Some((
                entry.get("key")?.as_str()?.to_string(),
                entry.get("operationId")?.as_str()?.to_string(),
            ))
        })
        .collect();
    assert_eq!(loaded_tasks(&root).len(), 3);

    // Interruption after the second operation: the durable
    // operation receipts exist, but the interrupted
    // confirmation never landed its final plan save, so the
    // stored applied ledger is stale. Reproduce that exact
    // durable state by reverting only the ledger; receipts
    // and created tasks stay as the interruption left them.
    let store = FileProposalStore::for_project(&project);
    let mut document = store
        .load_plan(&plan_id)
        .expect("load stored plan")
        .expect("stored plan document");
    assert!(document["applied"].get("new-a").is_some());
    assert!(document["applied"].get("new-b").is_some());
    document["applied"] = json!({});
    store
        .save_plan(&plan_id, &document)
        .expect("save stale ledger");

    // Resuming folds the durable receipts before validating:
    // neither gate (duplicate title, stale base) may refuse
    // work already applied, and no operation repeats.
    let resumed = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("resume after interruption");
    assert_eq!(
        string_array(&resumed["appliedNow"]),
        vec!["new-c".to_string(), "TASK-1".to_string()]
    );
    assert_eq!(resumed["receipt"]["confirmed"], json!(4));
    for entry in resumed["items"].as_array().expect("resumed items") {
        let key = entry["key"].as_str().expect("resumed key");
        assert_eq!(entry["receipt"]["state"], json!("confirmed"));
        if let Some(operation) = first_operations.get(key) {
            assert_eq!(
                entry["operationId"].as_str(),
                Some(operation.as_str()),
                "resumed {key} must reuse its durable operation"
            );
        }
    }
    assert_eq!(loaded_tasks(&root).len(), 4, "resume duplicated a creation");
    let resume_b = task_by_title(&root, "Resume B").expect("Resume B created once");
    let resume_c = task_by_title(&root, "Resume C").expect("Resume C created");
    assert!(resume_c.dependencies.contains(&resume_b.id));
    assert!(task_by_title(&root, "Alpha v2").is_some());

    // Repeating the confirmation afterwards repeats nothing.
    let repeated = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("repeat confirmation after resume");
    assert_eq!(string_array(&repeated["appliedNow"]), Vec::<String>::new());
    assert_eq!(loaded_tasks(&root).len(), 4);
    let receipts = plan_receipts(&project, &plan_id, &binding, None).expect("final receipts");
    assert_eq!(receipts["complete"], json!(true));
    assert_eq!(receipts["receipts"].as_array().expect("receipts").len(), 4);
}
