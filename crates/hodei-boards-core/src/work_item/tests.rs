use super::*;

#[test]
fn constructs_canonical_work_item_hrn() {
    let item = WorkItemRef::new("hodei", "global", "acme", "HDB-1").expect("valid HRN");
    assert_eq!(
        item.to_string(),
        "hrn:hodei:boards:global:acme:WorkItem/HDB-1"
    );
    assert_eq!(item.account(), "acme");
    assert_eq!(item.path(), "HDB-1");
}

#[test]
fn round_trips_through_parser() {
    let raw = "hrn:hodei:boards:eu:acme:WorkItem/HDB-42/subtask";
    let item: WorkItemRef = raw.parse().expect("valid work item ref");
    assert_eq!(item.hrn().canonical(), raw);
    assert_eq!(item.hrn().service(), HRN_SERVICE);
}

#[test]
fn rejects_hrn_of_another_resource_type_or_service() {
    let other_type = "hrn:hodei:boards:global:acme:Repository/repo";
    assert!(WorkItemRef::parse(other_type).is_err());
    let other_service = "hrn:hodei:artifacts:global:acme:WorkItem/HDB-1";
    assert!(WorkItemRef::parse(other_service).is_err());
}

#[test]
fn canonicalizes_service_case_from_contract() {
    let raw = "hrn:hodei:Boards:global:acme:WorkItem/HDB-1";
    let item = WorkItemRef::parse(raw).expect("service is lowercased by hodei-hrn");
    assert_eq!(
        item.to_string(),
        "hrn:hodei:boards:global:acme:WorkItem/HDB-1"
    );
}

fn stable(key: &str) -> StableWorkItemId {
    StableWorkItemId::from_operation_key(key).expect("valid operation key")
}

fn alias(value: &str) -> HumanAlias {
    HumanAlias::parse(value).expect("valid alias")
}

#[test]
fn stable_identity_composes_from_operation_identity() {
    assert_eq!(stable("op-create-a"), stable("op-create-a"));
    assert_ne!(stable("op-create-a"), stable("op-create-b"));
    assert_eq!(stable("op-create-a").operation_key(), "op-create-a");
    assert!(StableWorkItemId::from_operation_key("").is_err());
    assert!(StableWorkItemId::from_operation_key("bad\nkey").is_err());
    assert!(StableWorkItemId::from_operation_key(&"x".repeat(513)).is_err());
}

#[test]
fn human_alias_canonicalizes_prefix_and_rejects_bad_shapes() {
    assert_eq!(alias("task-8").as_str(), "TASK-8");
    assert_eq!(alias("TASK-008.1").as_str(), "TASK-008.1");
    assert_eq!(alias("TASK-8.1").parent_alias(), Some(alias("TASK-8")));
    assert_eq!(alias("TASK-8").parent_alias(), None);
    assert_eq!(
        alias("TASK-008").with_root_number(9).expect("renumber"),
        alias("TASK-009")
    );
    for bad in [
        "",
        "TASK",
        "TASK-",
        "-8",
        "TA SK-8",
        "TASK-8.",
        "TASK-8..1",
        "TASK-8 ",
    ] {
        assert!(HumanAlias::parse(bad).is_err(), "must reject {bad:?}");
    }
}

#[test]
fn first_publisher_keeps_provisional_second_moves_to_next_free() {
    let mut state = AliasState::new();
    state
        .record_pre_existing(stable("op-seed"), alias("TASK-7"))
        .expect("seed");
    let b = state
        .assign(&PendingAssignment::new(stable("op-b"), alias("TASK-8")))
        .expect("assign b");
    assert_eq!(b.final_alias(), &alias("TASK-8"));
    let a = state
        .assign(&PendingAssignment::new(stable("op-a"), alias("TASK-8")))
        .expect("assign a");
    assert_eq!(
        a.final_alias(),
        &alias("TASK-9"),
        "collision moves to next free"
    );
    // Replay: same stable identity and provisional returns the same final.
    let replay = state
        .assign(&PendingAssignment::new(stable("op-a"), alias("TASK-8")))
        .expect("replay a");
    assert_eq!(replay, a);
    assert_eq!(state.assignments().len(), 3, "replay mints nothing");
    // Same stable identity with a different provisional is a conflict.
    assert!(matches!(
        state.assign(&PendingAssignment::new(stable("op-a"), alias("TASK-9"))),
        Err(AliasError::ConflictingAssignment { .. })
    ));
}

#[test]
fn reverse_publication_order_swaps_who_keeps_the_number() {
    let mut state = AliasState::new();
    state
        .record_pre_existing(stable("op-seed"), alias("TASK-7"))
        .expect("seed");
    let a = state
        .assign(&PendingAssignment::new(stable("op-a"), alias("TASK-8")))
        .expect("assign a");
    let b = state
        .assign(&PendingAssignment::new(stable("op-b"), alias("TASK-8")))
        .expect("assign b");
    assert_eq!(
        (a.final_alias().as_str(), b.final_alias().as_str()),
        ("TASK-8", "TASK-9")
    );
}

#[test]
fn subtask_follows_parent_final_and_keeps_its_suffix() {
    let mut state = AliasState::new();
    state.occupy_external(alias("TASK-8"));
    let parent = state
        .assign(&PendingAssignment::new(stable("op-a"), alias("TASK-8")))
        .expect("assign parent");
    assert_eq!(parent.final_alias(), &alias("TASK-9"));
    let child = state
        .assign(&PendingAssignment::child(
            stable("op-a1"),
            alias("TASK-8.1"),
            stable("op-a"),
        ))
        .expect("assign child");
    assert_eq!(child.final_alias(), &alias("TASK-9.1"));
    let grandchild = state
        .assign(&PendingAssignment::child(
            stable("op-a11"),
            alias("TASK-8.1.1"),
            stable("op-a1"),
        ))
        .expect("assign grandchild");
    assert_eq!(grandchild.final_alias(), &alias("TASK-9.1.1"));
    assert!(matches!(
        state.assign(&PendingAssignment::child(
            stable("op-orphan"),
            alias("TASK-8.9"),
            stable("op-missing"),
        )),
        Err(AliasError::UnknownParent { .. })
    ));
}

#[test]
fn pre_existing_number_never_moves() {
    let mut state = AliasState::new();
    let seed = state
        .record_pre_existing(stable("op-seed"), alias("TASK-7"))
        .expect("seed");
    assert_eq!(
        state
            .record_pre_existing(stable("op-seed"), alias("TASK-7"))
            .expect("seed replay"),
        seed
    );
    assert!(matches!(
        state.record_pre_existing(stable("op-seed"), alias("TASK-70")),
        Err(AliasError::PreExistingImmutable { .. })
    ));
    assert!(matches!(
        state.assign(&PendingAssignment::new(stable("op-seed"), alias("TASK-70"))),
        Err(AliasError::PreExistingImmutable { .. })
    ));
    // A different task proposing the historical number moves instead.
    let newcomer = state
        .assign(&PendingAssignment::new(stable("op-new"), alias("TASK-7")))
        .expect("newcomer");
    assert_eq!(newcomer.final_alias(), &alias("TASK-8"));
    assert_eq!(state.final_for(&stable("op-seed")), Some(&alias("TASK-7")));
}

#[test]
fn rewrite_touches_only_structured_refs_of_the_batch() {
    // Batch of clone A after B already took TASK-8: A's parent
    // moved TASK-8 -> TASK-9 and its child followed.
    let moved = AliasAssignment::new(stable("op-a"), alias("TASK-8"), alias("TASK-9"), None);
    let moved_child = AliasAssignment::new(
        stable("op-a1"),
        alias("TASK-8.1"),
        alias("TASK-9.1"),
        Some(stable("op-a")),
    );
    let map = PublicationMap::from_assignments(&[moved, moved_child]).expect("map");
    let mut refs = TaskStructuredRefs {
        dependencies: vec![alias("TASK-8"), alias("TASK-99")],
        parent_task_id: Some(alias("TASK-8")),
        subtasks: vec![alias("TASK-8.1")],
        evidence_links: vec![crate::extension::TypedLink {
            relation: crate::extension::LinkRelation::Evidence,
            target: "hrn:hodei:boards:global:acme:WorkItem/TASK-8".to_string(),
            provenance: "https://example.invalid/run/1".to_string(),
            revision: Some("sha256:abc123".to_string()),
        }],
    };
    let report = rewrite_structured_refs(&mut refs, &map);
    assert_eq!(refs.dependencies, vec![alias("TASK-9"), alias("TASK-99")]);
    assert_eq!(refs.parent_task_id, Some(alias("TASK-9")));
    assert_eq!(refs.subtasks, vec![alias("TASK-9.1")]);
    assert_eq!(
        refs.evidence_links[0].target,
        "hrn:hodei:boards:global:acme:WorkItem/TASK-9"
    );
    assert_eq!(report.rewritten(), 4);
    assert_eq!(report.unresolved(), &[alias("TASK-99")]);

    // The same provisional owned by two stables in one map is ambiguous.
    let clash_a = AliasAssignment::new(stable("op-a"), alias("TASK-8"), alias("TASK-9"), None);
    let clash_b = AliasAssignment::new(stable("op-b"), alias("TASK-8"), alias("TASK-8"), None);
    assert!(matches!(
        PublicationMap::from_assignments(&[clash_a, clash_b]),
        Err(AliasError::AmbiguousProvisional { .. })
    ));
}
