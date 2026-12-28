//! Characterization of the provisional alias assignment and
//! structured-reference rewrite journey through the public API only
//! (HDB-199): a locally minted provisional alias that collides at
//! publication moves to the next free number, a subtask follows its
//! parent by stable identity, replaying the same pending assignment
//! returns the stored final alias, the batch `PublicationMap`
//! resolves provisional aliases inside that batch, and references
//! the batch does not own (external aliases, already-final aliases
//! and non-work-item link targets) stay byte-identical. This file
//! pins, before `work_item.rs` is split into the private `identity`,
//! `aliases` and `references` submodules behind its facade, the
//! visible outcomes of the journey; the refactor must keep every
//! assertion here green unchanged.

use hodei_boards_core::extension::{LinkRelation, TypedLink};
use hodei_boards_core::work_item::{
    rewrite_structured_refs, AliasError, AliasState, HumanAlias, PendingAssignment, PublicationMap,
    StableWorkItemId, TaskStructuredRefs,
};

fn stable(key: &str) -> StableWorkItemId {
    StableWorkItemId::from_operation_key(key).expect("valid operation key")
}

fn alias(value: &str) -> HumanAlias {
    HumanAlias::parse(value).expect("valid alias")
}

fn link(target: &str) -> TypedLink {
    TypedLink {
        relation: LinkRelation::Evidence,
        target: target.to_string(),
        provenance: "https://example.invalid/run/1".to_string(),
        revision: Some("sha256:abc123".to_string()),
    }
}

#[test]
fn provisional_assignment_moves_on_collision_and_replays() {
    let mut state = AliasState::new();
    // TASK-8 is already taken outside this state and TASK-7 is a
    // frozen historical number.
    state.occupy_external(alias("TASK-8"));
    state
        .record_pre_existing(stable("op-seed"), alias("TASK-7"))
        .expect("seed");

    // The pending task minted TASK-8 locally; publication moves it.
    let parent = state
        .assign(&PendingAssignment::new(stable("op-a"), alias("TASK-8")))
        .expect("assign parent");
    assert_eq!(parent.provisional(), &alias("TASK-8"));
    assert_eq!(parent.final_alias(), &alias("TASK-9"));

    // Its subtask follows the parent final by stable identity, not
    // by the provisional text, and keeps its suffix.
    let child = state
        .assign(&PendingAssignment::child(
            stable("op-a1"),
            alias("TASK-8.1"),
            stable("op-a"),
        ))
        .expect("assign child");
    assert_eq!(child.final_alias(), &alias("TASK-9.1"));
    assert_eq!(state.final_for(&stable("op-a")), Some(&alias("TASK-9")));
    assert_eq!(state.final_for(&stable("op-a1")), Some(&alias("TASK-9.1")));

    // Replaying the same pending assignment mints nothing new.
    let recorded = state.assignments().len();
    let replay = state
        .assign(&PendingAssignment::new(stable("op-a"), alias("TASK-8")))
        .expect("replay parent");
    assert_eq!(replay, parent);
    assert_eq!(state.assignments().len(), recorded);

    // The same stable identity with a different provisional alias is
    // a conflict, not a silent renumbering.
    assert!(matches!(
        state.assign(&PendingAssignment::new(stable("op-a"), alias("TASK-10"))),
        Err(AliasError::ConflictingAssignment { .. })
    ));
    // The frozen historical number never moves, and a newcomer
    // proposing it moves instead.
    assert_eq!(state.final_for(&stable("op-seed")), Some(&alias("TASK-7")));
    let newcomer = state
        .assign(&PendingAssignment::new(stable("op-new"), alias("TASK-7")))
        .expect("newcomer over historical number");
    // TASK-7 (historical), TASK-8 (external) and TASK-9 (parent) are
    // all taken, so the newcomer lands on the next free root.
    assert_eq!(newcomer.final_alias(), &alias("TASK-10"));
}

#[test]
fn publication_map_resolves_structured_refs_and_leaves_external_refs_intact() {
    let mut state = AliasState::new();
    state.occupy_external(alias("TASK-8"));
    let parent = state
        .assign(&PendingAssignment::new(stable("op-a"), alias("TASK-8")))
        .expect("assign parent");
    let child = state
        .assign(&PendingAssignment::child(
            stable("op-a1"),
            alias("TASK-8.1"),
            stable("op-a"),
        ))
        .expect("assign child");
    assert_eq!(parent.final_alias().as_str(), "TASK-9");
    assert_eq!(child.final_alias().as_str(), "TASK-9.1");

    // The batch map resolves only this batch's provisional aliases.
    let map = PublicationMap::from_assignments(state.assignments()).expect("batch map");
    assert_eq!(map.resolve(&alias("TASK-8")), Some(&alias("TASK-9")));
    assert_eq!(map.resolve(&alias("TASK-8.1")), Some(&alias("TASK-9.1")));
    assert_eq!(map.resolve(&alias("TASK-99")), None);
    assert!(map.is_final(&alias("TASK-9")));
    assert!(!map.is_final(&alias("TASK-8")));

    let external_work_item = "hrn:hodei:boards:global:acme:WorkItem/TASK-99";
    let final_work_item = "hrn:hodei:boards:global:acme:WorkItem/TASK-9";
    let other_resource = "hrn:hodei:boards:global:acme:Repository/repo";
    let plain_url = "https://example.invalid/TASK-8";
    let mut refs = TaskStructuredRefs {
        dependencies: vec![alias("TASK-8"), alias("TASK-99")],
        parent_task_id: Some(alias("TASK-8")),
        subtasks: vec![alias("TASK-8.1")],
        evidence_links: vec![
            link("hrn:hodei:boards:global:acme:WorkItem/TASK-8"),
            link(external_work_item),
            link(final_work_item),
            link(other_resource),
            link(plain_url),
        ],
    };
    let report = rewrite_structured_refs(&mut refs, &map);

    // Owned structured references follow the provisional resolution.
    assert_eq!(refs.dependencies, vec![alias("TASK-9"), alias("TASK-99")]);
    assert_eq!(refs.parent_task_id, Some(alias("TASK-9")));
    assert_eq!(refs.subtasks, vec![alias("TASK-9.1")]);
    assert_eq!(
        refs.evidence_links[0].target,
        "hrn:hodei:boards:global:acme:WorkItem/TASK-9"
    );
    // External, already-final and non-work-item targets are intact.
    assert_eq!(refs.evidence_links[1].target, external_work_item);
    assert_eq!(refs.evidence_links[2].target, final_work_item);
    assert_eq!(refs.evidence_links[3].target, other_resource);
    assert_eq!(refs.evidence_links[4].target, plain_url);
    // Exactly the four owned references changed; the foreign alias
    // is reported once, in first-seen order, and left unchanged.
    assert_eq!(report.rewritten(), 4);
    assert_eq!(report.unresolved(), &[alias("TASK-99")]);
}

#[test]
fn ambiguous_provisional_in_one_batch_is_refused() {
    // One provisional alias owned by two stable identities with
    // different finals cannot be resolved inside a single batch.
    assert!(matches!(
        PublicationMap::from_assignments(&[
            parent_assignment("op-a", "TASK-8", "TASK-9"),
            parent_assignment("op-b", "TASK-8", "TASK-8"),
        ]),
        Err(AliasError::AmbiguousProvisional { .. })
    ));
    // The same provisional with the same final is unambiguous.
    assert!(PublicationMap::from_assignments(&[
        parent_assignment("op-a", "TASK-8", "TASK-9"),
        parent_assignment("op-a-again", "TASK-8", "TASK-9"),
    ])
    .is_ok());
}

fn parent_assignment(
    stable_key: &str,
    provisional: &str,
    final_alias: &str,
) -> hodei_boards_core::work_item::AliasAssignment {
    hodei_boards_core::work_item::AliasAssignment::new(
        stable(stable_key),
        alias(provisional),
        alias(final_alias),
        None,
    )
}
