//! Page window: the limit/skip/max-count options and their integer
//! parsing, the versioned JSON window fields and the grouping of plain
//! results before the window is cut. The shared fixtures live in the
//! parent module.

use super::*;

#[test]
fn the_search_surface_publishes_the_versioned_json_document() {
    let project = fixture_project("json");
    let output = run(&project, &["search", "--json"]);
    let text = stdout(&output);

    assert!(output.status.success(), "{text}");
    assert!(text.contains("\"schemaVersion\": 1"));
    assert!(text.contains("\"kind\": \"search\""));
    assert!(text.contains("\"type\": \"task\""));
    assert!(text.contains("\"type\": \"document\""));
    assert!(text.contains("\"type\": \"decision\""));
    assert!(!text.contains("\"total\""));
}

#[test]
fn the_search_surface_reports_the_window_of_a_cut_list() {
    let project = fixture_project("window");
    let output = run(&project, &["search", "--max-count", "2", "--json"]);
    let text = stdout(&output);

    assert!(output.status.success(), "{text}");
    assert!(text.contains("\"total\": 4"));
    assert!(text.contains("\"nextSkip\": 2"));
}

#[test]
fn the_search_surface_names_its_own_help_in_the_option_errors() {
    let project = fixture_project("help-hint");
    let output = run(&project, &["search", "--limit", "0"]);

    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        error,
        "--limit must be a positive integer (1 or greater). Try 'backlog search --help' for options.\n"
    );
}

#[test]
fn the_document_search_surface_reports_a_limit_out_of_range() {
    let project = fixture_project("doc-search-limit");
    let output = run(&project, &["doc", "search", "Arquitectura", "--limit", "0"]);

    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        error,
        "Invalid limit: 0. Limit must be an integer between 1 and 100.\n"
    );
}

#[test]
fn the_document_search_limit_reads_radix_forms_like_javascript_number() {
    let project = fixture_project("doc-search-limit-radix");

    for limit in ["0x1", "0X2", "0b11", "0B11", "0o10", "0O10", "0x64", "01"] {
        let output = run(&project, &["doc", "search", "Arquitectura", "-l", limit]);
        assert!(
            output.status.success(),
            "limit {limit}: {}",
            stdout(&output)
        );
        assert!(stdout(&output).contains("doc-1 - Arquitectura del Portal"));
    }

    for limit in ["0x65", "0x0", "0b2", "0o8", "0xg", "0x", "-0x10", "+0x10"] {
        let output = run(&project, &["doc", "search", "Arquitectura", "-l", limit]);
        assert_eq!(output.status.code(), Some(1), "limit {limit}");
        assert_eq!(
            stderr(&output),
            format!("Invalid limit: {limit}. Limit must be an integer between 1 and 100.\n")
        );
    }
}

#[test]
fn the_search_surface_refuses_count_with_json() {
    let project = fixture_project("count-json");

    for args in [
        vec!["search", "--count", "--json", "--max-count", "2"],
        vec!["search", "--json", "--count"],
    ] {
        let output = run(&project, &args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(stdout(&output), "", "{args:?}");
        assert_eq!(
            stderr(&output),
            "--count cannot be combined with --json. Try 'backlog search --help' for options.\n",
            "{args:?}"
        );
    }

    let both = run(&project, &["search", "--count", "--json", "--plain"]);
    assert_eq!(both.status.code(), Some(1));
    assert_eq!(stderr(&both), "--json cannot be combined with --plain.\n");
}

#[test]
fn the_document_search_surface_accepts_separator_and_attached_limit() {
    let project = fixture_project("doc-search-separator");

    let separated = run(&project, &["doc", "search", "--", "Arquitectura"]);
    assert!(separated.status.success(), "{}", stdout(&separated));
    assert!(stdout(&separated).contains("doc-1 - Arquitectura del Portal"));

    let attached = run(&project, &["doc", "search", "Arquitectura", "-l1"]);
    assert!(attached.status.success(), "{}", stdout(&attached));
    assert!(stdout(&attached).contains("doc-1 - Arquitectura del Portal"));

    let zero = run(&project, &["doc", "search", "Arquitectura", "-l0"]);
    assert_eq!(zero.status.code(), Some(1));
    assert_eq!(
        stderr(&zero),
        "Invalid limit: 0. Limit must be an integer between 1 and 100.\n"
    );

    let equals = run(&project, &["doc", "search", "Arquitectura", "-l=1"]);
    assert_eq!(equals.status.code(), Some(1));
    assert_eq!(
        stderr(&equals),
        "Invalid limit: =1. Limit must be an integer between 1 and 100.\n"
    );
}

#[test]
fn the_search_surface_groups_plain_results_before_cutting_the_window() {
    let project = unique_project("plain-window");
    for id in ["TASK-11", "TASK-20"] {
        write_file(
            &project,
            &format!("backlog/tasks/{}.md", id.to_lowercase()),
            &format!(
                "---\nid: {id}\ntitle: Portal {id}\nstatus: To Do\ncreated_date: '2026-01-01T00:00:00Z'\ndependencies: []\n---\n\n## Description\n\nPortal body.\n"
            ),
        );
    }
    write_file(
        &project,
        "backlog/docs/doc-1 - Portal.md",
        "---\nid: doc-1\ntitle: Portal doc\ntype: architecture\ncreated_date: '2026-01-04T00:00:00Z'\n---\n\n# Portal doc\n\nPortal body.\n",
    );
    write_file(
        &project,
        "backlog/decisions/decision-1 - Portal.md",
        "---\nid: decision-1\ntitle: Portal decision\nstatus: accepted\ndate: '2026-01-05'\n---\n\nPortal body.\n",
    );
    let first = run(
        &project,
        &["search", "portal", "--plain", "--max-count", "2"],
    );
    let first_text = stdout(&first);
    assert!(first.status.success(), "{first_text}");
    assert!(first_text.contains("Tasks:"), "{first_text}");
    assert!(!first_text.contains("Documents:"), "{first_text}");
    assert!(!first_text.contains("Decisions:"), "{first_text}");
    assert!(
        first_text.contains("Showing 1-2 of 4 items."),
        "{first_text}"
    );

    let second = run(
        &project,
        &[
            "search",
            "portal",
            "--plain",
            "--skip",
            "2",
            "--max-count",
            "2",
        ],
    );
    let second_text = stdout(&second);
    assert!(second.status.success(), "{second_text}");
    assert!(!second_text.contains("Tasks:"), "{second_text}");
    assert!(second_text.contains("Documents:"), "{second_text}");
    assert!(second_text.contains("Decisions:"), "{second_text}");
    assert!(
        second_text.contains("Showing 3-4 of 4 items."),
        "{second_text}"
    );
    let json = run(
        &project,
        &["search", "portal", "--json", "--max-count", "2"],
    );
    let json_text = stdout(&json);
    assert!(json.status.success(), "{json_text}");
    assert!(json_text.contains("\"total\": 4"), "{json_text}");
    assert!(json_text.contains("\"nextSkip\": 2"), "{json_text}");
}

#[test]
fn the_window_options_parse_integers_like_the_snapshot() {
    let project = fixture_project("window-parse");
    for (args, message) in [
        (
            vec!["search", "--limit", "01", "--plain"],
            "--limit must be a positive integer (1 or greater). Try 'backlog search --help' for options.\n",
        ),
        (
            vec!["search", "--limit", "+1", "--plain"],
            "--limit must be a positive integer (1 or greater). Try 'backlog search --help' for options.\n",
        ),
        (
            vec!["search", "--max-count", "01", "--plain"],
            "--max-count must be a positive integer (1 or greater). Try 'backlog search --help' for options.\n",
        ),
        (
            vec!["search", "--skip", "+1", "--plain"],
            "--skip must be a non-negative integer (0 or greater). Try 'backlog search --help' for options.\n",
        ),
        (
            vec!["task", "list", "--max-count", "01", "--plain"],
            "--max-count must be a positive integer (1 or greater). Try 'backlog task list --help' for options.\n",
        ),
        (
            vec!["doc", "search", "portal", "--skip", "+1"],
            "--skip must be a non-negative integer (0 or greater). Try 'backlog doc search --help' for options.\n",
        ),
        (
            vec!["doc", "list", "--max-count", "01", "--plain"],
            "--max-count must be a positive integer (1 or greater). Try 'backlog doc list --help' for options.\n",
        ),
    ] {
        let output = run(&project, &args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(stderr(&output), message, "{args:?}");
    }
    let huge_limit = run(
        &project,
        &["search", "--limit", "100000000000000000000", "--plain"],
    );
    assert!(huge_limit.status.success(), "{}", stderr(&huge_limit));
    assert!(stdout(&huge_limit).contains("Tasks:"));
    let huge_skip = run(
        &project,
        &["search", "--skip", "100000000000000000000", "--plain"],
    );
    assert!(huge_skip.status.success(), "{}", stderr(&huge_skip));
    let huge_doc = run(
        &project,
        &[
            "doc",
            "search",
            "portal",
            "--max-count",
            "100000000000000000000",
        ],
    );
    assert!(huge_doc.status.success(), "{}", stderr(&huge_doc));
    let leading_zero_skip = run(&project, &["search", "--skip", "01", "--plain"]);
    assert!(
        leading_zero_skip.status.success(),
        "{}",
        stderr(&leading_zero_skip)
    );
}
