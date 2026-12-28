//! Characterization of the planning grouping and bulk preview
//! through the public API only (HDB-184): selecting a partial
//! subset (a team filter over the authorized scope slice, and a
//! partial list of requested ids for the bulk preview) and
//! ordering the result by the configured status priority must
//! produce exactly the same plan before and after `planning.rs`
//! is split into the private `groups`, `iteration` and
//! `bulk_preview` submodules. Rebuilding with the corpus hands
//! reversed must stay identical: group order follows the
//! configured priority, never discovery or alphabetical order,
//! and items break ties by task identifier.

use hodei_boards_core::experience::{
    ExperienceScope, WorkFilter, WorkTaskInput, PLANNING_STATE_ABSENT, PLANNING_STATE_KNOWN,
    PLANNING_STATE_UNKNOWN_VERSION,
};
use hodei_boards_core::planning::{
    build_planning_view, preview_bulk_iteration_change, PlanningError, PlanningGroup, PlanningView,
};

fn scope(account: &str, source: &str) -> ExperienceScope {
    ExperienceScope::new(account, None, source).expect("scope")
}

fn task(id: &str, status: &str, scope: &ExperienceScope) -> WorkTaskInput {
    WorkTaskInput {
        id: id.to_string(),
        title: format!("Title {id}"),
        status: status.to_string(),
        assignees: Vec::new(),
        labels: Vec::new(),
        milestone: None,
        scope: scope.clone(),
        team: None,
        work_type: None,
        iteration: None,
        planning_state: PLANNING_STATE_ABSENT.to_string(),
        parent_task_id: None,
        dependencies: Vec::new(),
    }
}

fn planned(task: &mut WorkTaskInput, iteration: &str, team: &str) {
    task.iteration = Some(iteration.to_string());
    task.team = Some(team.to_string());
    task.planning_state = PLANNING_STATE_KNOWN.to_string();
}

/// Corpus in a deliberate discovery order (In Progress, Done,
/// To Do) that differs from the configured priority below, so
/// only the priority -- never discovery order -- can explain
/// the asserted group order.
fn corpus(mine: &ExperienceScope, foreign: &ExperienceScope) -> Vec<WorkTaskInput> {
    let mut in_progress = task("TASK-3", "In Progress", mine);
    planned(&mut in_progress, "2026-12", "Core");
    let mut done = task("TASK-2", "Done", mine);
    planned(&mut done, "2026-12", "Core");
    let mut todo = task("TASK-1", "To Do", mine);
    planned(&mut todo, "2026-12", "Core");
    let mut custom = task("TASK-6", "Custom State", mine);
    planned(&mut custom, "2026-12", "Core");
    let mut november = task("TASK-5", "To Do", mine);
    planned(&mut november, "2026-11", "Core");
    let mut edge = task("TASK-4", "To Do", mine);
    planned(&mut edge, "2026-12", "Edge");
    let unassigned = task("TASK-8", "To Do", mine);
    let mut unknown = task("TASK-9", "To Do", mine);
    unknown.planning_state = PLANNING_STATE_UNKNOWN_VERSION.to_string();
    let mut alien = task("TASK-7", "To Do", foreign);
    planned(&mut alien, "2026-12", "Core");
    vec![
        in_progress,
        done,
        todo,
        custom,
        november,
        edge,
        unassigned,
        unknown,
        alien,
    ]
}

/// Configured priority: neither alphabetical (Done, In
/// Progress, To Do) nor the corpus discovery order above.
fn priority_statuses() -> Vec<String> {
    vec![
        "To Do".to_string(),
        "Done".to_string(),
        "In Progress".to_string(),
    ]
}

fn group_keys(view: &PlanningView) -> Vec<&str> {
    view.groups.iter().map(|group| group.key.as_str()).collect()
}

fn item_ids(group: &PlanningGroup) -> Vec<&str> {
    group
        .items
        .iter()
        .map(|item| item.task_id.as_str())
        .collect()
}

#[test]
fn partial_team_selection_groups_iteration_by_configured_priority() {
    let mine = scope("acme", "src-a");
    let foreign = scope("acme", "src-b");
    let corpus = corpus(&mine, &foreign);
    // Partial subset: only Core tasks of my scope may appear.
    // TASK-4 (Edge), TASK-5 (other iteration), TASK-7 (foreign
    // scope) and the teamless TASK-8/TASK-9 are all excluded.
    let core_only = WorkFilter {
        team: Some("core".to_string()),
        ..WorkFilter::default()
    };
    let view = build_planning_view(
        &corpus,
        &mine,
        &priority_statuses(),
        Some("Done"),
        Some("2026-12"),
        &core_only,
    )
    .expect("iteration view over the Core subset");
    assert_eq!(view.mode, "iteration");
    assert_eq!(view.iteration.as_deref(), Some("2026-12"));
    assert_eq!(
        view.configured_statuses,
        vec![
            "To Do".to_string(),
            "Done".to_string(),
            "In Progress".to_string()
        ],
        "configured statuses keep configuration order (the priority)"
    );
    assert_eq!(
        group_keys(&view),
        vec!["To Do", "Done", "In Progress", "Custom State"],
        "groups follow the configured priority, then unconfigured statuses"
    );
    let classes: Vec<&str> = view
        .groups
        .iter()
        .map(|group| group.class.as_str())
        .collect();
    assert_eq!(
        classes,
        vec!["pending", "completed", "pending", "unconfigured"]
    );
    assert_eq!(item_ids(&view.groups[0]), vec!["TASK-1"]);
    assert_eq!(item_ids(&view.groups[1]), vec!["TASK-2"]);
    assert_eq!(item_ids(&view.groups[2]), vec!["TASK-3"]);
    assert_eq!(item_ids(&view.groups[3]), vec!["TASK-6"]);
    assert_eq!(view.total_items, 4);

    // Rebuilt identically: same call again, and the same subset
    // selected from the corpus handed over in reverse order.
    let again = build_planning_view(
        &corpus,
        &mine,
        &priority_statuses(),
        Some("Done"),
        Some("2026-12"),
        &core_only,
    )
    .expect("iteration view rebuilt");
    assert_eq!(again, view);
    let mut reversed = corpus.clone();
    reversed.reverse();
    let from_reversed = build_planning_view(
        &reversed,
        &mine,
        &priority_statuses(),
        Some("Done"),
        Some("2026-12"),
        &core_only,
    )
    .expect("iteration view from reversed corpus");
    assert_eq!(
        from_reversed, view,
        "discovery order must not break the configured priority or the id tie-break"
    );
}

#[test]
fn backlog_groups_partial_corpus_by_iteration_then_declared_buckets() {
    let mine = scope("acme", "src-a");
    let foreign = scope("acme", "src-b");
    let corpus = corpus(&mine, &foreign);
    let view = build_planning_view(
        &corpus,
        &mine,
        &priority_statuses(),
        Some("Done"),
        None,
        &WorkFilter::default(),
    )
    .expect("backlog view");
    assert_eq!(view.mode, "backlog");
    assert_eq!(view.iteration, None);
    assert_eq!(
        group_keys(&view),
        vec![
            "2026-11",
            "2026-12",
            "unassigned",
            "planning-not-interpreted"
        ]
    );
    assert_eq!(item_ids(&view.groups[0]), vec!["TASK-5"]);
    assert_eq!(
        item_ids(&view.groups[1]),
        vec!["TASK-1", "TASK-2", "TASK-3", "TASK-4", "TASK-6"],
        "items inside a group break ties by task identifier; the foreign TASK-7 never appears"
    );
    assert_eq!(view.groups[1].class, "mixed");
    assert_eq!(item_ids(&view.groups[2]), vec!["TASK-8"]);
    assert_eq!(item_ids(&view.groups[3]), vec!["TASK-9"]);
    assert_eq!(view.total_items, 8);

    let mut reversed = corpus.clone();
    reversed.reverse();
    let from_reversed = build_planning_view(
        &reversed,
        &mine,
        &priority_statuses(),
        Some("Done"),
        None,
        &WorkFilter::default(),
    )
    .expect("backlog view from reversed corpus");
    assert_eq!(from_reversed, view);
}

#[test]
fn bulk_preview_of_partial_request_is_sorted_and_repeatable() {
    let mine = scope("acme", "src-a");
    let foreign = scope("acme", "src-b");
    let corpus = corpus(&mine, &foreign);
    // Partial subset, requested out of order, with a duplicate,
    // blanks, odd casing/spacing and one absent id: only these
    // five canonical outcomes may appear, sorted by task id.
    let requested: Vec<String> = [
        " TASK-3 ", "task-1", "TASK-2", "TASK-3", "", "TASK-9", "TASK-99",
    ]
    .iter()
    .map(|value| value.to_string())
    .collect();
    let preview =
        preview_bulk_iteration_change(&corpus, &mine, &requested, "2027-01", Some("Done"))
            .expect("bulk preview");
    assert_eq!(preview.target_iteration, "2027-01");
    let ids: Vec<&str> = preview
        .entries
        .iter()
        .map(|entry| entry.task_id.as_str())
        .collect();
    assert_eq!(ids, vec!["TASK-1", "TASK-2", "TASK-3", "TASK-9", "TASK-99"]);
    let actions: Vec<&str> = preview
        .entries
        .iter()
        .map(|entry| entry.action.as_str())
        .collect();
    assert_eq!(
        actions,
        vec!["apply", "conflict", "apply", "conflict", "conflict"]
    );
    assert_eq!(
        preview.entries[0].from_iteration.as_deref(),
        Some("2026-12")
    );
    assert_eq!(preview.entries[0].reason, None);
    assert_eq!(
        preview.entries[1].reason.as_deref(),
        Some("task is completed (status 'Done'); a bulk iteration change leaves completed work unchanged")
    );
    assert_eq!(
        preview.entries[3].reason.as_deref(),
        Some(
            "portable extension is not interpreted (planningState=unknown-version); left unchanged"
        )
    );
    assert_eq!(
        preview.entries[4].reason.as_deref(),
        Some("not in the authorized slice for this scope; left unchanged")
    );
    assert_eq!(preview.entries[4].from_iteration, None);

    // Repeatable: requesting the same subset in reverse order
    // over the reversed corpus yields the identical preview.
    let mut reversed_requested = requested.clone();
    reversed_requested.reverse();
    let mut reversed_corpus = corpus.clone();
    reversed_corpus.reverse();
    let again = preview_bulk_iteration_change(
        &reversed_corpus,
        &mine,
        &reversed_requested,
        "2027-01",
        Some("Done"),
    )
    .expect("bulk preview rebuilt");
    assert_eq!(again, preview);
}

#[test]
fn cycle_in_selected_subset_fails_and_empty_target_is_invalid() {
    let mine = scope("acme", "src-a");
    let mut first = task("TASK-1", "To Do", &mine);
    first.parent_task_id = Some("TASK-2".to_string());
    planned(&mut first, "2026-12", "Core");
    let mut second = task("TASK-2", "To Do", &mine);
    second.parent_task_id = Some("TASK-1".to_string());
    planned(&mut second, "2026-12", "Core");
    let corpus = vec![first, second];
    let error = build_planning_view(
        &corpus,
        &mine,
        &priority_statuses(),
        Some("Done"),
        Some("2026-12"),
        &WorkFilter::default(),
    )
    .expect_err("cyclic selected subset must fail");
    assert_eq!(
        error,
        PlanningError::Cycle {
            kind: "parent",
            path: vec![
                "TASK-1".to_string(),
                "TASK-2".to_string(),
                "TASK-1".to_string()
            ],
        }
    );
    // Selecting nobody (a filter matching nothing) selects no
    // cycle either: the configured groups show up empty.
    let nobody = WorkFilter {
        team: Some("nobody".to_string()),
        ..WorkFilter::default()
    };
    let empty = build_planning_view(
        &corpus,
        &mine,
        &priority_statuses(),
        Some("Done"),
        Some("2026-12"),
        &nobody,
    )
    .expect("empty selection view");
    assert_eq!(empty.total_items, 0);
    assert_eq!(group_keys(&empty), vec!["To Do", "Done", "In Progress"]);

    let requested = vec!["TASK-1".to_string()];
    let error = preview_bulk_iteration_change(&corpus, &mine, &requested, "  ", Some("Done"))
        .expect_err("empty target must fail");
    assert!(
        matches!(error, PlanningError::Invalid(_)),
        "empty target is malformed input, got {error:?}"
    );
    assert!(error.to_string().contains("planning.iteration"), "{error}");
}
