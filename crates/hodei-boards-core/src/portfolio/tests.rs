use super::*;
use crate::experience::{ExperienceScope, WorkFilter, WorkTaskInput, PLANNING_STATE_ABSENT};
use crate::extension::TaskIdentity;
use crate::federation::SourceRevision;

fn task(
    account: &str,
    source: &str,
    project: Option<&str>,
    id: &str,
    title: &str,
    status: &str,
    deps: &[&str],
) -> WorkTaskInput {
    WorkTaskInput {
        id: id.to_string(),
        title: title.to_string(),
        status: status.to_string(),
        assignees: Vec::new(),
        labels: Vec::new(),
        milestone: None,
        scope: ExperienceScope {
            account: account.to_string(),
            project_id: project.map(str::to_string),
            source_id: source.to_string(),
        },
        team: None,
        work_type: None,
        iteration: None,
        planning_state: PLANNING_STATE_ABSENT.to_string(),
        parent_task_id: None,
        dependencies: deps.iter().map(|dep| dep.to_string()).collect(),
    }
}

fn item(
    account: &str,
    source: &str,
    project: Option<&str>,
    id: &str,
    title: &str,
    status: &str,
    deps: &[&str],
    incarnation: Option<&str>,
) -> PortfolioTaskInput {
    PortfolioTaskInput {
        task: task(account, source, project, id, title, status, deps),
        incarnation: incarnation.map(str::to_string),
        file_revision: Some(format!("rev-{id}")),
    }
}

fn source(
    account: &str,
    source: &str,
    project: Option<&str>,
    state: PortfolioSourceState,
    tasks: Vec<PortfolioTaskInput>,
) -> PortfolioSourceInput {
    PortfolioSourceInput {
        account: account.to_string(),
        source_id: source.to_string(),
        project_id: project.map(str::to_string),
        source_hrn: None,
        state,
        revision: SourceRevision::git_sha("abcdef1", "HEAD").ok(),
        working_tree_dirty: false,
        observed_at_unix: Some(1_000),
        withheld_items: 0,
        configured_statuses: vec![
            "To Do".to_string(),
            "In Progress".to_string(),
            "Done".to_string(),
        ],
        terminal_status: Some("Done".to_string()),
        initial_status: Some("To Do".to_string()),
        tasks,
    }
}

fn entry<'a>(view: &'a PortfolioView, canonical: &str) -> &'a PortfolioEntry {
    view.entries
        .iter()
        .find(|entry| entry.canonical_key == canonical)
        .unwrap_or_else(|| panic!("entry {canonical} missing in {view:?}"))
}

#[test]
fn same_visible_id_in_two_sources_stays_distinct_and_global_link_crosses_to_owner() {
    let a = source(
        "acme",
        "src-a",
        Some("proj-a"),
        PortfolioSourceState::Ok,
        vec![
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-1",
                "Alpha one",
                "To Do",
                &[],
                Some("a1"),
            ),
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-2",
                "Alpha two",
                "To Do",
                &["TASK-1"],
                None,
            ),
        ],
    );
    let b = source(
        "acme",
        "src-b",
        Some("proj-b"),
        PortfolioSourceState::Ok,
        vec![item(
            "acme",
            "src-b",
            Some("proj-b"),
            "TASK-1",
            "Beta one",
            "Done",
            &[],
            Some("b1"),
        )],
    );
    let view = build_portfolio_view(
        &[a.clone(), b.clone()],
        &WorkFilter::default(),
        1_100,
        Some(300),
    );
    assert_eq!(view.coverage_status, "complete");
    assert_eq!(view.total_items, 3);
    let alpha = entry(&view, "acme/src-a/proj-a/TASK-1@a1");
    let beta = entry(&view, "acme/src-b/proj-b/TASK-1@b1");
    assert_eq!(alpha.title, "Alpha one");
    assert_eq!(beta.title, "Beta one");
    assert_ne!(alpha.canonical_key, beta.canonical_key);
    // Bare TASK-1 dep inside src-a resolves to Alpha, never Beta.
    let dependent = entry(&view, "acme/src-a/proj-a/TASK-2");
    assert_eq!(
        dependent.dependencies[0].resolved_key.as_deref(),
        Some("acme/src-a/proj-a/TASK-1@a1")
    );
    assert_eq!(dependent.state, ENTRY_BLOCKED);
    assert_eq!(beta.state, ENTRY_COMPLETED);
    // Portable links (canonical, deep link) cross to the owner.
    let opened = open_portable_link(
        &[a.clone(), b.clone()],
        "boards://acme/src-b/TASK-1@b1",
        1_100,
        Some(300),
    )
    .expect("deep link opens");
    assert_eq!(opened.title, "Beta one");
    let opened = open_portable_link(&[a, b], "acme/src-a/proj-a/TASK-1@a1", 1_100, Some(300))
        .expect("canonical opens");
    assert_eq!(opened.title, "Alpha one");
}

#[test]
fn open_link_to_foreign_or_missing_owner_is_one_uniform_not_found() {
    let a = source(
        "acme",
        "src-a",
        Some("proj-a"),
        PortfolioSourceState::Ok,
        vec![item(
            "acme",
            "src-a",
            Some("proj-a"),
            "TASK-1",
            "Alpha",
            "To Do",
            &[],
            Some("a1"),
        )],
    );
    let wrong_incarnation = open_portable_link(
        std::slice::from_ref(&a),
        "acme/src-a/proj-a/TASK-1@nope",
        1_100,
        Some(300),
    );
    let foreign_source = open_portable_link(
        std::slice::from_ref(&a),
        "boards://acme/src-b/TASK-1@b1",
        1_100,
        Some(300),
    );
    let missing_task = open_portable_link(
        std::slice::from_ref(&a),
        "acme/src-a/proj-a/TASK-9",
        1_100,
        Some(300),
    );
    assert_eq!(wrong_incarnation, Err(PortfolioError::NotFound));
    assert_eq!(foreign_source, Err(PortfolioError::NotFound));
    assert_eq!(missing_task, Err(PortfolioError::NotFound));
    assert_eq!(
        open_portable_link(std::slice::from_ref(&a), "not a link", 1_100, Some(300)),
        Err(PortfolioError::Invalid)
    );
}

#[test]
fn shared_descendant_is_counted_once_and_unlockable_names_sole_blocker() {
    // Diamond across projects: shared S (src-b) blocks both
    // A1 and A2 (src-a); A3 depends on A1 and A2.
    let shared = "boards://acme/src-b/TASK-5@s1";
    let a = source(
        "acme",
        "src-a",
        Some("proj-a"),
        PortfolioSourceState::Ok,
        vec![
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-1",
                "A1",
                "To Do",
                &[shared],
                None,
            ),
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-2",
                "A2",
                "To Do",
                &[shared],
                None,
            ),
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-3",
                "A3",
                "To Do",
                &["TASK-1", "TASK-2"],
                None,
            ),
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-4",
                "A4 free",
                "To Do",
                &[],
                None,
            ),
        ],
    );
    let b = source(
        "acme",
        "src-b",
        Some("proj-b"),
        PortfolioSourceState::Ok,
        vec![item(
            "acme",
            "src-b",
            Some("proj-b"),
            "TASK-5",
            "Shared",
            "To Do",
            &[],
            Some("s1"),
        )],
    );
    let view = build_portfolio_view(&[a, b], &WorkFilter::default(), 1_100, Some(300));
    let apex = entry(&view, "acme/src-a/proj-a/TASK-3");
    // A3 transitive: A1, A2, Shared — Shared once.
    assert_eq!(apex.transitive_blocker_keys.len(), 3, "{apex:?}");
    assert!(apex
        .transitive_blocker_keys
        .contains(&"acme/src-b/proj-b/TASK-5@s1".to_string()));
    // Global union: {A1, A2, Shared} = 3, Shared counted once.
    assert_eq!(view.unique_blocker_count, 3, "{view:?}");
    assert_eq!(view.blocked_count, 3);
    // Completing Shared alone unblocks A1 and A2 (not A3).
    let shared_entry = entry(&view, "acme/src-b/proj-b/TASK-5@s1");
    assert_eq!(
        shared_entry.unlocks,
        vec![
            "acme/src-a/proj-a/TASK-1".to_string(),
            "acme/src-a/proj-a/TASK-2".to_string()
        ]
    );
    assert_eq!(view.unlockable_count, 2);
    let free = entry(&view, "acme/src-a/proj-a/TASK-4");
    assert_eq!(free.state, ENTRY_OPEN);
    assert!(free.ready && free.unblocked);
    assert_eq!(shared_entry.state, ENTRY_OPEN);
}

#[test]
fn unknown_dependency_is_never_ready_or_unblocked() {
    let a = source(
        "acme",
        "src-a",
        Some("proj-a"),
        PortfolioSourceState::Ok,
        vec![
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-1",
                "Missing dep",
                "To Do",
                &["TASK-99"],
                None,
            ),
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-2",
                "Known plus missing",
                "To Do",
                &["TASK-3", "TASK-99"],
                None,
            ),
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-3",
                "Blocker",
                "To Do",
                &[],
                None,
            ),
        ],
    );
    let view = build_portfolio_view(&[a], &WorkFilter::default(), 1_100, Some(300));
    let missing = entry(&view, "acme/src-a/proj-a/TASK-1");
    assert_eq!(missing.state, ENTRY_UNKNOWN);
    assert!(!missing.ready && !missing.unblocked, "{missing:?}");
    assert_eq!(missing.dependencies[0].state, DEP_NOT_IN_SLICE);
    let mixed = entry(&view, "acme/src-a/proj-a/TASK-2");
    assert_eq!(mixed.state, ENTRY_BLOCKED_UNKNOWN);
    assert!(!mixed.ready && !mixed.unblocked, "{mixed:?}");
    assert_eq!(view.blocked_unknown_count, 2);
    assert!(
        view.unlockable.is_empty(),
        "unknowns never unlock: {view:?}"
    );
}

#[test]
fn down_or_stale_source_is_partial_with_served_revision_and_others_stay_useful() {
    let a = source(
        "acme",
        "src-a",
        Some("proj-a"),
        PortfolioSourceState::Ok,
        vec![item(
            "acme",
            "src-a",
            Some("proj-a"),
            "TASK-1",
            "Needs beta",
            "To Do",
            &["boards://acme/src-b/TASK-1@b1"],
            None,
        )],
    );
    let mut down_b = source(
        "acme",
        "src-b",
        Some("proj-b"),
        PortfolioSourceState::Unavailable,
        vec![item(
            "acme",
            "src-b",
            Some("proj-b"),
            "TASK-1",
            "Beta",
            "Done",
            &[],
            Some("b1"),
        )],
    );
    down_b.observed_at_unix = Some(900);
    let view = build_portfolio_view(
        &[a.clone(), down_b.clone()],
        &WorkFilter::default(),
        1_100,
        Some(300),
    );
    assert_eq!(view.coverage_status, "partial");
    assert_eq!(view.failed_sources, 1);
    let dependent = entry(&view, "acme/src-a/proj-a/TASK-1");
    assert_eq!(dependent.state, ENTRY_UNKNOWN, "{dependent:?}");
    assert_eq!(dependent.dependencies[0].state, DEP_UNKNOWN_SOURCE);
    assert!(!dependent.unblocked && !dependent.ready);
    // Down source contributes no entries but keeps its revision.
    assert_eq!(view.total_items, 1);
    let coverage_b = view
        .sources
        .iter()
        .find(|cov| cov.source_id.as_deref() == Some("src-b"))
        .expect("src-b coverage");
    assert_eq!(coverage_revision_value(coverage_b), "abcdef1");
    assert_eq!(coverage_b.visible_items, 0);

    // Stale by age: same shape, served revision retained.
    // Source A is observed fresh at the later instant.
    let mut stale_b = down_b;
    stale_b.state = PortfolioSourceState::Ok;
    stale_b.observed_at_unix = Some(100);
    let mut fresh_a = a;
    fresh_a.observed_at_unix = Some(9_900);
    let view = build_portfolio_view(
        &[fresh_a, stale_b],
        &WorkFilter::default(),
        10_000,
        Some(300),
    );
    assert_eq!(view.coverage_status, "partial");
    let coverage_b = view
        .sources
        .iter()
        .find(|cov| cov.source_id.as_deref() == Some("src-b"))
        .expect("src-b coverage");
    assert_eq!(coverage_b.state, "stale");
    assert!(coverage_b.stale);
    assert_eq!(coverage_revision_value(coverage_b), "abcdef1");
    let dependent = entry(&view, "acme/src-a/proj-a/TASK-1");
    assert_eq!(dependent.dependencies[0].state, DEP_UNKNOWN_SOURCE);
}

fn coverage_revision_value(coverage: &PortfolioSourceCoverage) -> &str {
    coverage
        .revision
        .as_ref()
        .expect("served revision")
        .value
        .as_str()
}

#[test]
fn denied_source_is_redacted_and_all_down_is_unknown_coverage() {
    let mut denied = source(
        "acme",
        "src-b",
        Some("proj-b"),
        PortfolioSourceState::PermissionDenied,
        vec![item(
            "acme",
            "src-b",
            Some("proj-b"),
            "TASK-1",
            "Beta",
            "To Do",
            &[],
            Some("b1"),
        )],
    );
    denied.revision = SourceRevision::git_sha("0123abc", "HEAD").ok();
    let view = build_portfolio_view(&[denied], &WorkFilter::default(), 1_100, Some(300));
    assert_eq!(view.coverage_status, "unknown");
    assert_eq!(view.withheld_sources, 1);
    assert_eq!(view.total_items, 0);
    let coverage = &view.sources[0];
    assert_eq!(coverage.source_id, None);
    assert_eq!(coverage.source_hrn, None);
    assert_eq!(coverage.revision, None);
    assert_eq!(coverage.state, "permission-denied");
}

#[test]
fn dependency_cycle_is_blocked_without_self_blocker_or_unlock() {
    // X <-> Y cycle plus one healthy sole-blocker pair: the
    // list terminates, both cycle members stay blocked, the
    // root never lists or counts itself, and no cycle pair
    // is unlockable. The healthy pair is untouched.
    let a = source(
        "acme",
        "src-a",
        Some("proj-a"),
        PortfolioSourceState::Ok,
        vec![
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-20",
                "Cycle X",
                "To Do",
                &["TASK-21"],
                None,
            ),
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-21",
                "Cycle Y",
                "To Do",
                &["TASK-20"],
                None,
            ),
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-30",
                "Healthy dependent",
                "To Do",
                &["TASK-31"],
                None,
            ),
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-31",
                "Healthy blocker",
                "To Do",
                &[],
                None,
            ),
        ],
    );
    let view = build_portfolio_view(&[a], &WorkFilter::default(), 1_100, Some(300));
    let x = entry(&view, "acme/src-a/proj-a/TASK-20");
    let y = entry(&view, "acme/src-a/proj-a/TASK-21");
    assert_eq!(x.state, ENTRY_BLOCKED, "{x:?}");
    assert_eq!(y.state, ENTRY_BLOCKED, "{y:?}");
    assert_eq!(
        x.transitive_blocker_keys,
        vec!["acme/src-a/proj-a/TASK-21".to_string()],
        "{x:?}"
    );
    assert_eq!(
        y.transitive_blocker_keys,
        vec!["acme/src-a/proj-a/TASK-20".to_string()],
        "{y:?}"
    );
    assert!(!x.ready && !x.unblocked && !y.ready && !y.unblocked);
    // Union is {Y, X, TASK-31}: each cycle member counted
    // once as the other's blocker, never as its own.
    assert_eq!(view.unique_blocker_count, 3, "{view:?}");
    assert_eq!(
        view.unlockable,
        vec![PortfolioUnlock {
            blocker_key: "acme/src-a/proj-a/TASK-31".to_string(),
            dependent_key: "acme/src-a/proj-a/TASK-30".to_string(),
        }],
        "{view:?}"
    );
    let blocker = entry(&view, "acme/src-a/proj-a/TASK-31");
    assert_eq!(
        blocker.unlocks,
        vec!["acme/src-a/proj-a/TASK-30".to_string()]
    );
}

#[test]
fn self_dependency_is_blocked_without_counting_itself() {
    let a = source(
        "acme",
        "src-a",
        Some("proj-a"),
        PortfolioSourceState::Ok,
        vec![item(
            "acme",
            "src-a",
            Some("proj-a"),
            "TASK-22",
            "Self dep",
            "To Do",
            &["TASK-22"],
            None,
        )],
    );
    let view = build_portfolio_view(&[a], &WorkFilter::default(), 1_100, Some(300));
    let entry = entry(&view, "acme/src-a/proj-a/TASK-22");
    assert_eq!(entry.state, ENTRY_BLOCKED, "{entry:?}");
    assert!(entry.transitive_blocker_keys.is_empty(), "{entry:?}");
    assert!(!entry.ready && !entry.unblocked, "{entry:?}");
    assert_eq!(view.unique_blocker_count, 0, "{view:?}");
    assert!(view.unlockable.is_empty(), "{view:?}");
    assert!(entry.unlocks.is_empty(), "{entry:?}");
}

#[test]
fn exact_duplicate_key_open_is_uniform_not_found() {
    // Two files carrying the same complete key in one
    // source: both list, but opening the exact key is the
    // same uniform NotFound as an absent task, never the
    // first entry in silence.
    let a = source(
        "acme",
        "src-a",
        Some("proj-a"),
        PortfolioSourceState::Ok,
        vec![
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-1",
                "Dup A",
                "To Do",
                &[],
                Some("d1"),
            ),
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-1",
                "Dup B",
                "Done",
                &[],
                Some("d1"),
            ),
        ],
    );
    let view = build_portfolio_view(
        std::slice::from_ref(&a),
        &WorkFilter::default(),
        1_100,
        Some(300),
    );
    assert_eq!(view.total_items, 2, "{view:?}");
    let duplicate = open_portable_link(
        std::slice::from_ref(&a),
        "acme/src-a/proj-a/TASK-1@d1",
        1_100,
        Some(300),
    );
    let missing = open_portable_link(
        std::slice::from_ref(&a),
        "acme/src-a/proj-a/TASK-9@d1",
        1_100,
        Some(300),
    );
    assert_eq!(duplicate, Err(PortfolioError::NotFound));
    assert_eq!(duplicate, missing);
}

#[test]
fn portfolio_key_round_trips_and_identity_converts() {
    let identity = TaskIdentity {
        account: "acme".to_string(),
        source_id: "src-b".to_string(),
        task_id: "TASK-7".to_string(),
        incarnation: Some("inc-9".to_string()),
    };
    let key =
        PortfolioKey::from_identity(&identity, Some("proj-b".to_string())).expect("valid key");
    assert_eq!(key.canonical(), "acme/src-b/proj-b/TASK-7@inc-9");
    assert_eq!(PortfolioKey::parse(&key.canonical()), Some(key.clone()));
    assert_eq!(key.deep_link(), "boards://acme/src-b/TASK-7@inc-9");
    assert_eq!(key.task_identity(), identity);
    let bare = PortfolioKey::new("acme", "src-b", None, "TASK-7", None).expect("key");
    assert_eq!(bare.canonical(), "acme/src-b/-/TASK-7");
    assert_eq!(PortfolioKey::parse("acme/src-b/-/TASK-7"), Some(bare));
    assert_eq!(PortfolioKey::parse("acme/src-b/TASK-7"), None);
    assert_eq!(PortfolioKey::new("", "src-b", None, "TASK-7", None), None);
}

fn sim_item(id: &str, status: &str, deps: &[&str]) -> PortfolioTaskInput {
    item(
        "acme",
        "src-a",
        Some("proj-a"),
        id,
        &format!("Title {id}"),
        status,
        deps,
        None,
    )
}

fn sim_view(items: Vec<PortfolioTaskInput>) -> PortfolioView {
    let input = source(
        "acme",
        "src-a",
        Some("proj-a"),
        PortfolioSourceState::Ok,
        items,
    );
    build_portfolio_view(
        std::slice::from_ref(&input),
        &WorkFilter::default(),
        1_100,
        Some(300),
    )
}

fn sim_key(id: &str) -> String {
    format!("acme/src-a/proj-a/{id}")
}

fn four_workers() -> Vec<String> {
    ["agent-1", "agent-2", "agent-3", "agent-4"]
        .iter()
        .map(|worker| worker.to_string())
        .collect()
}

fn simulated<'a>(
    simulation: &'a PortfolioAssignmentSimulation,
    task_id: &str,
) -> &'a SimulatedAssignment {
    simulation
        .assignments
        .iter()
        .find(|assignment| assignment.task_id == task_id)
        .unwrap_or_else(|| panic!("assignment for {task_id} missing: {simulation:?}"))
}

fn unassigned<'a>(
    simulation: &'a PortfolioAssignmentSimulation,
    task_id: &str,
) -> &'a UnassignedTask {
    simulation
        .unassigned
        .iter()
        .find(|task| task.task_id == task_id)
        .unwrap_or_else(|| panic!("unassigned {task_id} missing: {simulation:?}"))
}

#[test]
fn four_agents_never_receive_blocked_tasks_ties_are_explained_and_no_reservation_is_acquired() {
    // Chain A -> B -> C, E joins after A and D, F hangs on a
    // missing dependency, I/J form a cycle, H is completed.
    let view = sim_view(vec![
        sim_item("TASK-A", "To Do", &[]),
        sim_item("TASK-B", "To Do", &["TASK-A"]),
        sim_item("TASK-C", "To Do", &["TASK-B"]),
        sim_item("TASK-D", "To Do", &[]),
        sim_item("TASK-E", "To Do", &["TASK-A", "TASK-D"]),
        sim_item("TASK-F", "To Do", &["TASK-MISSING"]),
        sim_item("TASK-G", "To Do", &["TASK-F"]),
        sim_item("TASK-H", "Done", &[]),
        sim_item("TASK-I", "To Do", &["TASK-J"]),
        sim_item("TASK-J", "To Do", &["TASK-I"]),
    ]);
    let simulation =
        simulate_portfolio_assignment(&view, &four_workers(), &[]).expect("simulation");

    assert_eq!(simulation.reservations_acquired, 0);
    assert_eq!(simulation.rounds, 3);
    // Dependency rounds: roots first, dependents only later.
    assert_eq!(simulated(&simulation, "TASK-A").round, 0);
    assert_eq!(simulated(&simulation, "TASK-D").round, 0);
    assert_eq!(simulated(&simulation, "TASK-B").round, 1);
    assert_eq!(simulated(&simulation, "TASK-E").round, 1);
    assert_eq!(simulated(&simulation, "TASK-C").round, 2);
    // Least-loaded by count, caller order breaking worker ties.
    assert_eq!(simulated(&simulation, "TASK-A").worker, "agent-1");
    assert_eq!(simulated(&simulation, "TASK-D").worker, "agent-2");
    assert_eq!(simulated(&simulation, "TASK-B").worker, "agent-3");
    assert_eq!(simulated(&simulation, "TASK-E").worker, "agent-4");
    assert_eq!(simulated(&simulation, "TASK-C").worker, "agent-1");
    assert_eq!(
        simulation
            .workers
            .iter()
            .map(|worker| worker.assigned_count)
            .collect::<Vec<_>>(),
        vec![2, 1, 1, 1]
    );

    // No assigned task waited on a dependency that was neither
    // completed in the view nor assigned in an earlier round.
    let round_of: std::collections::BTreeMap<&str, usize> = simulation
        .assignments
        .iter()
        .map(|assignment| (assignment.task_key.as_str(), assignment.round))
        .collect();
    for assignment in &simulation.assignments {
        let task_entry = entry(&view, &assignment.task_key);
        for dep in &task_entry.dependencies {
            if dep.state == DEP_RESOLVED_NOT_COMPLETED {
                let target = dep.resolved_key.as_deref().expect("resolved dep");
                assert!(
                    round_of[target] < assignment.round,
                    "{assignment:?} depends on {target} from round {}",
                    round_of[target]
                );
            }
        }
        // Every tie-break is stated and replayable.
        assert!(
            assignment
                .tie_break_keys
                .iter()
                .any(|key| key.starts_with("dependents-impact=")),
            "{assignment:?}"
        );
        assert!(
            assignment
                .tie_break_keys
                .iter()
                .any(|key| key.starts_with("canonical-key=")),
            "{assignment:?}"
        );
        assert!(assignment.explanation.contains("Round"), "{assignment:?}");
        assert!(
            assignment.explanation.contains("least loaded"),
            "{assignment:?}"
        );
    }

    // Blocked, unknown, cyclic and completed tasks are named
    // unassigned, never silently dropped or assigned.
    assert_eq!(unassigned(&simulation, "TASK-F").reason, UNASSIGNED_UNKNOWN);
    assert_eq!(unassigned(&simulation, "TASK-G").reason, UNASSIGNED_UNKNOWN);
    assert_eq!(
        unassigned(&simulation, "TASK-H").reason,
        UNASSIGNED_COMPLETED
    );
    assert_eq!(unassigned(&simulation, "TASK-I").reason, UNASSIGNED_BLOCKED);
    assert_eq!(
        unassigned(&simulation, "TASK-I").blocking_task_keys,
        vec![sim_key("TASK-J")]
    );
    assert_eq!(
        unassigned(&simulation, "TASK-J").blocking_task_keys,
        vec![sim_key("TASK-I")]
    );
    assert!(!simulation.assignments.iter().any(|assignment| matches!(
        assignment.task_id.as_str(),
        "TASK-F" | "TASK-G" | "TASK-H" | "TASK-I" | "TASK-J"
    )));

    // Without duration data, uncertainty is declared; nothing
    // is invented to fill it.
    assert_eq!(simulation.duration_status, DURATION_STATUS_UNKNOWN);
    assert_eq!(
        simulation.absent_data,
        vec![ABSENT_DURATION_DATA.to_string()]
    );
    assert!(simulation.assignments.iter().all(
        |assignment| assignment.duration_uncertain && assignment.known_duration_secs.is_none()
    ));
}

#[test]
fn same_file_warns_with_predicted_and_observed_origins_and_stays_advisory() {
    let view = sim_view(vec![
        sim_item("TASK-1", "To Do", &[]),
        sim_item("TASK-2", "To Do", &[]),
        sim_item("TASK-3", "To Do", &["TASK-1"]),
        sim_item("TASK-4", "To Do", &["TASK-99"]),
    ]);
    let hints = vec![
        TaskFileHint {
            task_key: sim_key("TASK-1"),
            predicted_files: vec!["src/shared.rs".to_string(), "src/only-1.rs".to_string()],
            observed_files: Vec::new(),
            known_duration_secs: None,
        },
        TaskFileHint {
            task_key: sim_key("TASK-2"),
            predicted_files: Vec::new(),
            observed_files: vec!["src/shared.rs".to_string()],
            known_duration_secs: None,
        },
        TaskFileHint {
            task_key: sim_key("TASK-3"),
            predicted_files: vec!["src/shared.rs".to_string()],
            observed_files: vec!["src/shared.rs".to_string()],
            known_duration_secs: None,
        },
        // Unassigned (unknown dependency): its claim on the
        // same file must not enter the assigned collision.
        TaskFileHint {
            task_key: sim_key("TASK-4"),
            predicted_files: vec!["src/shared.rs".to_string()],
            observed_files: Vec::new(),
            known_duration_secs: None,
        },
    ];
    let simulation =
        simulate_portfolio_assignment(&view, &four_workers(), &hints).expect("simulation");

    assert_eq!(simulation.file_collisions.len(), 1, "{simulation:?}");
    let warning = &simulation.file_collisions[0];
    assert_eq!(warning.file, "src/shared.rs");
    assert!(warning.advisory_only);
    assert_eq!(warning.authority_effect, "none");
    assert!(warning.explanation.contains("neither grants nor denies"));
    let origins_of = |task_id: &str| {
        warning
            .tasks
            .iter()
            .find(|task| task.task_key == sim_key(task_id))
            .unwrap_or_else(|| panic!("{task_id} missing from {warning:?}"))
            .origins
            .clone()
    };
    assert_eq!(
        origins_of("TASK-1"),
        vec![FILE_ORIGIN_PREDICTED.to_string()]
    );
    assert_eq!(origins_of("TASK-2"), vec![FILE_ORIGIN_OBSERVED.to_string()]);
    assert_eq!(
        origins_of("TASK-3"),
        vec![
            FILE_ORIGIN_OBSERVED.to_string(),
            FILE_ORIGIN_PREDICTED.to_string()
        ]
    );
    assert!(!warning
        .tasks
        .iter()
        .any(|task| task.task_key == sim_key("TASK-4")));
    assert_eq!(unassigned(&simulation, "TASK-4").reason, UNASSIGNED_UNKNOWN);
}

#[test]
fn known_durations_are_echoed_and_missing_ones_stay_uncertain_not_invented() {
    let view = sim_view(vec![
        sim_item("TASK-1", "To Do", &[]),
        sim_item("TASK-2", "To Do", &[]),
    ]);
    let hint = |id: &str, duration: Option<u64>| TaskFileHint {
        task_key: sim_key(id),
        predicted_files: Vec::new(),
        observed_files: Vec::new(),
        known_duration_secs: duration,
    };

    let all_known = simulate_portfolio_assignment(
        &view,
        &four_workers(),
        &[hint("TASK-1", Some(120)), hint("TASK-2", Some(45))],
    )
    .expect("simulation");
    assert_eq!(all_known.duration_status, DURATION_STATUS_KNOWN);
    assert!(all_known.absent_data.is_empty());
    assert_eq!(
        simulated(&all_known, "TASK-1").known_duration_secs,
        Some(120)
    );
    assert_eq!(
        simulated(&all_known, "TASK-2").known_duration_secs,
        Some(45)
    );
    assert!(all_known
        .assignments
        .iter()
        .all(|assignment| !assignment.duration_uncertain));

    let mixed = simulate_portfolio_assignment(
        &view,
        &four_workers(),
        &[hint("TASK-1", Some(120)), hint("TASK-2", None)],
    )
    .expect("simulation");
    assert_eq!(mixed.duration_status, DURATION_STATUS_UNKNOWN);
    assert_eq!(mixed.absent_data, vec![ABSENT_DURATION_DATA.to_string()]);
    assert_eq!(simulated(&mixed, "TASK-1").known_duration_secs, Some(120));
    assert!(!simulated(&mixed, "TASK-1").duration_uncertain);
    assert_eq!(simulated(&mixed, "TASK-2").known_duration_secs, None);
    assert!(simulated(&mixed, "TASK-2").duration_uncertain);
}

#[test]
fn simulation_rejects_malformed_input_with_typed_errors_not_panics() {
    let view = sim_view(vec![sim_item("TASK-1", "To Do", &[])]);
    let workers = four_workers();
    let hint = |task_key: &str, files: &[&str], duration: Option<u64>| TaskFileHint {
        task_key: task_key.to_string(),
        predicted_files: files.iter().map(|file| file.to_string()).collect(),
        observed_files: Vec::new(),
        known_duration_secs: duration,
    };

    assert_eq!(
        simulate_portfolio_assignment(&view, &[], &[]),
        Err(AssignmentSimulationError::EmptyWorkers)
    );
    assert_eq!(
        simulate_portfolio_assignment(&view, &["agent-1".to_string(), "agent-1".to_string()], &[]),
        Err(AssignmentSimulationError::DuplicateWorker(
            "agent-1".to_string()
        ))
    );
    assert_eq!(
        simulate_portfolio_assignment(&view, &["bad worker".to_string()], &[]),
        Err(AssignmentSimulationError::InvalidWorker(
            "bad worker".to_string()
        ))
    );
    assert_eq!(
        simulate_portfolio_assignment(&view, &workers, &[hint("acme/src-x/-/TASK-9", &[], None)]),
        Err(AssignmentSimulationError::UnknownTask(
            "acme/src-x/-/TASK-9".to_string()
        ))
    );
    assert_eq!(
        simulate_portfolio_assignment(&view, &workers, &[hint(&sim_key("TASK-1"), &[" "], None)]),
        Err(AssignmentSimulationError::InvalidFile(" ".to_string()))
    );
    assert_eq!(
        simulate_portfolio_assignment(&view, &workers, &[hint(&sim_key("TASK-1"), &[], Some(0))]),
        Err(AssignmentSimulationError::InvalidDuration(sim_key(
            "TASK-1"
        )))
    );
    assert_eq!(
        simulate_portfolio_assignment(
            &view,
            &workers,
            &[
                hint(&sim_key("TASK-1"), &[], Some(10)),
                hint(&sim_key("TASK-1"), &[], Some(20)),
            ],
        ),
        Err(AssignmentSimulationError::ConflictingDuration(sim_key(
            "TASK-1"
        )))
    );
}

#[test]
fn cross_project_blocking_and_tie_breaks_are_deterministic_and_replayable() {
    // AC1 characterization (HDB-156): a shared blocker in
    // src-b blocks a chain in src-a through a portable link,
    // an unknown dependency is never assignable, and the
    // simulation ranking (dependents-impact, listed unlocks,
    // canonical key) plus least-loaded worker selection
    // (caller order breaking ties) reproduce exactly when
    // the view and the simulation are rebuilt.
    let a = source(
        "acme",
        "src-a",
        Some("proj-a"),
        PortfolioSourceState::Ok,
        vec![
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-1",
                "Needs shared",
                "To Do",
                &["boards://acme/src-b/TASK-5@s1"],
                None,
            ),
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-2",
                "Needs one",
                "To Do",
                &["TASK-1"],
                None,
            ),
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-3",
                "Free",
                "To Do",
                &[],
                None,
            ),
            item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-4",
                "Missing dep",
                "To Do",
                &["TASK-MISSING"],
                None,
            ),
        ],
    );
    let b = source(
        "acme",
        "src-b",
        Some("proj-b"),
        PortfolioSourceState::Ok,
        vec![
            item(
                "acme",
                "src-b",
                Some("proj-b"),
                "TASK-5",
                "Shared",
                "To Do",
                &[],
                Some("s1"),
            ),
            item(
                "acme",
                "src-b",
                Some("proj-b"),
                "TASK-6",
                "Done shared",
                "Done",
                &[],
                None,
            ),
        ],
    );
    let sources = vec![a, b];
    let view = build_portfolio_view(&sources, &WorkFilter::default(), 1_100, Some(300));
    assert_eq!(
        view,
        build_portfolio_view(&sources, &WorkFilter::default(), 1_100, Some(300)),
        "rebuilt view must be identical: {view:?}"
    );
    let shared_key = "acme/src-b/proj-b/TASK-5@s1";
    let needs_shared = entry(&view, "acme/src-a/proj-a/TASK-1");
    assert_eq!(
        needs_shared.dependencies[0].resolved_key.as_deref(),
        Some(shared_key)
    );
    assert_eq!(
        needs_shared.dependencies[0].state,
        DEP_RESOLVED_NOT_COMPLETED
    );
    assert_eq!(needs_shared.state, ENTRY_BLOCKED);
    assert_eq!(
        needs_shared.transitive_blocker_keys,
        vec![shared_key.to_string()]
    );
    let needs_one = entry(&view, "acme/src-a/proj-a/TASK-2");
    assert_eq!(
        needs_one.transitive_blocker_keys,
        vec![
            "acme/src-a/proj-a/TASK-1".to_string(),
            shared_key.to_string()
        ]
    );
    let missing = entry(&view, "acme/src-a/proj-a/TASK-4");
    assert_eq!(missing.state, ENTRY_UNKNOWN);
    assert_eq!(missing.dependencies[0].state, DEP_NOT_IN_SLICE);
    assert_eq!(view.unique_blocker_count, 2, "{view:?}");
    assert_eq!(
        view.unlockable,
        vec![
            PortfolioUnlock {
                blocker_key: "acme/src-a/proj-a/TASK-1".to_string(),
                dependent_key: "acme/src-a/proj-a/TASK-2".to_string(),
            },
            PortfolioUnlock {
                blocker_key: shared_key.to_string(),
                dependent_key: "acme/src-a/proj-a/TASK-1".to_string(),
            },
        ],
        "{view:?}"
    );

    // Caller order is agent-2 before agent-1 on purpose: the
    // least-loaded tie must follow caller order, never the
    // alphabetical order of the worker identifiers.
    let workers = vec!["agent-2".to_string(), "agent-1".to_string()];
    let simulation = simulate_portfolio_assignment(&view, &workers, &[]).expect("simulation");
    assert_eq!(
        simulation,
        simulate_portfolio_assignment(&view, &workers, &[]).expect("rerun simulation")
    );
    assert_eq!(simulation.rounds, 3, "{simulation:?}");
    assert_eq!(simulation.reservations_acquired, 0);
    let placements: Vec<(&str, &str, usize, usize)> = simulation
        .assignments
        .iter()
        .map(|assignment| {
            (
                assignment.task_id.as_str(),
                assignment.worker.as_str(),
                assignment.round,
                assignment.rank_in_round,
            )
        })
        .collect();
    assert_eq!(
        placements,
        vec![
            ("TASK-5", "agent-2", 0, 0),
            ("TASK-3", "agent-1", 0, 1),
            ("TASK-1", "agent-2", 1, 0),
            ("TASK-2", "agent-1", 2, 0),
        ],
        "{simulation:?}"
    );
    assert_eq!(
        simulated(&simulation, "TASK-5").tie_break_keys,
        vec![
            "dependents-impact=2".to_string(),
            "listed-unlocks=1".to_string(),
            format!("canonical-key={shared_key}"),
            "worker=agent-2".to_string(),
            "worker-assigned-before=0".to_string(),
        ]
    );
    assert_eq!(
        simulation
            .workers
            .iter()
            .map(|worker| (worker.worker.as_str(), worker.assigned_count))
            .collect::<Vec<_>>(),
        vec![("agent-2", 2), ("agent-1", 2)]
    );
    assert_eq!(unassigned(&simulation, "TASK-4").reason, UNASSIGNED_UNKNOWN);
    assert!(unassigned(&simulation, "TASK-4")
        .blocking_task_keys
        .is_empty());
    assert_eq!(
        unassigned(&simulation, "TASK-6").reason,
        UNASSIGNED_COMPLETED
    );
    assert!(!simulation
        .assignments
        .iter()
        .any(|assignment| matches!(assignment.task_id.as_str(), "TASK-4" | "TASK-6")));
}
