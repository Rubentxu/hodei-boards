//! CLI presentation of degraded coverage and mutation:
//! a down source stays partial and useful and rebuild
//! writes no byte, a dirty git source serves new content
//! under the HEAD revision marked dirty, a corpus
//! replaced by a file degrades to unavailable keeping
//! HEAD, a future --now view declares stale through the
//! CLI, and editing through the portfolio returns the
//! owner receipt. The shared fixtures live in the
//! parent module.

use super::*;

#[test]
fn down_source_is_partial_useful_and_rebuild_writes_no_byte() {
    let (alpha, beta) = two_projects("ac3");
    let missing = alpha.parent().expect("parent").join("no-such-project");
    let before = snapshot(&[&alpha, &beta]);

    let view = run_json(
        &alpha,
        &[
            "portfolio",
            "list",
            "--source",
            alpha.to_str().expect("alpha"),
            "--source",
            missing.to_str().expect("missing"),
            "--json",
        ],
    );
    assert_eq!(view["coverageStatus"], "partial", "{view}");
    assert_eq!(view["failedSources"], 1);
    // The readable source stays useful; the Beta Shared link is
    // unknown (its source was not requested), never resolved.
    let two = entry(&view, "local/Alpha/Alpha/TASK-2");
    assert_eq!(two["state"], "unknown", "{two}");
    assert_eq!(two["ready"], false);
    assert_eq!(view["totalItems"], 6, "{view}");

    // Rebuild re-derives the index and changes no canonical byte
    // and creates no file in either project.
    let sources = list_sources(&alpha, &alpha, &beta);
    let mut rebuild_args: Vec<&str> = vec!["portfolio", "rebuild"];
    rebuild_args.extend(sources.iter().map(String::as_str));
    rebuild_args.push("--json");
    let rebuilt = run_json(&alpha, &rebuild_args);
    assert_eq!(rebuilt["coverageStatus"], "complete");
    assert_eq!(rebuilt["totalItems"], 9);
    let mut list_args: Vec<&str> = vec!["portfolio", "list"];
    list_args.extend(sources.iter().map(String::as_str));
    list_args.push("--json");
    let listed = run_json(&alpha, &list_args);
    assert_eq!(listed["entries"], rebuilt["entries"]);
    assert_eq!(
        snapshot(&[&alpha, &beta]),
        before,
        "read/rebuild wrote bytes"
    );

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}

#[test]
fn dirty_git_source_is_partial_with_dirty_revision_and_new_content_served() {
    let gamma = unique_project("dirty");
    write_project(&gamma, "Gamma");
    write_task(
        &gamma,
        "task-1 - G one.md",
        "TASK-1",
        "G one",
        "To Do",
        &[],
        None,
        Some(("acme", "src-g", "g1")),
    );
    run_git(&gamma, &["init", "-q", "-b", "main"]);
    run_git(&gamma, &["config", "user.name", "Hodei Test"]);
    run_git(&gamma, &["config", "user.email", "test@example.invalid"]);
    run_git(&gamma, &["add", "-A"]);
    run_git(
        &gamma,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
    let head = run_git(&gamma, &["rev-parse", "HEAD"]);

    let clean = run_json(&gamma, &["portfolio", "list", "--json"]);
    assert_eq!(clean["coverageStatus"], "complete", "{clean}");
    assert_eq!(clean["sources"][0]["dirty"], false, "{clean}");
    assert_eq!(clean["sources"][0]["revision"]["value"], head, "{clean}");
    assert_ne!(clean["sources"][0]["revision"]["dirty"], true, "{clean}");

    // Uncommitted modification plus a brand-new task file: the
    // new content is served, but never declared as contained
    // in HEAD — the revision is HEAD with dirty=true and
    // coverage is partial.
    write_task(
        &gamma,
        "task-1 - G one.md",
        "TASK-1",
        "G one RETITLED",
        "To Do",
        &[],
        None,
        Some(("acme", "src-g", "g1")),
    );
    write_task(
        &gamma,
        "task-2 - G two.md",
        "TASK-2",
        "G two uncommitted",
        "To Do",
        &[],
        None,
        None,
    );
    let dirty_view = run_json(&gamma, &["portfolio", "list", "--json"]);
    assert_eq!(dirty_view["coverageStatus"], "partial", "{dirty_view}");
    assert_eq!(dirty_view["partial"], true, "{dirty_view}");
    assert_eq!(dirty_view["failedSources"], 0, "{dirty_view}");
    assert_eq!(dirty_view["totalItems"], 2, "{dirty_view}");
    let source = &dirty_view["sources"][0];
    assert_eq!(source["state"], "ok", "{source}");
    assert_eq!(source["dirty"], true, "{source}");
    assert_eq!(source["revision"]["value"], head, "{source}");
    assert_eq!(source["revision"]["dirty"], true, "{source}");
    let retitled = entry(&dirty_view, "acme/src-g/Gamma/TASK-1@g1");
    assert_eq!(retitled["title"], "G one RETITLED", "{retitled}");
    assert_eq!(retitled["revision"]["dirty"], true, "{retitled}");
    assert_eq!(retitled["revision"]["value"], head, "{retitled}");
    assert_eq!(
        entries_by_task_id(&dirty_view, "TASK-2").len(),
        1,
        "{dirty_view}"
    );

    let _ = fs::remove_dir_all(&gamma);
}

#[test]
fn tasks_path_replaced_by_file_is_unavailable_partial_keeping_head() {
    let (alpha, beta) = two_projects("corpusfile");
    run_git(&beta, &["init", "-q", "-b", "main"]);
    run_git(&beta, &["config", "user.name", "Hodei Test"]);
    run_git(&beta, &["config", "user.email", "test@example.invalid"]);
    run_git(&beta, &["add", "-A"]);
    run_git(
        &beta,
        &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
    );
    let head = run_git(&beta, &["rev-parse", "HEAD"]);

    // The corpus directory is replaced by a regular file: the
    // source must degrade to unavailable (partial coverage,
    // failedSources >= 1, HEAD kept), never a silent complete
    // view with zero items. Alpha stays useful.
    fs::remove_dir_all(beta.join("backlog/tasks")).expect("remove tasks dir");
    fs::write(beta.join("backlog/tasks"), "not a directory\n").expect("write file");
    let sources = list_sources(&alpha, &alpha, &beta);
    let mut args: Vec<&str> = vec!["portfolio", "list"];
    args.extend(sources.iter().map(String::as_str));
    args.push("--json");
    let view = run_json(&alpha, &args);
    assert_eq!(view["coverageStatus"], "partial", "{view}");
    assert_eq!(view["failedSources"], 1, "{view}");
    assert_eq!(view["totalItems"], 6, "{view}");
    // Without a legible corpus the source is named by its
    // local scope (no portable identity can be read from a
    // file), so locate it by its unavailable state.
    let beta_coverage = view["sources"]
        .as_array()
        .expect("sources")
        .iter()
        .find(|source| source["state"] == "unavailable")
        .expect("beta coverage");
    assert_eq!(beta_coverage["state"], "unavailable", "{beta_coverage}");
    assert_eq!(beta_coverage["visibleItems"], 0, "{beta_coverage}");
    assert_eq!(beta_coverage["revision"]["value"], head, "{beta_coverage}");

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}

#[test]
fn future_view_instant_declares_stale_through_cli_now() {
    // Wired freshness: sources are observed at load time and
    // --now fixes the view instant, so a view far in the
    // future over --max-age declares the source stale for
    // real instead of silently fresh with age zero.
    let (alpha, _beta) = two_projects("futurenow");
    let fresh = run_json(&alpha, &["portfolio", "list", "--json"]);
    assert_eq!(fresh["coverageStatus"], "complete", "{fresh}");
    assert_eq!(fresh["totalItems"], 6, "{fresh}");

    let future = run_json(
        &alpha,
        &[
            "portfolio",
            "list",
            "--json",
            "--now",
            "2000000000",
            "--max-age",
            "300",
        ],
    );
    assert_eq!(future["coverageStatus"], "unknown", "{future}");
    assert_eq!(future["partial"], true, "{future}");
    assert_eq!(future["totalItems"], 0, "{future}");
    let source = &future["sources"][0];
    assert_eq!(source["state"], "stale", "{source}");
    assert_eq!(source["stale"], true, "{source}");
    let age = source["ageSeconds"].as_i64().expect("age seconds");
    assert!(age > 300, "age must exceed the threshold: {source}");

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&_beta);
}

#[test]
fn edit_through_portfolio_uses_owner_service_and_returns_receipt() {
    let (alpha, beta) = two_projects("ac4");
    let sources = list_sources(&alpha, &alpha, &beta);
    let beta_before = snapshot(&[&beta]);
    let before = snapshot(&[&alpha, &beta]);

    let mut list_args: Vec<&str> = vec!["portfolio", "list"];
    list_args.extend(sources.iter().map(String::as_str));
    list_args.push("--json");
    let view = run_json(&alpha, &list_args);
    let target = entry(&view, "acme/src-a/Alpha/TASK-1@a1");
    let observed = target["fileRevision"]
        .as_str()
        .expect("file revision")
        .to_string();

    let mut edit_args: Vec<&str> = vec![
        "portfolio",
        "edit",
        "acme/src-a/Alpha/TASK-1@a1",
        "--status",
        "In Progress",
        "--expected-revision",
        &observed,
    ];
    edit_args.extend(sources.iter().map(String::as_str));
    edit_args.push("--json");
    let report = run_json(&alpha, &edit_args);
    assert_eq!(
        report["canonicalKey"], "acme/src-a/Alpha/TASK-1@a1",
        "{report}"
    );
    assert_eq!(report["taskId"], "TASK-1");
    assert_eq!(report["status"], "In Progress");
    assert!(report["receiptId"]
        .as_str()
        .expect("receipt")
        .starts_with("rcpt-"));
    assert_eq!(report["revision"], report["fileRevision"]);
    assert_ne!(report["fileRevision"], observed);

    // Only the owning file changed; Beta is byte-identical and
    // no new file appeared anywhere.
    assert_eq!(snapshot(&[&beta]), beta_before);
    let after = snapshot(&[&alpha, &beta]);
    assert_eq!(after.len(), before.len(), "edit created or removed files");
    for (path, bytes) in &before {
        if path.contains("task-1 - Alpha") {
            continue;
        }
        assert_eq!(after.get(path), Some(bytes), "unexpected change: {path}");
    }
    let edited =
        fs::read_to_string(alpha.join("backlog/tasks/task-1 - Alpha one.md")).expect("edited file");
    assert!(edited.contains("status: In Progress"), "{edited}");

    // Stale expected revision: refused, nothing written.
    let stale_before = snapshot(&[&alpha, &beta]);
    let mut stale_args: Vec<&str> = vec![
        "portfolio",
        "edit",
        "acme/src-a/Alpha/TASK-1@a1",
        "--status",
        "Done",
        "--expected-revision",
        &observed,
    ];
    stale_args.extend(sources.iter().map(String::as_str));
    stale_args.push("--json");
    let output = run(&alpha, &stale_args);
    assert!(!output.status.success(), "stale edit must fail");
    assert_eq!(snapshot(&[&alpha, &beta]), stale_before);

    // Link into a source that was not requested: uniform
    // not-found, nothing written.
    let output = run(
        &alpha,
        &[
            "portfolio",
            "edit",
            "boards://acme/src-b/TASK-1@b1",
            "--status",
            "Done",
            "--source",
            alpha.to_str().expect("alpha"),
            "--json",
        ],
    );
    assert!(!output.status.success());
    let all = format!("{}{}", stdout(&output), stderr(&output));
    assert!(all.contains("task not found"), "{all}");
    assert_eq!(snapshot(&[&alpha, &beta]), stale_before);

    let _ = fs::remove_dir_all(&alpha);
    let _ = fs::remove_dir_all(&beta);
}
