//! Work-experience tests (HDB-167): the original `experience`
//! suite, moved verbatim preserving names and bodies.

use super::*;
use crate::{PRINCIPAL_LOCAL, PRINCIPAL_SERVICE_ACCOUNT, PROVIDER_COMPATIBLE_FILE};

fn scope(account: &str, project: Option<&str>, source: &str) -> ExperienceScope {
    ExperienceScope::new(account, project.map(str::to_string), source).expect("scope")
}

fn task(id: &str, assignees: &[&str], scope: &ExperienceScope) -> WorkTaskInput {
    WorkTaskInput {
        id: id.to_string(),
        title: format!("Title {id}"),
        status: "To Do".to_string(),
        assignees: assignees.iter().map(|value| value.to_string()).collect(),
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

fn claim(task_id: &str, holder: &str, kind: &str, status: &str, expires: i64) -> ClaimRecord {
    ClaimRecord {
        scope: task_id.to_string(),
        provider: PROVIDER_COMPATIBLE_FILE.to_string(),
        status: status.to_string(),
        holder_subject: Some(holder.to_string()),
        holder_kind: Some(kind.to_string()),
        holder_account: None,
        generation: 3,
        lease_expires_at_unix: expires,
        observed_revision: None,
        quarantined: false,
        unresolved_operations: 0,
        session_id: None,
    }
}

#[test]
fn my_work_distinguishes_assignee_claim_holder_and_agent_execution() {
    let here = scope("local", Some("proj-a"), "src-a");
    let tasks = vec![
        task("TASK-1", &["alice"], &here),
        task("TASK-2", &["bob"], &here),
        task("TASK-3", &["bob"], &here),
        task("TASK-4", &["carol"], &here),
    ];
    let mut claims = BTreeMap::new();
    claims.insert(
        "TASK-1".to_string(),
        Some(claim("TASK-1", "bob", PRINCIPAL_LOCAL, "active", 9_999)),
    );
    claims.insert(
        "TASK-2".to_string(),
        Some(claim("TASK-2", "alice", PRINCIPAL_LOCAL, "active", 9_999)),
    );
    claims.insert(
        "TASK-3".to_string(),
        Some(claim(
            "TASK-3",
            "agent-1",
            PRINCIPAL_SERVICE_ACCOUNT,
            "active",
            9_999,
        )),
    );
    claims.insert("TASK-4".to_string(), None);

    let mine = build_my_work(&tasks, &claims, true, "alice", &WorkFilter::default(), 100);
    let ids: Vec<&str> = mine.iter().map(|item| item.task_id.as_str()).collect();
    assert_eq!(ids, ["TASK-1", "TASK-2"]);
    assert_eq!(mine[0].roles, ["assignee"]);
    assert_eq!(mine[0].claim_role.state, "held-by-other");
    assert_eq!(mine[0].claim_role.holder_subject.as_deref(), Some("bob"));
    assert!(mine[0].agent_execution.is_none());
    assert_eq!(mine[1].roles, ["claim-holder"]);
    assert!(!mine[1].is_assignee);
    assert_eq!(mine[1].claim_role.state, "held-by-principal");

    // The agent-held task is not Alice's work, and the agent is
    // a separate reference, never her claim or assignment.
    let agent_view = project_work_item(
        &tasks[2],
        claims.get("TASK-3").and_then(|record| record.as_ref()),
        true,
        "alice",
        100,
    );
    assert_eq!(agent_view.roles, ["agent-execution"]);
    assert!(!agent_view.is_assignee);
    assert_eq!(agent_view.claim_role.state, "held-by-other");
    let agent = agent_view.agent_execution.expect("agent reference");
    assert_eq!(agent.reference, "agent:agent-1");
    assert_eq!(agent.generation, 3);
}

#[test]
fn unknown_claims_declare_unknown_and_still_include_assignee() {
    let here = scope("local", Some("proj-a"), "src-a");
    let tasks = vec![task("TASK-1", &["alice"], &here)];
    let mine = build_my_work(
        &tasks,
        &BTreeMap::new(),
        false,
        "alice",
        &WorkFilter::default(),
        100,
    );
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].claim_role.state, "unknown");
    assert_eq!(mine[0].roles, ["assignee"]);
}

#[test]
fn saved_query_execution_needs_scope_and_authorized_slice() {
    let here = scope("local", Some("proj-a"), "src-a");
    let other = scope("local", Some("proj-b"), "src-b");
    let authorized = vec![
        task("TASK-1", &["alice"], &here),
        task("TASK-2", &["alice"], &other),
    ];
    let query = SavedQuery::new(
        "open-mine",
        "Open mine",
        "alice",
        here.clone(),
        WorkFilter::default(),
    )
    .expect("query");
    // Bob executes Alice's visible query: only the authorized,
    // in-scope slice comes back, projected for Bob now.
    let hits = execute_saved_query(&query, &authorized, &BTreeMap::new(), true, "bob", 100);
    let ids: Vec<&str> = hits.iter().map(|item| item.task_id.as_str()).collect();
    assert_eq!(ids, ["TASK-1"]);
    assert!(!hits[0].is_assignee);
    // With an empty authorized slice the same query leaks nothing.
    let none = execute_saved_query(&query, &[], &BTreeMap::new(), true, "bob", 100);
    assert!(none.is_empty());
}

#[test]
fn deep_link_authorizes_at_open_without_oracle() {
    let here = scope("local", Some("proj-a"), "src-a");
    let identity = TaskIdentity {
        account: "local".to_string(),
        source_id: "src-a".to_string(),
        task_id: "TASK-1".to_string(),
        incarnation: Some("inc-1".to_string()),
    };
    let link = DeepLink::from_identity(&identity).expect("link");
    assert_eq!(link.format(), "boards://local/src-a/TASK-1@inc-1");
    let parsed = DeepLink::parse(&link.format()).expect("parse");
    assert_eq!(parsed, link);
    let visible = vec!["TASK-1".to_string()];
    assert_eq!(parsed.authorize(&here, &visible).expect("open"), "TASK-1");
    // Another scope and a withheld task answer identically.
    let other = scope("tenant-b", Some("proj-a"), "src-a");
    assert_eq!(
        parsed.authorize(&other, &visible),
        Err(DeepLinkError::NotFound)
    );
    assert_eq!(parsed.authorize(&here, &[]), Err(DeepLinkError::NotFound));
    assert_eq!(DeepLink::parse("nope"), Err(DeepLinkError::Invalid));
}

#[test]
fn shell_scope_switch_purges_caches_and_focus() {
    let first = scope("local", Some("proj-a"), "src-a");
    let second = scope("local", Some("proj-b"), "src-b");
    let mut shell = ShellState::new(first, "alice");
    shell.put("my-work", "TASK-1 secret of A");
    shell.put("panels:TASK-1", "context of A");
    shell.focus_mut().set_ready(vec!["TASK-1".to_string()]);
    assert!(shell.focus_mut().toggle_mark_focused());
    assert_eq!(shell.get("my-work"), Some("TASK-1 secret of A"));

    let purged = shell.switch_scope(second);
    assert_eq!(purged, 2);
    assert_eq!(shell.cache_len(), 0);
    assert_eq!(shell.get("my-work"), None);
    assert_eq!(shell.get("panels:TASK-1"), None);
    assert!(shell.focus().items().is_empty());
    assert!(shell.focus().marked_ids().is_empty());
    assert_eq!(shell.focus().state(), NavState::Loading);

    shell.put("my-work", "TASK-9 of B");
    let purged = shell.switch_principal("bob");
    assert_eq!(purged, 1);
    assert_eq!(shell.get("my-work"), None);
}

#[test]
fn shell_cache_stays_bounded_under_massive_inserts() {
    // HDB-307 AC1: entry and byte bounds hold after massive inserts.
    let mut shell = ShellState::new(scope("local", Some("proj-a"), "src-a"), "alice");
    for index in 0..(SHELL_STATE_MAX_ENTRIES * 4) {
        shell.put(format!("view-{index}"), "payload");
    }
    assert_eq!(shell.cache_len(), SHELL_STATE_MAX_ENTRIES);
    assert!(shell.cache_bytes() <= SHELL_STATE_MAX_BYTES);
    // The most recent entry survives; the oldest was evicted.
    let newest = format!("view-{}", SHELL_STATE_MAX_ENTRIES * 4 - 1);
    assert_eq!(shell.get(&newest), Some("payload"));
    assert_eq!(shell.get("view-0"), None);
}

#[test]
fn shell_cache_rejects_oversized_entry_and_evicts_lru() {
    // HDB-307 AC1: a payload above the byte bound is never stored,
    // and a read refreshes recency against eviction.
    let mut shell = ShellState::new(scope("local", Some("proj-a"), "src-a"), "alice");
    shell.put("big", "x".repeat(SHELL_STATE_MAX_BYTES + 1));
    assert_eq!(shell.cache_len(), 0);
    assert_eq!(shell.cache_bytes(), 0);
    for index in 0..SHELL_STATE_MAX_ENTRIES {
        shell.put(format!("view-{index}"), "payload");
    }
    assert_eq!(shell.get("view-0"), Some("payload"));
    shell.put("view-newest", "payload");
    assert_eq!(shell.get("view-1"), None, "LRU victim after refresh");
    assert_eq!(shell.get("view-0"), Some("payload"));
    assert_eq!(shell.cache_len(), SHELL_STATE_MAX_ENTRIES);
}

#[test]
fn focus_list_keyboard_journey_and_bulk_marks() {
    let mut list = FocusList::new_loading();
    assert_eq!(list.state(), NavState::Loading);
    list.move_next();
    assert_eq!(list.focused_index(), None);

    list.set_ready(vec![
        "TASK-1".to_string(),
        "TASK-2".to_string(),
        "TASK-3".to_string(),
    ]);
    assert_eq!(list.focused_id(), Some("TASK-1"));
    list.move_next();
    list.move_next();
    list.move_next();
    assert_eq!(list.focused_id(), Some("TASK-3"));
    list.move_prev();
    assert_eq!(list.focused_id(), Some("TASK-2"));
    list.move_home();
    assert_eq!(list.focused_id(), Some("TASK-1"));
    list.move_end();
    assert_eq!(list.focused_id(), Some("TASK-3"));
    list.move_page(-10);
    assert_eq!(list.focused_id(), Some("TASK-1"));

    assert!(list.toggle_mark_focused());
    list.move_next();
    assert!(list.toggle_mark_focused());
    assert_eq!(list.marked_ids(), ["TASK-1", "TASK-2"]);
    assert!(!list.toggle_mark("TASK-9"));

    // Refresh keeps focus by id and drops vanished marks.
    list.set_ready(vec!["TASK-2".to_string(), "TASK-4".to_string()]);
    assert_eq!(list.focused_id(), Some("TASK-2"));
    assert_eq!(list.marked_ids(), ["TASK-2"]);

    // Error state never shows stale items or marks.
    list.set_error("load failed");
    assert_eq!(list.state(), NavState::Error);
    assert!(list.items().is_empty());
    assert!(list.marked_ids().is_empty());

    list.set_ready(Vec::new());
    assert_eq!(list.state(), NavState::Empty);
    assert_eq!(list.focused_index(), None);
}

fn lane_input(
    lane_id: &str,
    account: &str,
    title: &str,
    git_state: &str,
    boards: BoardsDeliveryView,
) -> ProjectLaneInput {
    let here = scope(account, Some("acme"), "src-acme");
    let mut only = task("TASK-1", &["alice"], &here);
    only.title = title.to_string();
    ProjectLaneInput {
        lane_id: lane_id.to_string(),
        display_name: "Acme".to_string(),
        scope: here,
        repository: Some(format!("/repos/{lane_id}")),
        git: GitDeliveryView {
            state: git_state.to_string(),
            refs: Vec::new(),
            detail: None,
        },
        boards,
        tasks: vec![only],
        claims: BTreeMap::new(),
        claims_known: true,
        task_contexts: BTreeMap::new(),
    }
}

fn homonym_view() -> (ParallelWorkView, ExperienceScope, ExperienceScope) {
    let scope_a = scope("tenant-a", Some("acme"), "src-acme");
    let scope_b = scope("tenant-b", Some("acme"), "src-acme");
    let view = build_parallel_work(
        &[
            lane_input(
                "lane-a",
                "tenant-a",
                "Work of A",
                GIT_CONFIRMED,
                BoardsDeliveryView {
                    state: BOARDS_PENDING.to_string(),
                    pending_items: 2,
                    detail: None,
                },
            ),
            lane_input(
                "lane-b",
                "tenant-b",
                "Work of B",
                GIT_REQUESTED,
                BoardsDeliveryView::synced("nothing pending"),
            ),
        ],
        "alice",
        &WorkFilter::default(),
        100,
    );
    (view, scope_a, scope_b)
}

#[test]
fn parallel_homonym_tenants_announce_distinct_destinations() {
    let (view, scope_a, scope_b) = homonym_view();
    assert_eq!(view.lanes.len(), 2);
    assert!(view.lanes.iter().all(|lane| lane.is_homonym));
    assert_ne!(
        view.lanes[0].accessible_label, view.lanes[1].accessible_label,
        "homonym lanes must not announce identically"
    );
    assert!(view.lanes[0].accessible_label.contains("tenant-a"));
    assert!(view.lanes[1].accessible_label.contains("tenant-b"));
    let task_a = &view.lanes[0].tasks[0];
    let task_b = &view.lanes[1].tasks[0];
    assert_eq!(task_a.item.task_id, task_b.item.task_id);
    assert_ne!(task_a.stable_key, task_b.stable_key);
    assert_ne!(task_a.accessible_label, task_b.accessible_label);
    assert!(task_a.accessible_label.contains("tenant-a"));
    assert!(task_b.accessible_label.contains("tenant-b"));
    assert_eq!(task_a.item.scope, scope_a);
    assert_eq!(task_b.item.scope, scope_b);
}

#[test]
fn parallel_detail_stays_pinned_to_the_authorized_destination() {
    let (view, scope_a, scope_b) = homonym_view();
    let key_b = view.lanes[1].tasks[0].stable_key.clone();
    let opened = open_parallel_detail(&view, &key_b, &scope_b).expect("pinned open");
    assert_eq!(opened.item.title, "Work of B");
    assert_eq!(opened.item.scope, scope_b);
    // The homonym pin never resolves across destinations.
    assert_eq!(
        open_parallel_detail(&view, &key_b, &scope_a),
        Err(DeepLinkError::NotFound)
    );
    let key_a = view.lanes[0].tasks[0].stable_key.clone();
    assert_eq!(
        open_parallel_detail(&view, &key_a, &scope_b),
        Err(DeepLinkError::NotFound)
    );
    assert_eq!(
        open_parallel_detail(&view, "not-a-key", &scope_a),
        Err(DeepLinkError::Invalid)
    );
    assert_eq!(
        open_parallel_detail(&view, "tenant-a/src-acme/acme/lane-a/TASK-9", &scope_a),
        Err(DeepLinkError::NotFound)
    );
}

#[test]
fn parallel_git_and_boards_states_are_independent() {
    let (view, _, _) = homonym_view();
    // Published in Git and pending in Boards at the same time.
    assert_eq!(view.lanes[0].git.state, GIT_CONFIRMED);
    assert_eq!(view.lanes[0].boards.state, BOARDS_PENDING);
    assert_eq!(view.lanes[0].boards.pending_items, 2);
    // Requested in Git while Boards is synced: neither state
    // leaks into the other in either direction.
    assert_eq!(view.lanes[1].git.state, GIT_REQUESTED);
    assert_eq!(view.lanes[1].boards.state, BOARDS_SYNCED);
}

#[test]
fn parallel_refresh_replaces_only_the_affected_lane() {
    let (mut view, scope_a, _) = homonym_view();
    let untouched_b = view.lanes[1].clone();
    let refreshed = build_parallel_work(
        &[lane_input(
            "lane-a",
            "tenant-a",
            "Work of A revised",
            GIT_CONFIRMED,
            BoardsDeliveryView::synced("resolved"),
        )],
        "alice",
        &WorkFilter::default(),
        200,
    )
    .lanes
    .into_iter()
    .next()
    .expect("refreshed lane");
    // The refreshed lane was built alone, so its own flag says
    // `false`; the view-level recompute must restore it.
    assert!(!refreshed.is_homonym, "lone-built lane starts flagless");
    assert_eq!(refresh_parallel_lane(&mut view, refreshed), 1);
    assert!(
        view.lanes[0].is_homonym,
        "refreshed lane keeps homonym flag"
    );
    assert!(view.lanes[1].is_homonym, "sibling lane keeps homonym flag");
    assert_eq!(view.lanes[0].tasks[0].item.title, "Work of A revised");
    assert_eq!(view.lanes[0].scope, scope_a);
    assert_eq!(
        view.lanes[1], untouched_b,
        "the other project must not refresh"
    );

    let before = view.clone();
    let mut unknown = before.lanes[0].clone();
    unknown.lane_id = "lane-z".to_string();
    assert_eq!(refresh_parallel_lane(&mut view, unknown), 0);
    assert_eq!(view, before);
}

#[test]
fn parallel_homonym_deep_links_carry_lane_and_old_links_still_parse() {
    let (view, _, _) = homonym_view();
    let task_a = &view.lanes[0].tasks[0];
    let task_b = &view.lanes[1].tasks[0];
    // Homonym links differ by their lane segment.
    assert_eq!(task_a.deep_link, "boards://tenant-a/src-acme/lane-a/TASK-1");
    assert_eq!(task_b.deep_link, "boards://tenant-b/src-acme/lane-b/TASK-1");
    assert_ne!(task_a.deep_link, task_b.deep_link);
    let parsed_a = DeepLink::parse(&task_a.deep_link).expect("parse lane link");
    assert_eq!(parsed_a.lane.as_deref(), Some("lane-a"));
    assert_eq!(parsed_a.task_id, "TASK-1");
    assert_eq!(parsed_a.format(), task_a.deep_link);

    // Links generated before lanes existed parse unchanged.
    let legacy = DeepLink::parse("boards://local/src-a/TASK-1@inc-1").expect("parse legacy");
    assert_eq!(legacy.lane, None);
    assert_eq!(legacy.format(), "boards://local/src-a/TASK-1@inc-1");
    let legacy_lane =
        DeepLink::parse("boards://local/src-a/lane-x/TASK-2@inc-9").expect("parse lane+inc");
    assert_eq!(legacy_lane.lane.as_deref(), Some("lane-x"));
    assert_eq!(legacy_lane.incarnation.as_deref(), Some("inc-9"));
    assert_eq!(
        DeepLink::parse("boards://local/src-a/bad lane/TASK-1"),
        Err(DeepLinkError::Invalid)
    );

    // A lone (non-homonym) lane keeps the classic form.
    let solo = build_parallel_work(
        &[lane_input(
            "lane-a",
            "tenant-a",
            "Solo work",
            GIT_CONFIRMED,
            BoardsDeliveryView::synced("ok"),
        )],
        "alice",
        &WorkFilter::default(),
        100,
    );
    assert!(!solo.lanes[0].is_homonym);
    assert_eq!(
        solo.lanes[0].tasks[0].deep_link,
        "boards://tenant-a/src-acme/TASK-1"
    );
}

#[test]
fn parallel_lane_drops_tasks_from_a_foreign_scope() {
    let mut lane = lane_input(
        "lane-a",
        "tenant-a",
        "Work of A",
        GIT_CONFIRMED,
        BoardsDeliveryView::synced("ok"),
    );
    let foreign = scope("tenant-b", Some("acme"), "src-acme");
    let mut smuggled = task("TASK-2", &["alice"], &foreign);
    smuggled.title = "Smuggled".to_string();
    lane.tasks.push(smuggled);
    let view = build_parallel_work(&[lane], "alice", &WorkFilter::default(), 100);
    let ids: Vec<&str> = view.lanes[0]
        .tasks
        .iter()
        .map(|task| task.item.task_id.as_str())
        .collect();
    assert_eq!(ids, ["TASK-1"]);
}

#[test]
fn tenant_switch_purges_derived_state_but_focus_survives_refresh_within_scope() {
    let tenant_a = scope("tenant-a", Some("acme"), "src-acme");
    let tenant_b = scope("tenant-b", Some("acme"), "src-acme");
    let mut shell = ShellState::new(tenant_a.clone(), "alice");
    shell.put("my-work", "TASK-1 of tenant-a");
    shell.put("query:open-mine", "saved view of tenant-a");
    shell.focus_mut().set_ready(vec![
        "TASK-1".to_string(),
        "TASK-2".to_string(),
        "TASK-3".to_string(),
    ]);
    shell.focus_mut().move_next();
    assert!(shell.focus_mut().toggle_mark_focused());
    assert_eq!(shell.focus().focused_id(), Some("TASK-2"));
    assert_eq!(shell.get("my-work"), Some("TASK-1 of tenant-a"));

    // Refresh inside the same scope keeps the selection by id
    // (not by index), keeps marks still present and drops the
    // vanished ones, and leaves the cached views served.
    shell
        .focus_mut()
        .set_ready(vec!["TASK-3".to_string(), "TASK-2".to_string()]);
    assert_eq!(shell.focus().state(), NavState::Ready);
    assert_eq!(shell.focus().focused_id(), Some("TASK-2"));
    assert_eq!(shell.focus().focused_index(), Some(1));
    assert_eq!(shell.focus().marked_ids(), ["TASK-2"]);
    assert_eq!(shell.get("my-work"), Some("TASK-1 of tenant-a"));
    assert_eq!(shell.get("query:open-mine"), Some("saved view of tenant-a"));

    // The saved query of tenant-a never widens into tenant-b:
    // executed over a mixed authorized slice it only returns
    // its own scope.
    let query = SavedQuery::new(
        "open-mine",
        "Open mine",
        "alice",
        tenant_a.clone(),
        WorkFilter::default(),
    )
    .expect("query");
    let authorized = vec![
        task("TASK-1", &["alice"], &tenant_a),
        task("TASK-9", &["alice"], &tenant_b),
    ];
    let hits = execute_saved_query(&query, &authorized, &BTreeMap::new(), true, "alice", 100);
    let hit_ids: Vec<&str> = hits.iter().map(|item| item.task_id.as_str()).collect();
    assert_eq!(hit_ids, ["TASK-1"]);
    assert_eq!(hits[0].scope, tenant_a);

    // Changing tenant purges every derived view and resets the
    // focus list before the new scope is shown: nothing from
    // tenant-a survives, and the principal is unchanged.
    let purged = shell.switch_scope(tenant_b.clone());
    assert_eq!(purged, 2);
    assert_eq!(shell.scope(), &tenant_b);
    assert_eq!(shell.principal(), "alice");
    assert_eq!(shell.cache_len(), 0);
    assert_eq!(shell.get("my-work"), None);
    assert_eq!(shell.get("query:open-mine"), None);
    assert_eq!(shell.focus().state(), NavState::Loading);
    assert!(shell.focus().items().is_empty());
    assert_eq!(shell.focus().focused_id(), None);
    assert!(shell.focus().marked_ids().is_empty());

    // The new tenant loads its own selection and cache from
    // scratch, and a principal switch purges them again.
    shell.focus_mut().set_ready(vec!["TASK-9".to_string()]);
    assert_eq!(shell.focus().focused_id(), Some("TASK-9"));
    shell.put("my-work", "TASK-9 of tenant-b");
    assert_eq!(shell.get("my-work"), Some("TASK-9 of tenant-b"));
    let purged = shell.switch_principal("bob");
    assert_eq!(purged, 1);
    assert_eq!(shell.principal(), "bob");
    assert_eq!(shell.get("my-work"), None);
    assert_eq!(shell.focus().state(), NavState::Loading);
}

#[test]
fn without_assignee_only_is_distinct_from_iteration_only() {
    let here = scope("local", Some("proj-a"), "src-a");
    let mut assigned_planned = task("TASK-A", &["alice"], &here);
    assigned_planned.iteration = Some("2026-12".to_string());
    let mut unassigned_planned = task("TASK-B", &[], &here);
    unassigned_planned.iteration = Some("2026-12".to_string());
    let assigned_plain = task("TASK-C", &["bob"], &here);
    let unassigned_plain = task("TASK-D", &[], &here);
    let blank_assignee = task("TASK-E", &["  "], &here);
    let corpus = vec![
        assigned_planned,
        unassigned_planned,
        assigned_plain,
        unassigned_plain,
        blank_assignee,
    ];
    let hits = |filter: &WorkFilter| -> Vec<&str> {
        corpus
            .iter()
            .filter(|entry| filter.matches(entry))
            .map(|entry| entry.id.as_str())
            .collect()
    };
    assert_eq!(
        hits(&WorkFilter {
            without_assignee_only: true,
            ..WorkFilter::default()
        }),
        vec!["TASK-B", "TASK-D", "TASK-E"]
    );
    assert_eq!(
        hits(&WorkFilter {
            unassigned_iteration_only: true,
            ..WorkFilter::default()
        }),
        vec!["TASK-C", "TASK-D", "TASK-E"]
    );
    assert_eq!(
        hits(&WorkFilter {
            without_assignee_only: true,
            unassigned_iteration_only: true,
            ..WorkFilter::default()
        }),
        vec!["TASK-D", "TASK-E"]
    );
    // An assignee clause and the no-assignee clause together match nobody.
    assert!(hits(&WorkFilter {
        assignee: Some("alice".to_string()),
        without_assignee_only: true,
        ..WorkFilter::default()
    })
    .is_empty());
}
