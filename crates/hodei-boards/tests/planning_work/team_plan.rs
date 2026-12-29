//! HDB-247 (UXLAB-S07): separated milestone selection and
//! team/iteration batch planning with preview, hierarchy reuse,
//! stale-revision conflict isolation, parity with `plan backlog`
//! and `plan iteration` after reopen, and subtask preservation on
//! milestone archive.
use super::*;

use hodei_boards::work_experience::{
    apply_team_plan_local, hierarchy_local, planning_view_local, preview_team_plan_local,
    MilestoneChange, TeamPlanRequest,
};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::milestones::{add_milestone, archive_milestone, list_archived_milestones};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::WorkFilter;

fn task_with_milestone_and_planning(
    id: &str,
    title: &str,
    status: &str,
    milestone: &str,
    parent: Option<&str>,
    iteration: &str,
) -> String {
    let parent_line = parent
        .map(|parent_id| format!("parent_task_id: {parent_id}\n"))
        .unwrap_or_default();
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: {status}\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nmilestone: {milestone}\n{parent_line}hodei:\n  schemaVersion: 1\n  planning:\n    iteration: '{iteration}'\n---\n\n## Description\n\nBody of {id}.\n"
    )
}

#[test]
fn cycle_change_keeps_omitted_milestone_and_matches_views_after_reopen() {
    let root = unique_project("s07-keep-milestone", CONFIG_EN);
    write_task(
        &root,
        "task-1 - Parent.md",
        &task_with_milestone_and_planning("TASK-1", "Parent", "To Do", "m-0", None, "2026-11"),
    );
    write_task(
        &root,
        "task-2 - Child.md",
        &task_with_milestone_and_planning(
            "TASK-2",
            "Child",
            "To Do",
            "m-0",
            Some("TASK-1"),
            "2026-11",
        ),
    );
    write_task(
        &root,
        "task-3 - Other milestone.md",
        &task_with_milestone_and_planning(
            "TASK-3",
            "Other milestone",
            "To Do",
            "m-1",
            None,
            "2026-11",
        ),
    );

    let before = snapshot(&root);
    let project = ProjectContext::open(&root).expect("open project");
    // Milestone omitted -> defaults to MilestoneChange::Keep.
    let request = TeamPlanRequest {
        requested_ids: vec!["TASK-1".to_string(), "TASK-2".to_string()],
        target_iteration: "2027-01".to_string(),
        team: Some("platform".to_string()),
        milestone: MilestoneChange::default(),
        expected_revisions: BTreeMap::new(),
    };

    let preview = preview_team_plan_local(&project, &request).expect("preview");
    assert!(preview.preview_only);
    assert_eq!(preview.milestone_change, MilestoneChange::Keep);
    assert_eq!(snapshot(&root), before, "preview must write nothing");

    let by_id: BTreeMap<_, _> = preview
        .entries
        .iter()
        .map(|entry| (entry.task_id.as_str(), entry))
        .collect();
    assert_eq!(by_id["TASK-1"].action, "apply");
    assert_eq!(by_id["TASK-1"].from_milestone.as_deref(), Some("m-0"));
    assert_eq!(by_id["TASK-1"].to_milestone.as_deref(), Some("m-0"));
    assert!(by_id["TASK-1"].milestone_preserved);
    assert_eq!(by_id["TASK-1"].children_task_ids, vec!["TASK-2".to_string()]);
    assert_eq!(by_id["TASK-2"].parent_task_id.as_deref(), Some("TASK-1"));
    assert!(by_id["TASK-2"].milestone_preserved);

    let applied = apply_team_plan_local(&project, &request).expect("apply");
    assert!(!applied.preview_only);
    for entry in &applied.entries {
        assert_eq!(entry.action, "applied");
        assert_eq!(entry.to_milestone.as_deref(), Some("m-0"));
        assert!(entry.milestone_preserved);
        assert_eq!(entry.to_team.as_deref(), Some("platform"));
    }

    // Re-running is idempotent and writes nothing.
    let after_apply = snapshot(&root);
    let retried = apply_team_plan_local(&project, &request).expect("retry");
    for entry in &retried.entries {
        assert_eq!(entry.action, "unchanged");
    }
    assert_eq!(snapshot(&root), after_apply, "retry must write nothing");

    // Reopen project and confirm parity with `plan backlog` and `plan iteration`.
    let reopened = ProjectContext::open(&root).expect("reopen project");
    let backlog_view = planning_view_local(&reopened, None, &WorkFilter::default()).expect("backlog");
    let iter_view =
        planning_view_local(&reopened, Some("2027-01"), &WorkFilter::default()).expect("iteration");

    let iter_group_ids: Vec<String> = backlog_view
        .groups
        .iter()
        .find(|group| group.key == "2027-01")
        .expect("2027-01 group in backlog")
        .items
        .iter()
        .map(|item| item.task_id.clone())
        .collect();
    assert_eq!(iter_group_ids, vec!["TASK-1", "TASK-2"]);

    let iter_view_ids: Vec<String> = iter_view
        .groups
        .iter()
        .flat_map(|group| group.items.iter().map(|item| item.task_id.clone()))
        .collect();
    assert_eq!(iter_view_ids, vec!["TASK-1", "TASK-2"]);

    // Verify CLI `plan backlog` and `plan iteration` JSON match too.
    let cli_backlog = run_json(&root, &["plan", "backlog", "--json"]);
    let cli_backlog_ids = item_ids(&groups_by_key(&cli_backlog)["2027-01"]);
    assert_eq!(cli_backlog_ids, vec!["TASK-1", "TASK-2"]);

    let cli_iter = run_json(&root, &["plan", "iteration", "2027-01", "--json"]);
    let cli_iter_ids = item_ids(&groups_by_key(&cli_iter)["To Do"]);
    assert_eq!(cli_iter_ids, vec!["TASK-1", "TASK-2"]);

    // Confirm milestone files/lines were untouched on all tasks.
    let task1 = fs::read_to_string(root.join("backlog/tasks/task-1 - Parent.md")).expect("task-1");
    let task2 = fs::read_to_string(root.join("backlog/tasks/task-2 - Child.md")).expect("task-2");
    assert!(task1.contains("milestone: m-0"), "{task1}");
    assert!(task2.contains("milestone: m-0"), "{task2}");

    // Separate milestone reassignment and clear work without touching iteration.
    let reassign = TeamPlanRequest {
        requested_ids: vec!["TASK-3".to_string()],
        target_iteration: "2026-11".to_string(),
        team: None,
        milestone: MilestoneChange::Assign("m-2".to_string()),
        expected_revisions: BTreeMap::new(),
    };
    let reassigned = apply_team_plan_local(&reopened, &reassign).expect("reassign milestone");
    assert_eq!(reassigned.entries[0].action, "applied");
    assert_eq!(reassigned.entries[0].from_milestone.as_deref(), Some("m-1"));
    assert_eq!(reassigned.entries[0].to_milestone.as_deref(), Some("m-2"));
    assert!(!reassigned.entries[0].milestone_preserved);

    let clear = TeamPlanRequest {
        requested_ids: vec!["TASK-3".to_string()],
        target_iteration: "2026-11".to_string(),
        team: None,
        milestone: MilestoneChange::Clear,
        expected_revisions: BTreeMap::new(),
    };
    let cleared = apply_team_plan_local(&reopened, &clear).expect("clear milestone");
    assert_eq!(cleared.entries[0].action, "applied");
    assert_eq!(cleared.entries[0].from_milestone.as_deref(), Some("m-2"));
    assert_eq!(cleared.entries[0].to_milestone, None);
    let task3 =
        fs::read_to_string(root.join("backlog/tasks/task-3 - Other milestone.md")).expect("task-3");
    assert!(!task3.contains("milestone:"), "{task3}");
    assert!(task3.contains("iteration: '2026-11'"), "{task3}");
}

#[test]
fn stale_revision_leaves_task_intact_and_explains_conflict() {
    let root = unique_project("s07-stale-rev", CONFIG_EN);
    let p1 = write_task(
        &root,
        "task-1 - Fresh.md",
        &task_with_milestone_and_planning("TASK-1", "Fresh", "To Do", "m-0", None, "2026-11"),
    );
    let p2 = write_task(
        &root,
        "task-2 - Stale.md",
        &task_with_milestone_and_planning("TASK-2", "Stale", "To Do", "m-0", None, "2026-11"),
    );
    let fresh_rev = sha256_hex(&fs::read(&p1).expect("read task-1"));
    let stale_rev = sha256_hex(&fs::read(&p2).expect("read task-2"));

    // Simulate a concurrent edit on TASK-2 after the preview snapshot was taken.
    let updated = fs::read_to_string(&p2)
        .expect("read task-2")
        .replace("Body of TASK-2.", "Body of TASK-2 updated externally.");
    fs::write(&p2, &updated).expect("write concurrent edit");
    let task2_bytes_before = fs::read(&p2).expect("task-2 before apply");

    let project = ProjectContext::open(&root).expect("open project");
    let mut expected_revisions = BTreeMap::new();
    expected_revisions.insert("TASK-1".to_string(), fresh_rev);
    expected_revisions.insert("TASK-2".to_string(), stale_rev);

    let request = TeamPlanRequest {
        requested_ids: vec!["TASK-1".to_string(), "TASK-2".to_string()],
        target_iteration: "2027-02".to_string(),
        team: Some("core".to_string()),
        milestone: MilestoneChange::Assign("m-9".to_string()),
        expected_revisions,
    };

    let preview = preview_team_plan_local(&project, &request).expect("preview");
    let p_by_id: BTreeMap<_, _> = preview
        .entries
        .iter()
        .map(|entry| (entry.task_id.as_str(), entry))
        .collect();
    assert_eq!(p_by_id["TASK-1"].action, "apply");
    assert_eq!(p_by_id["TASK-2"].action, "conflict");
    let reason = p_by_id["TASK-2"].reason.as_deref().expect("conflict reason");
    assert!(
        reason.contains("TASK_CHANGED") && reason.contains("does not match"),
        "unexpected conflict reason: {reason}"
    );

    let applied = apply_team_plan_local(&project, &request).expect("apply");
    let a_by_id: BTreeMap<_, _> = applied
        .entries
        .iter()
        .map(|entry| (entry.task_id.as_str(), entry))
        .collect();
    assert_eq!(a_by_id["TASK-1"].action, "applied");
    assert_eq!(a_by_id["TASK-2"].action, "conflict");
    assert_eq!(
        fs::read(&p2).expect("task-2 after apply"),
        task2_bytes_before,
        "stale task must remain byte-for-byte intact"
    );
    let task1_after = fs::read_to_string(&p1).expect("task-1 after apply");
    assert!(task1_after.contains("milestone: m-9"), "{task1_after}");
    assert!(task1_after.contains("iteration: '2027-02'"), "{task1_after}");
    assert!(task1_after.contains("team: 'core'"), "{task1_after}");
}

#[test]
fn archiving_milestone_preserves_parent_and_subtasks() {
    let root = unique_project("s07-archive-subtasks", CONFIG_EN);
    let project = ProjectContext::open(&root).expect("open project");
    let added = add_milestone(&project, "Release 1", Some("First release"), None)
        .expect("add milestone");
    let milestone_id = added.id.clone();

    let p_parent = write_task(
        &root,
        "task-1 - Parent.md",
        &task_with_milestone_and_planning(
            "TASK-1",
            "Parent",
            "To Do",
            &milestone_id,
            None,
            "2027-01",
        ),
    );
    let p_child = write_task(
        &root,
        "task-2 - Subtask.md",
        &task_with_milestone_and_planning(
            "TASK-2",
            "Subtask",
            "To Do",
            &milestone_id,
            Some("TASK-1"),
            "2027-01",
        ),
    );
    let parent_before = fs::read(&p_parent).expect("parent before");
    let child_before = fs::read(&p_child).expect("child before");

    archive_milestone(&project, &milestone_id).expect("archive milestone");
    let archived = list_archived_milestones(&project);
    assert!(
        archived.iter().any(|item| item.id == milestone_id),
        "archived milestone must appear in archive list"
    );

    assert_eq!(fs::read(&p_parent).expect("parent after"), parent_before);
    assert_eq!(fs::read(&p_child).expect("child after"), child_before);

    let reopened = ProjectContext::open(&root).expect("reopen project");
    let hierarchy = hierarchy_local(&reopened, "TASK-1").expect("hierarchy");
    assert_eq!(hierarchy.children_task_ids, vec!["TASK-2".to_string()]);
    assert_eq!(hierarchy.descendants, vec!["TASK-2".to_string()]);

    let backlog = planning_view_local(&reopened, None, &WorkFilter::default()).expect("backlog");
    let ids: Vec<String> = backlog
        .groups
        .iter()
        .flat_map(|group| group.items.iter().map(|item| item.task_id.clone()))
        .collect();
    assert!(ids.contains(&"TASK-1".to_string()), "{ids:?}");
    assert!(ids.contains(&"TASK-2".to_string()), "{ids:?}");
}
