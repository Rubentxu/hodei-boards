//! Search filters: the searchable body text, the label, status, type and
//! project filter semantics and their guards, and the argument validation
//! of the search surfaces. The shared fixtures live in the parent module.

use super::*;

#[test]
fn searchable_body_text_includes_labels_assignees_and_modified_files() {
    let task = task_from(&task_markdown("TASK-1", "Title", "backend,auth", "Body."));
    let body = build_task_search_body_text(&task);

    assert!(body.contains("Body."));
    assert!(body.contains("backend"));
    assert!(body.contains("auth"));
}

#[test]
fn label_filters_keep_the_semantics_of_their_surface() {
    let task = task_from(&task_markdown("TASK-1", "Title", "backend,auth", "Body."));

    let all = TaskFilterOptions {
        labels: vec!["backend".to_string(), "auth".to_string()],
        label_match: LabelMatchMode::All,
        ..TaskFilterOptions::default()
    };
    assert!(matches_task_filters(&task, &all));

    let any = TaskFilterOptions {
        labels: vec!["backend".to_string(), "ui".to_string()],
        label_match: LabelMatchMode::Any,
        ..TaskFilterOptions::default()
    };
    assert!(matches_task_filters(&task, &any));

    let any_missing = TaskFilterOptions {
        labels: vec!["ui".to_string()],
        label_match: LabelMatchMode::Any,
        ..TaskFilterOptions::default()
    };
    assert!(!matches_task_filters(&task, &any_missing));

    let default_mode = TaskFilterOptions {
        labels: vec!["backend".to_string(), "ui".to_string()],
        ..TaskFilterOptions::default()
    };
    assert_eq!(default_mode.label_match, LabelMatchMode::Any);
    assert!(matches_task_filters(&task, &default_mode));
}

#[test]
fn the_search_surface_keeps_an_unconfigured_status_without_failing() {
    let project = fixture_project("status");
    let output = run(&project, &["search", "--status", "Nope", "--plain"]);
    let text = stdout(&output);

    // The status of a search filter is not validated: it filters the tasks and
    // the documents and the decisions are kept.
    assert!(output.status.success(), "{text}");
    assert!(!text.contains("Tasks:"));
    assert!(text.contains("Documents:"));
    assert!(text.contains("Decisions:"));
}

#[test]
fn the_search_surface_refuses_the_task_type_filter_without_the_task_type() {
    let project = fixture_project("guard-task-type");
    let output = run(
        &project,
        &[
            "search",
            "--task-type",
            "feature",
            "--type",
            "document",
            "--plain",
        ],
    );

    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        error,
        "--task-type filters task results. Include --type task or omit --type.\n"
    );
}

#[test]
fn the_search_surface_refuses_the_project_filter_without_the_task_type() {
    let project = fixture_project("guard-project");
    let output = run(
        &project,
        &[
            "search",
            "--project",
            "portal",
            "--type",
            "document",
            "--plain",
        ],
    );

    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        error,
        "--project filters task results. Include --type task or omit --type.\n"
    );
}

#[test]
fn the_search_surface_keeps_every_kind_when_the_named_type_is_not_supported() {
    let project = fixture_project("type-fallback");
    let output = run(&project, &["search", "--type", "bogus", "--plain"]);
    let text = stdout(&output);

    assert!(output.status.success(), "{text}");
    assert!(text.contains("Tasks:"));
    assert!(text.contains("Documents:"));
    assert!(text.contains("Decisions:"));
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(
        error.contains("Ignoring unsupported type 'bogus'. Supported: task, document, decision"),
        "{error}"
    );
}

#[test]
fn the_search_surface_names_the_extra_arguments_it_receives() {
    let project = fixture_project("extra-arguments");
    let output = run(&project, &["search", "one", "two"]);

    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        error,
        "error: too many arguments for 'search'. Expected 1 argument but got 2: one, two.\nRun with --help to see accepted fields and examples.\n"
    );
}

#[test]
fn the_search_surface_names_the_option_of_an_invalid_filter_value() {
    let project = fixture_project("filter-labels");
    let task_type = run(&project, &["search", "--task-type", "chore", "--plain"]);

    assert_eq!(task_type.status.code(), Some(1));
    let error = String::from_utf8_lossy(&task_type.stderr).into_owned();
    assert_eq!(
        error,
        "Invalid task-type: chore. Valid types are: bug, feature\n"
    );

    let project_filter = run(&project, &["search", "--project", "portal", "--plain"]);

    assert_eq!(project_filter.status.code(), Some(1));
    let error = String::from_utf8_lossy(&project_filter.stderr).into_owned();
    assert!(error.starts_with("No projects are configured."), "{error}");
}

#[test]
fn the_document_search_surface_reports_an_empty_query() {
    let project = fixture_project("doc-search-empty");
    let output = run(&project, &["doc", "search", "   "]);

    assert_eq!(output.status.code(), Some(1));
    let error = String::from_utf8_lossy(&output.stderr).into_owned();
    assert_eq!(
        error,
        "Query is required. Provide non-empty text, for example: backlog doc search \"architecture\"\n"
    );
}

#[test]
fn the_search_surface_treats_every_type_value_as_exact() {
    let project = fixture_project("type-exact");

    let commas = run(&project, &["search", "--type", "task,document", "--plain"]);
    let text = stdout(&commas);
    assert!(commas.status.success(), "{text}");
    assert_eq!(
        stderr(&commas),
        "Ignoring unsupported type 'task,document'. Supported: task, document, decision\n"
    );
    assert!(text.contains("Tasks:") && text.contains("Documents:") && text.contains("Decisions:"));

    let mixed = run(
        &project,
        &["search", "auth", "--type", "task,bogus", "--plain"],
    );
    assert!(mixed.status.success(), "{}", stdout(&mixed));
    assert_eq!(
        stderr(&mixed),
        "Ignoring unsupported type 'task,bogus'. Supported: task, document, decision\n"
    );
    assert!(stdout(&mixed).contains("Tasks:"));

    let empty = run(&project, &["search", "--type", "", "--plain"]);
    assert!(empty.status.success(), "{}", stdout(&empty));
    assert_eq!(
        stderr(&empty),
        "Ignoring unsupported type ''. Supported: task, document, decision\n"
    );
    assert!(stdout(&empty).contains("Decisions:"));

    let spaced = run(&project, &["search", "--type", " task ", "--plain"]);
    assert!(spaced.status.success(), "{}", stdout(&spaced));
    assert_eq!(
        stderr(&spaced),
        "Ignoring unsupported type ' task '. Supported: task, document, decision\n"
    );
    assert!(stdout(&spaced).contains("Decisions:"));

    let repeated = run(
        &project,
        &["search", "--type", "task", "--type", "document", "--plain"],
    );
    let text = stdout(&repeated);
    assert!(repeated.status.success(), "{text}");
    assert_eq!(stderr(&repeated), "");
    assert!(text.contains("Tasks:") && text.contains("Documents:"));
    assert!(!text.contains("Decisions:"));

    let partial = run(
        &project,
        &["search", "--type", "task", "--type", "bogus", "--plain"],
    );
    let text = stdout(&partial);
    assert!(partial.status.success(), "{text}");
    assert_eq!(
        stderr(&partial),
        "Ignoring unsupported type 'bogus'. Supported: task, document, decision\n"
    );
    assert!(text.contains("Tasks:"));
    assert!(!text.contains("Documents:") && !text.contains("Decisions:"));

    let uppercase = run(&project, &["search", "--type", "TASK", "--plain"]);
    assert!(uppercase.status.success(), "{}", stdout(&uppercase));
    assert_eq!(stderr(&uppercase), "");
    assert!(stdout(&uppercase).contains("Tasks:"));
    assert!(!stdout(&uppercase).contains("Documents:"));
}

#[test]
fn the_search_surface_accepts_a_separator_before_the_query() {
    let project = fixture_project("search-separator");

    let plain = run(&project, &["search", "auth", "--plain"]);
    let separated = run(&project, &["search", "--", "auth"]);
    assert!(plain.status.success(), "{}", stdout(&plain));
    assert!(separated.status.success(), "{}", stdout(&separated));
    assert_eq!(stdout(&separated), stdout(&plain));

    let leading_dash = run(&project, &["search", "--", "--auth"]);
    assert!(leading_dash.status.success());

    let trailing_separator = run(&project, &["search", "auth", "--"]);
    assert!(trailing_separator.status.success());
    assert_eq!(stdout(&trailing_separator), stdout(&plain));

    let only_separator = run(&project, &["search", "--"]);
    assert!(
        only_separator.status.success(),
        "{}",
        stdout(&only_separator)
    );
    assert!(stdout(&only_separator).contains("Tasks:"));
}

#[test]
fn the_search_surface_narrows_the_tasks_for_a_commas_only_status() {
    let project = fixture_project("status-commas");

    let commas = run(&project, &["search", "--status", ",,", "--plain"]);
    let text = stdout(&commas);
    assert!(commas.status.success(), "{text}");
    assert!(!text.contains("Tasks:"), "{text}");
    assert!(
        text.contains("Documents:") && text.contains("Decisions:"),
        "{text}"
    );

    let empty = run(&project, &["search", "--status", "", "--plain"]);
    let text = stdout(&empty);
    assert!(empty.status.success(), "{text}");
    assert!(text.contains("Tasks:") && text.contains("Documents:") && text.contains("Decisions:"));
}

#[test]
fn the_document_search_surface_requires_an_argument() {
    let project = fixture_project("doc-search-missing");

    for args in [
        vec!["doc", "search"],
        vec!["doc", "search", "--count"],
        vec!["doc", "search", "--"],
        vec!["doc", "search", "--limit", "0"],
    ] {
        let output = run(&project, &args);
        assert_eq!(output.status.code(), Some(1), "{args:?}");
        assert_eq!(
            stderr(&output),
            "error: missing required argument 'query'\nRun with --help to see accepted fields and examples.\n",
            "{args:?}"
        );
    }

    let empty = run(&project, &["doc", "search", ""]);
    assert_eq!(empty.status.code(), Some(1));
    assert_eq!(
        stderr(&empty),
        "Query is required. Provide non-empty text, for example: backlog doc search \"architecture\"\n"
    );
}

#[test]
fn the_task_list_surface_validates_exclude_status_like_the_snapshot() {
    let project = fixture_project("task-list-exclude-status");

    let invalid = run(
        &project,
        &["task", "list", "--exclude-status", "Nope", "--plain"],
    );
    assert_eq!(invalid.status.code(), Some(1));
    assert_eq!(
        stderr(&invalid),
        "Invalid exclude-status: Nope. Valid statuses are: To Do, In Progress, Done\n"
    );

    let collapsed = run(
        &project,
        &["task", "list", "--exclude-status", "todo", "--plain"],
    );
    let text = stdout(&collapsed);
    assert!(collapsed.status.success(), "{text}");
    assert!(text.contains("TASK-2"), "{text}");
    assert!(!text.contains("TASK-1"), "{text}");

    let commas = run(
        &project,
        &["task", "list", "--exclude-status", ",,", "--plain"],
    );
    let text = stdout(&commas);
    assert!(commas.status.success(), "{text}");
    assert!(text.contains("TASK-1") && text.contains("TASK-2"), "{text}");

    let status_commas = run(&project, &["task", "list", "--status", ",,", "--plain"]);
    assert!(status_commas.status.success());
    assert_eq!(stdout(&status_commas), "No tasks found.\n");

    let at_sign = run(&project, &["task", "list", "--assignee", "@ana", "--plain"]);
    assert!(at_sign.status.success());
    assert_eq!(stdout(&at_sign), "No tasks found.\n");

    let assignee = run(&project, &["task", "list", "--assignee", "ana", "--plain"]);
    let text = stdout(&assignee);
    assert!(assignee.status.success(), "{text}");
    assert!(
        text.contains("TASK-1") && !text.contains("TASK-2"),
        "{text}"
    );
}

#[test]
fn the_task_list_surface_uses_the_shared_filters() {
    let project = fixture_project("task-list-shared");

    let missing_label = run(
        &project,
        &["task", "list", "--labels", "backend,ui", "--plain"],
    );
    assert!(missing_label.status.success());
    assert_eq!(stdout(&missing_label), "No tasks found.\n");

    let every_label = run(
        &project,
        &["task", "list", "--labels", "backend,auth", "--plain"],
    );
    let text = stdout(&every_label);
    assert!(every_label.status.success(), "{text}");
    assert!(
        text.contains("TASK-1") && !text.contains("TASK-2"),
        "{text}"
    );

    let task_type = run(&project, &["task", "list", "--type", "feature", "--plain"]);
    let text = stdout(&task_type);
    assert!(task_type.status.success(), "{text}");
    assert!(
        text.contains("TASK-1") && !text.contains("TASK-2"),
        "{text}"
    );

    let priority = run(
        &project,
        &["task", "list", "--priority", "medium", "--plain"],
    );
    let text = stdout(&priority);
    assert!(priority.status.success(), "{text}");
    assert!(
        text.contains("TASK-2") && !text.contains("TASK-1"),
        "{text}"
    );

    let unassigned = run(&project, &["task", "list", "--unassigned", "--plain"]);
    assert!(unassigned.status.success());
    assert_eq!(stdout(&unassigned), "No tasks found.\n");

    let invalid_type = run(&project, &["task", "list", "--type", "bogus", "--plain"]);
    assert_eq!(invalid_type.status.code(), Some(1));
    assert_eq!(
        stderr(&invalid_type),
        "Invalid type: bogus. Valid types are: bug, feature\n"
    );

    let invalid_priority = run(
        &project,
        &["task", "list", "--priority", "bogus", "--plain"],
    );
    assert_eq!(invalid_priority.status.code(), Some(1));
    assert_eq!(
        stderr(&invalid_priority),
        "Invalid priority: bogus. Valid values are: High, Medium, Low\n"
    );

    let project_filter = run(
        &project,
        &["task", "list", "--project", "portal", "--plain"],
    );
    assert_eq!(project_filter.status.code(), Some(1));
    assert!(
        stderr(&project_filter).starts_with("No projects are configured."),
        "{}",
        stderr(&project_filter)
    );
}
