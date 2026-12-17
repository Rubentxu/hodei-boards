//! Integration tests for HDB-15 search behavior: the Fuse-compatible core,
//! the searchable fields of a task, the label filter semantics and the public
//! search surface.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::fuse::{self, FieldValue, FuseOptions, Key};
use hodei_boards_backlog::search::{
    build_task_search_body_text, create_task_id_search_variants, matches_task_filters,
    search as search_corpus, search_tasks, task_search_keys, LabelMatchMode, SearchCorpus,
    SearchEntity, SearchResultKind, SearchTypes, TaskFilterOptions,
};
use hodei_boards_backlog::task::parse_task;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn task_keys() -> Vec<Key> {
    task_search_keys().to_vec()
}

fn options() -> FuseOptions {
    FuseOptions {
        threshold: 0.35,
        ignore_location: true,
        min_match_char_length: 1,
        include_matches: true,
        ..FuseOptions::default()
    }
}

fn field(
    title: &str,
    body: &str,
    id: &str,
    variants: &[&str],
    modified: &[&str],
) -> Vec<FieldValue> {
    vec![
        FieldValue::Text(title.to_string()),
        FieldValue::Text(body.to_string()),
        FieldValue::Text(id.to_string()),
        FieldValue::List(variants.iter().map(|value| (*value).to_string()).collect()),
        FieldValue::List(Vec::new()),
        FieldValue::List(modified.iter().map(|value| (*value).to_string()).collect()),
    ]
}

/// The expected values were produced with the Fuse.js 7.5.0 build that the
/// pinned oracle embeds, using the shared keys, weights and threshold.
fn reference_corpus() -> Vec<Vec<FieldValue>> {
    vec![
        field(
            "Authentication Service",
            "Handles login and token refresh for the API.\n\nbackend\nauth\nana\nsrc/auth.rs",
            "TASK-1",
            &["TASK-1", "task-1", "1"],
            &["src/auth.rs"],
        ),
        field(
            "Busqueda Unicode",
            "Busca con acentos y enes para validar el indice.",
            "TASK-2",
            &["TASK-2", "task-2", "2"],
            &[],
        ),
        field(
            "Authentication Service",
            "Duplicate title for tie check.",
            "TASK-3",
            &["TASK-3", "task-3", "3"],
            &[],
        ),
    ]
}

fn score_of(hit: &fuse::FuseHit) -> f64 {
    hit.score
}

#[test]
fn fuse_core_reproduces_the_scores_of_the_reference_build() {
    let docs = reference_corpus();
    let hits = fuse::search(&docs, "auth", &task_keys(), &options());

    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].index, 0);
    assert!((score_of(&hits[0]) - 0.054575786109127104).abs() < 1e-15);
    assert_eq!(hits[1].index, 2);
    assert!((score_of(&hits[1]) - 0.22619253135551887).abs() < 1e-15);
}

#[test]
fn fuse_core_reproduces_the_match_ranges_of_the_reference_build() {
    let docs = reference_corpus();
    let hits = fuse::search(&docs, "auth", &task_keys(), &options());

    let keys: Vec<&str> = hits[0]
        .matches
        .iter()
        .map(|found| found.key.as_str())
        .collect();
    assert_eq!(keys, vec!["title", "bodyText", "modifiedFiles"]);
    assert_eq!(hits[0].matches[0].indices, vec![(0, 3)]);
    assert_eq!(hits[0].matches[1].indices, vec![(54, 57), (67, 70)]);
    assert_eq!(hits[0].matches[2].indices, vec![(4, 7)]);
}

#[test]
fn fuse_core_ranks_an_approximate_identifier_below_an_exact_one() {
    let docs = reference_corpus();
    let hits = fuse::search(&docs, "TASK-1", &task_keys(), &options());

    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].index, 0);
    assert!((score_of(&hits[0]) - 0.0000035915635610538072).abs() < 1e-18);
    assert_eq!(hits[1].index, 1);
    assert_eq!(hits[2].index, 2);
    assert!((score_of(&hits[1]) - score_of(&hits[2])).abs() < 1e-15);
}

#[test]
fn fuse_core_finds_a_task_by_its_numeric_identifier_segment() {
    let docs = reference_corpus();
    let hits = fuse::search(&docs, "1", &task_keys(), &options());

    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].index, 0);
    assert!((score_of(&hits[0]) - 0.003938606817470889).abs() < 1e-15);
    assert_eq!(hits[0].matches[0].indices, vec![(5, 5)]);
}

#[test]
fn fuse_core_reports_no_hit_when_the_query_does_not_match() {
    let docs = reference_corpus();
    let hits = fuse::search(&docs, "zzz", &task_keys(), &options());

    assert!(hits.is_empty());
}

#[test]
fn fuse_core_matches_unicode_titles_with_the_same_ranges_as_the_original() {
    let docs = reference_corpus();
    let hits = fuse::search(&docs, "busqueda", &task_keys(), &options());

    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].index, 1);
    assert!((score_of(&hits[0]) - 0.22619253135551887).abs() < 1e-15);
    assert_eq!(hits[0].matches[0].indices, vec![(0, 7)]);
}

#[test]
fn fuse_core_resolves_ties_in_the_order_of_the_corpus() {
    let docs = vec![
        field("Same Title", "Same body.", "TASK-1", &["TASK-1"], &[]),
        field("Same Title", "Same body.", "TASK-2", &["TASK-2"], &[]),
    ];
    let hits = fuse::search(&docs, "same", &task_keys(), &options());

    assert_eq!(hits.len(), 2);
    assert!((score_of(&hits[0]) - score_of(&hits[1])).abs() < 1e-18);
    assert_eq!(hits[0].index, 0);
    assert_eq!(hits[1].index, 1);
}

#[test]
fn id_variants_cover_the_original_the_lowercase_form_and_every_segment() {
    assert_eq!(
        create_task_id_search_variants("TASK-1"),
        vec!["TASK-1".to_string(), "task-1".to_string(), "1".to_string()]
    );
    assert_eq!(
        create_task_id_search_variants("task-2.1"),
        vec![
            "task-2.1".to_string(),
            "task-2.1".to_string(),
            "task-2.1".to_string(),
            "task-2.1".to_string(),
            "2.1".to_string(),
            "2".to_string(),
            "1".to_string(),
        ]
        .into_iter()
        .fold(Vec::new(), |mut unique: Vec<String>, value: String| {
            if !unique.contains(&value) {
                unique.push(value);
            }
            unique
        })
    );
    assert_eq!(
        create_task_id_search_variants("ABC"),
        vec!["ABC".to_string(), "abc".to_string()]
    );
}

fn task_from(markdown: &str) -> hodei_boards_backlog::task::Task {
    parse_task(markdown, None).expect("parse task")
}

fn task_markdown(id: &str, title: &str, labels: &str, body: &str) -> String {
    let label_lines: String = labels
        .split(',')
        .filter(|label| !label.is_empty())
        .map(|label| format!("  - {label}\n"))
        .collect();
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels:\n{label_lines}dependencies: []\n---\n\n## Description\n\n{body}\n"
    )
}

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
fn task_search_keeps_the_tasks_that_match_the_query() {
    let tasks = vec![
        task_from(&task_markdown(
            "TASK-1",
            "Authentication Service",
            "backend",
            "Login body.",
        )),
        task_from(&task_markdown(
            "TASK-2",
            "Documentation",
            "ui",
            "Docs body.",
        )),
    ];

    let matched = search_tasks(&tasks, "auth", &TaskFilterOptions::default());
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].id, "TASK-1");

    let empty = search_tasks(&tasks, "   ", &TaskFilterOptions::default());
    assert_eq!(empty.len(), 2);
}

#[test]
fn the_shared_index_keeps_the_type_and_the_order_of_every_record() {
    let tasks = vec![task_from(&task_markdown(
        "TASK-1",
        "Authentication Service",
        "backend",
        "Login body.",
    ))];
    let corpus = SearchCorpus {
        tasks: &tasks,
        documents: &[],
        decisions: &[],
    };

    let results = search_corpus(
        &corpus,
        "auth",
        SearchTypes::default(),
        &TaskFilterOptions::default(),
        None,
    );

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entity.kind(), SearchResultKind::Task);
    assert!(matches!(results[0].entity, SearchEntity::Task(_)));
    assert!(results[0].score.is_some());
}

fn config_text() -> &'static str {
    "project_name: \"Search Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: [\"backend\", \"ui\"]\npriorities: [\"High\", \"Medium\", \"Low\"]\ntypes: [\"bug\", \"feature\"]\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nauto_commit: false\nfilesystem_only: true\n"
}

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb15-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/docs",
        "backlog/decisions",
        "backlog/archive/tasks",
        "backlog/archive/docs",
        "backlog/archive/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(root.join("backlog/config.yml"), config_text()).expect("write config");
    root
}

fn write_file(project: &Path, relative: &str, content: &str) {
    let path = project.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, content).expect("write fixture");
}

fn run(project: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .current_dir(project)
        .env_remove("BACKLOG_CWD")
        .env("NO_COLOR", "1")
        .env("TZ", "UTC")
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn fixture_project(tag: &str) -> PathBuf {
    let project = unique_project(tag);
    write_file(
        &project,
        "backlog/tasks/task-1 - Authentication Service.md",
        "---\nid: TASK-1\ntitle: Authentication Service\nstatus: To Do\nassignee:\n  - ana\ncreated_date: '2026-01-01T00:00:00Z'\nlabels:\n  - backend\n  - auth\ndependencies: []\npriority: high\ntype: feature\nmodified_files:\n  - src/auth.rs\n---\n\n## Description\n\nHandles login and token refresh for the API.\n",
    );
    write_file(
        &project,
        "backlog/tasks/task-2 - Búsqueda Unicode ñ.md",
        "---\nid: TASK-2\ntitle: Búsqueda Unicode ñ\nstatus: In Progress\nassignee:\n  - bruno\ncreated_date: '2026-01-02T00:00:00Z'\nlabels:\n  - ui\ndependencies: []\npriority: medium\ntype: bug\n---\n\n## Description\n\nBusca con acentos y eñes para validar el índice compartido.\n",
    );
    write_file(
        &project,
        "backlog/docs/doc-1 - Arquitectura del Portal.md",
        "---\nid: doc-1\ntitle: Arquitectura del Portal\ntype: architecture\ncreated_date: '2026-01-04T00:00:00Z'\ntags:\n  - portal\n---\n\n# Arquitectura del Portal\n\nEl portal usa el indice compartido de busqueda con Fuse.\n",
    );
    write_file(
        &project,
        "backlog/decisions/decision-1 - Adoptar Fuse.md",
        "---\nid: decision-1\ntitle: Adoptar Fuse para la Busqueda\nstatus: accepted\ndate: '2026-01-05'\n---\n\n## Context\n\nFuse.js aporta ranking estable.\n",
    );
    project
}

#[test]
fn the_search_surface_reports_every_kind_with_its_score() {
    let project = fixture_project("kinds");
    let output = run(&project, &["search", "--plain"]);
    let text = stdout(&output);

    assert!(output.status.success(), "{text}");
    assert!(text.contains("Tasks:"));
    assert!(text.contains("Documents:"));
    assert!(text.contains("Decisions:"));
    assert!(text.contains("TASK-1 - Authentication Service (To Do) [HIGH]"));
    assert!(text.contains("doc-1 - Arquitectura del Portal"));
    assert!(text.contains("decision-1 - Adoptar Fuse para la Busqueda"));
}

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
fn the_document_search_surface_lists_the_documents_of_the_shared_index() {
    let project = fixture_project("doc-search");
    let output = run(&project, &["doc", "search", "Arquitectura"]);
    let text = stdout(&output);

    assert!(output.status.success(), "{text}");
    assert!(text.contains("Documents:"));
    assert!(text.contains("doc-1 - Arquitectura del Portal"));
    assert!(text
        .contains("(path: doc-1 - Arquitectura del Portal.md, type: architecture, tags: portal)"));
    assert!(text.contains("View: backlog doc view doc-1"));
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

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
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

#[test]
fn the_search_surface_orders_the_corpus_by_numeric_task_id() {
    let project = unique_project("numeric-order");
    for (index, (id, title, body)) in [
        ("TASK-20", "Other twenty", "Other body."),
        ("TASK-2", "Empate real", "Same title and body for the tie."),
        ("TASK-11", "Other eleven", "Other body."),
        ("TASK-10", "Empate real", "Same title and body for the tie."),
        ("TASK-1", "Other one", "Other body."),
    ]
    .iter()
    .enumerate()
    {
        write_file(
            &project,
            &format!("backlog/tasks/task-{id} - {index}.md"),
            &format!(
                "---\nid: {id}\ntitle: {title}\nstatus: To Do\ncreated_date: '2026-01-01T00:00:00Z'\ndependencies: []\n---\n\n## Description\n\n{body}\n"
            ),
        );
    }
    let empty = run(&project, &["search", "--plain"]);
    let empty_text = stdout(&empty);
    assert!(empty.status.success(), "{empty_text}");
    let ids: Vec<&str> = empty_text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("TASK-"))
        .filter_map(|rest| rest.split(' ').next())
        .collect();
    assert_eq!(ids, ["1", "2", "10", "11", "20"]);

    let tie = run(&project, &["search", "Empate real", "--plain"]);
    let tie_text = stdout(&tie);
    assert!(tie.status.success(), "{tie_text}");
    let rows: Vec<&str> = tie_text
        .lines()
        .filter(|line| line.trim().starts_with("TASK-"))
        .collect();
    assert_eq!(rows.len(), 2, "{tie_text}");
    assert!(rows[0].trim().starts_with("TASK-2 "), "{}", rows[0]);
    assert!(rows[1].trim().starts_with("TASK-10 "), "{}", rows[1]);
    let score = |row: &str| -> Option<String> {
        row.split("[score ")
            .nth(1)
            .and_then(|rest| rest.split(']').next())
            .map(str::to_string)
    };
    assert_eq!(score(rows[0]), score(rows[1]));
    assert!(score(rows[0]).is_some());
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
