//! Authorized visibility: identical visible ids stay
//! distinct under the global key, portable links cross
//! only to their authorized owner (uniform not-found,
//! including exact duplicate keys), shared descendants
//! count once, unknown dependencies never unblock, a
//! native parent is not a blocker, cycles and self
//! dependencies never count or unlock themselves, and
//! a stale source keeps its served revision while its
//! dependents stay unknown-source. The shared fixtures
//! live in the parent module.

use super::*;

#[test]
fn same_id_in_two_projects_stays_distinct_and_link_crosses_to_owner() {
    let (alpha, beta) = two_projects("ac1");
    let sources = list_sources(&alpha, &alpha, &beta);
    let mut args: Vec<&str> = vec!["portfolio", "list"];
    args.extend(sources.iter().map(String::as_str));
    args.push("--json");
    let view = run_json(&alpha, &args);
    assert_eq!(view["coverageStatus"], "complete", "{view}");
    assert_eq!(view["totalItems"], 9, "{view}");

    let alpha_one = entry(&view, "acme/src-a/Alpha/TASK-1@a1");
    let beta_one = entry(&view, "acme/src-b/Beta/TASK-1@b1");
    assert_eq!(alpha_one["title"], "Alpha one");
    assert_eq!(beta_one["title"], "Beta one");
    assert_ne!(alpha_one["canonicalKey"], beta_one["canonicalKey"]);

    // Bare TASK-1 inside Alpha resolves to Alpha's TASK-1 only.
    let three = entry(&view, "local/Alpha/Alpha/TASK-3");
    let bare = three["dependencies"]
        .as_array()
        .expect("deps")
        .iter()
        .find(|dep| dep["written"] == "TASK-1")
        .expect("bare dep");
    assert_eq!(bare["resolvedKey"], "acme/src-a/Alpha/TASK-1@a1", "{bare}");
    // Global link in Alpha resolves to Beta's Shared.
    let two = entry(&view, "local/Alpha/Alpha/TASK-2");
    assert_eq!(
        two["dependencies"][0]["resolvedKey"],
        "acme/src-b/Beta/TASK-5@s1"
    );

    // Open by deep link and by canonical key reaches the owner.
    for link in ["boards://acme/src-b/TASK-1@b1", "acme/src-b/Beta/TASK-1@b1"] {
        let mut open_args: Vec<&str> = vec!["portfolio", "open", link];
        open_args.extend(sources.iter().map(String::as_str));
        open_args.push("--json");
        let opened = run_json(&beta, &open_args);
        assert_eq!(opened["title"], "Beta one", "{opened}");
        assert_eq!(opened["canonicalKey"], "acme/src-b/Beta/TASK-1@b1");
    }

    // Foreign source not requested, wrong incarnation and
    // missing task all answer the same uniform not-found.
    for link in [
        "boards://acme/src-b/TASK-1@b1",
        "acme/src-a/Alpha/TASK-1@zz",
        "acme/src-a/Alpha/TASK-9",
    ] {
        let only_alpha = vec![
            "portfolio",
            "open",
            link,
            "--source",
            alpha.to_str().expect("alpha path"),
            "--json",
        ];
        let output = run(&alpha, &only_alpha);
        assert!(!output.status.success(), "{link} must fail");
        let all = format!("{}{}", stdout(&output), stderr(&output));
        assert!(all.contains("task not found"), "{link}: {all}");
    }
    // Malformed input is distinguishable only as malformed.
    let output = run(&alpha, &["portfolio", "open", "not a link", "--json"]);
    assert!(!output.status.success());
    let all = format!("{}{}", stdout(&output), stderr(&output));
    assert!(all.contains("malformed"), "{all}");

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}

#[test]
fn shared_descendant_counted_once_unknown_never_unblocked_parent_not_blocker() {
    let (alpha, beta) = two_projects("ac2");
    let sources = list_sources(&alpha, &alpha, &beta);
    let mut args: Vec<&str> = vec!["portfolio", "list"];
    args.extend(sources.iter().map(String::as_str));
    args.push("--json");
    let view = run_json(&alpha, &args);

    // Unique blockers across the portfolio: Alpha TASK-1 and
    // Beta Shared (Shared reachable from TASK-2 and TASK-3).
    assert_eq!(view["uniqueBlockerCount"], 2, "{view}");
    let shared = entry(&view, "acme/src-b/Beta/TASK-5@s1");
    assert_eq!(
        shared["unlocks"],
        serde_json::json!(["local/Alpha/Alpha/TASK-2"])
    );
    assert_eq!(view["unlockableCount"], 2, "{view}");
    let pairs: Vec<(String, String)> = view["unlockable"]
        .as_array()
        .expect("unlockable")
        .iter()
        .map(|pair| {
            (
                pair["blockerKey"].as_str().expect("blocker").to_string(),
                pair["dependentKey"]
                    .as_str()
                    .expect("dependent")
                    .to_string(),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        vec![
            (
                "acme/src-a/Alpha/TASK-1@a1".to_string(),
                "local/Alpha/Alpha/TASK-6".to_string()
            ),
            (
                "acme/src-b/Beta/TASK-5@s1".to_string(),
                "local/Alpha/Alpha/TASK-2".to_string()
            ),
        ]
    );

    // TASK-3 transitive blockers: Alpha TASK-1 + Shared, once each.
    let three = entry(&view, "local/Alpha/Alpha/TASK-3");
    assert_eq!(three["state"], "blocked");
    assert_eq!(
        three["transitiveBlockerKeys"]
            .as_array()
            .expect("blockers")
            .len(),
        2
    );

    // Unknown dependency: never ready, never unblocked.
    let four = entry(&view, "local/Alpha/Alpha/TASK-4");
    assert_eq!(four["state"], "unknown", "{four}");
    assert_eq!(four["ready"], false);
    assert_eq!(four["unblocked"], false);
    assert_eq!(four["dependencies"][0]["state"], "not-in-authorized-slice");

    // Native parent is hierarchy, not a blocker.
    let eight = entry(&view, "local/Alpha/Alpha/TASK-8");
    assert_eq!(eight["state"], "open", "{eight}");
    assert_eq!(eight["parentKey"], "acme/src-a/Alpha/TASK-1@a1");
    assert!(eight["ready"].as_bool().expect("ready"));

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}

#[test]
fn stale_source_keeps_served_revision_and_dependents_stay_unknown() {
    let (alpha, beta) = two_projects("ac3stale");
    run_git(&beta, &["init", "-q", "-b", "main"]);
    run_git(&beta, &["config", "user.name", "Hodei Test"]);
    run_git(&beta, &["config", "user.email", "test@example.invalid"]);
    run_git(&beta, &["add", "-A"]);
    run_git(
        &beta,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
    let head = run_git(&beta, &["rev-parse", "HEAD"]);
    assert_eq!(head.len(), 40);

    let now = 2_000_000;
    let fresh_alpha = hodei_boards::portfolio::load_source_input(&alpha, now - 10);
    let stale_beta = hodei_boards::portfolio::load_source_input(&beta, 100);
    let view = hodei_boards_core::build_portfolio_view(
        &[fresh_alpha, stale_beta],
        &WorkFilter::default(),
        now,
        Some(DEFAULT_MAX_SOURCE_AGE_SECS),
    );
    assert_eq!(view.coverage_status, "partial");
    let coverage_beta = view
        .sources
        .iter()
        .find(|cov| cov.source_id.as_deref() == Some("src-b"))
        .expect("beta coverage");
    assert_eq!(coverage_beta.state, "stale");
    assert!(coverage_beta.stale);
    let revision = coverage_beta
        .revision
        .as_ref()
        .expect("served revision kept");
    assert_eq!(revision.kind, "git-sha");
    assert_eq!(revision.value, head);
    // Alpha tasks stay listed; the link into stale Beta is
    // unknown-source, never resolved-completed.
    let two = view
        .entries
        .iter()
        .find(|entry| entry.task_id == "TASK-2")
        .expect("alpha task 2");
    assert_eq!(two.state, hodei_boards_core::ENTRY_UNKNOWN);
    assert_eq!(
        two.dependencies[0].state,
        hodei_boards_core::DEP_UNKNOWN_SOURCE
    );
    assert!(!two.unblocked && !two.ready);

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}

#[test]
fn cycle_and_self_dependency_list_blocked_without_self_counting_or_unlocking() {
    let root = unique_project("cycle");
    write_project(&root, "Cycle");
    write_task(
        &root,
        "task-20 - Cycle X.md",
        "TASK-20",
        "Cycle X",
        "To Do",
        &["TASK-21"],
        None,
        None,
    );
    write_task(
        &root,
        "task-21 - Cycle Y.md",
        "TASK-21",
        "Cycle Y",
        "To Do",
        &["TASK-20"],
        None,
        None,
    );
    write_task(
        &root,
        "task-22 - Self dep.md",
        "TASK-22",
        "Self dep",
        "To Do",
        &["TASK-22"],
        None,
        None,
    );
    write_task(
        &root,
        "task-30 - Healthy dependent.md",
        "TASK-30",
        "Healthy dependent",
        "To Do",
        &["TASK-31"],
        None,
        None,
    );
    write_task(
        &root,
        "task-31 - Healthy blocker.md",
        "TASK-31",
        "Healthy blocker",
        "To Do",
        &[],
        None,
        None,
    );

    // The list terminates (run_json would hang/fail otherwise).
    let view = run_json(&root, &["portfolio", "list", "--json"]);
    let x = entries_by_task_id(&view, "TASK-20")[0].clone();
    let y = entries_by_task_id(&view, "TASK-21")[0].clone();
    let selfish = entries_by_task_id(&view, "TASK-22")[0].clone();
    assert_eq!(x["state"], "blocked", "{x}");
    assert_eq!(y["state"], "blocked", "{y}");
    assert_eq!(selfish["state"], "blocked", "{selfish}");
    assert_eq!(
        x["transitiveBlockerKeys"],
        serde_json::json!([y["canonicalKey"].clone()]),
        "{x}"
    );
    assert_eq!(
        y["transitiveBlockerKeys"],
        serde_json::json!([x["canonicalKey"].clone()]),
        "{y}"
    );
    assert_eq!(
        selfish["transitiveBlockerKeys"],
        serde_json::json!([]),
        "{selfish}"
    );
    assert_eq!(
        selfish["dependencies"][0]["resolvedKey"], selfish["canonicalKey"],
        "{selfish}"
    );
    assert_eq!(selfish["ready"], false);
    assert_eq!(selfish["unblocked"], false);
    // Union {Y, X, healthy blocker}: nobody counts itself, the
    // self-dependent task contributes no blocker at all.
    assert_eq!(view["uniqueBlockerCount"], 3, "{view}");
    let pairs: Vec<(String, String)> = view["unlockable"]
        .as_array()
        .expect("unlockable")
        .iter()
        .map(|pair| {
            (
                pair["blockerKey"].as_str().expect("blocker").to_string(),
                pair["dependentKey"]
                    .as_str()
                    .expect("dependent")
                    .to_string(),
            )
        })
        .collect();
    let healthy_blocker = entries_by_task_id(&view, "TASK-31")[0]["canonicalKey"]
        .as_str()
        .expect("healthy blocker key")
        .to_string();
    let healthy_dependent = entries_by_task_id(&view, "TASK-30")[0]["canonicalKey"]
        .as_str()
        .expect("healthy dependent key")
        .to_string();
    assert_eq!(
        pairs,
        vec![(healthy_blocker, healthy_dependent)],
        "cycle pairs must never be unlockable: {view}"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn exact_duplicate_key_open_is_uniform_not_found_and_edit_writes_nothing() {
    let dup = unique_project("dupkey");
    write_project(&dup, "Dup");
    write_task(
        &dup,
        "task-1 - Dup A.md",
        "TASK-1",
        "Dup A",
        "To Do",
        &[],
        None,
        Some(("acme", "src-dup", "d1")),
    );
    write_task(
        &dup,
        "task-1 - Dup B.md",
        "TASK-1",
        "Dup B",
        "Done",
        &[],
        None,
        Some(("acme", "src-dup", "d1")),
    );
    let before = snapshot(&[&dup]);

    let view = run_json(&dup, &["portfolio", "list", "--json"]);
    assert_eq!(entries_by_task_id(&view, "TASK-1").len(), 2, "{view}");

    let duplicate = run(
        &dup,
        &["portfolio", "open", "acme/src-dup/Dup/TASK-1@d1", "--json"],
    );
    assert!(!duplicate.status.success(), "duplicate open must fail");
    let duplicate_all = format!("{}{}", stdout(&duplicate), stderr(&duplicate));
    assert!(duplicate_all.contains("task not found"), "{duplicate_all}");
    assert!(!duplicate_all.contains("Dup A"), "{duplicate_all}");
    assert!(!duplicate_all.contains("Dup B"), "{duplicate_all}");

    let missing = run(
        &dup,
        &["portfolio", "open", "acme/src-dup/Dup/TASK-9@d1", "--json"],
    );
    let missing_all = format!("{}{}", stdout(&missing), stderr(&missing));
    assert_eq!(duplicate_all, missing_all, "duplicate open must be uniform");

    let edit = run(
        &dup,
        &[
            "portfolio",
            "edit",
            "acme/src-dup/Dup/TASK-1@d1",
            "--status",
            "In Progress",
            "--json",
        ],
    );
    assert!(!edit.status.success(), "duplicate edit must fail");

    assert_eq!(snapshot(&[&dup]), before, "read/open/edit wrote bytes");

    let _ = fs::remove_dir_all(&dup);
}

#[test]
fn homonym_id_and_title_across_sources_open_exact_record_and_selected_scope_only() {
    let alpha = unique_project("hdb238-alpha");
    let beta = unique_project("hdb238-beta");
    // Same project name, same task id, same task title across two distinct sources.
    write_project(&alpha, "Acme");
    write_project(&beta, "Acme");
    write_task(
        &alpha,
        "task-1 - Shared title.md",
        "TASK-1",
        "Shared title",
        "To Do",
        &[],
        None,
        Some(("acme", "src-a", "a1")),
    );
    write_task(
        &beta,
        "task-1 - Shared title.md",
        "TASK-1",
        "Shared title",
        "In Progress",
        &[],
        None,
        Some(("acme", "src-b", "b1")),
    );
    // Assign both tasks to alice so `work projects` lists both lanes.
    let assign_alice = |root: &Path| {
        let path = root.join("backlog/tasks/task-1 - Shared title.md");
        let text = fs::read_to_string(&path).expect("read task");
        fs::write(&path, text.replace("assignee: []", "assignee:\n  - alice")).expect("assign");
    };
    assign_alice(&alpha);
    assign_alice(&beta);

    let sources = list_sources(&alpha, &alpha, &beta);

    // 1. Portfolio list & open distinguish both homonyms by canonicalKey.
    let mut list_args: Vec<&str> = vec!["portfolio", "list"];
    list_args.extend(sources.iter().map(String::as_str));
    list_args.push("--json");
    let portfolio = run_json(&alpha, &list_args);
    assert_eq!(portfolio["coverageStatus"], "complete", "{portfolio}");
    assert_eq!(portfolio["totalItems"], 2, "{portfolio}");
    let p_a = entry(&portfolio, "acme/src-a/Acme/TASK-1@a1");
    let p_b = entry(&portfolio, "acme/src-b/Acme/TASK-1@b1");
    assert_eq!(p_a["title"], "Shared title");
    assert_eq!(p_b["title"], "Shared title");
    assert_eq!(p_a["status"], "To Do");
    assert_eq!(p_b["status"], "In Progress");

    for (key, expected_status) in [
        ("acme/src-a/Acme/TASK-1@a1", "To Do"),
        ("acme/src-b/Acme/TASK-1@b1", "In Progress"),
    ] {
        let mut open_args: Vec<&str> = vec!["portfolio", "open", key];
        open_args.extend(sources.iter().map(String::as_str));
        open_args.push("--json");
        let opened = run_json(&alpha, &open_args);
        assert_eq!(opened["canonicalKey"], key, "{opened}");
        assert_eq!(opened["status"], expected_status, "{opened}");
    }

    // 2. `work projects` & `work projects open` distinguish both by stableKey.
    let mut wp_args: Vec<&str> = vec!["work", "projects", "--actor", "alice"];
    wp_args.extend(sources.iter().map(String::as_str));
    wp_args.push("--json");
    let wp = run_json(&alpha, &wp_args);
    let lanes = wp["lanes"].as_array().expect("lanes");
    assert_eq!(lanes.len(), 2, "{wp}");
    assert_eq!(lanes[0]["isHomonym"], true, "{wp}");
    assert_eq!(lanes[1]["isHomonym"], true, "{wp}");
    let key_a = lanes[0]["tasks"][0]["stableKey"]
        .as_str()
        .expect("key a")
        .to_string();
    let key_b = lanes[1]["tasks"][0]["stableKey"]
        .as_str()
        .expect("key b")
        .to_string();
    assert_ne!(key_a, key_b);

    for (key, expected_status) in [(&key_a, "To Do"), (&key_b, "In Progress")] {
        let mut open_args: Vec<&str> = vec!["work", "projects", "open", key, "--actor", "alice"];
        open_args.extend(sources.iter().map(String::as_str));
        open_args.push("--json");
        let opened = run_json(&alpha, &open_args);
        assert_eq!(opened["stableKey"], key.as_str(), "{opened}");
        assert_eq!(opened["status"], expected_status, "{opened}");
    }

    // 3. Budget: opening detail only queries the selected scope, so an
    // unavailable sibling root does not block opening the healthy lane.
    let missing = alpha.parent().expect("parent").join("missing-sibling-hdb238");
    let detail_a = hodei_boards::work_experience::open_parallel_detail_local(
        &[alpha.clone(), missing],
        "alice",
        &WorkFilter::default(),
        &key_a,
    )
    .expect("selected healthy scope opens without touching missing sibling");
    assert_eq!(detail_a.stable_key, key_a);
    assert_eq!(detail_a.item.status, "To Do");

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}
