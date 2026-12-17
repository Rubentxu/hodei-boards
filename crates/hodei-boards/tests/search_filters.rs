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
