//! Integration tests for HDB-15 search behavior: the Fuse-compatible core,
//! the searchable fields of a task, the label filter semantics and the public
//! search surface.
//!
//! Split by responsibility (HDB-223): the shared fixtures (search keys and
//! options, corpus builders, task parsing helpers and the on-disk project
//! fixture with its binary runner) stay in this root module; `ranking`
//! holds the Fuse scores and ordering, `filters` the label, status, type
//! and project filter semantics (plus argument validation) and `window`
//! the limit/skip/max-count parsing and the page cut. One Cargo target.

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

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[path = "search_filters/filters.rs"]
mod filters;
#[path = "search_filters/ranking.rs"]
mod ranking;
#[path = "search_filters/window.rs"]
mod window;
