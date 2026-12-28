//! Interactive terminal UI for tasks and the kanban board.
//!
//! This module is a thin surface over the existing backlog contracts: task
//! reads use `load_tasks` plus the shared list ordering, creates and edits go
//! through the preserving mutations, and board moves reuse
//! `move_tasks_to_status`, which already reports per-task partial failures.
//! The terminal seam keeps raw-mode/alternate-screen handling in one guard
//! type so quit keys, signals and editor hand-off all restore the terminal
//! through the same path.

use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crossterm::event::{self, Event};
use crossterm::terminal::{enable_raw_mode, EnterAlternateScreen};
use crossterm::ExecutableCommand;
use hodei_boards_backlog::board_order::{move_tasks_to_status, MoveOutcome};
use hodei_boards_backlog::config::{priority_options, BacklogConfig};
use hodei_boards_backlog::lifecycle::archive_task;
use hodei_boards_backlog::locks::format_utc_seconds;
use hodei_boards_backlog::mutate::{create_task, CreateTaskInput};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::render::sort_for_list;
use hodei_boards_backlog::task::{compare_task_ids, is_terminal_status, load_tasks, Task};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::Rect;
use ratatui::{Frame, Terminal};

mod keymap;
mod render;
mod terminal;
mod update;

/// Renders one frame.
pub fn draw(frame: &mut Frame, app: &mut App, config: &BacklogConfig) {
    render::draw(frame, app, config);
}

use terminal::{
    copy_osc52, open_external_editor, run_editor_on_path, spawn_signal_watcher, TerminalGuard,
};
use update::handle_mouse;

/// Whether stdin and stdout are both terminals, the precondition the
/// snapshot requires before launching an interactive view.
pub fn interactive_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// Runs the `board` command: interactive unified view on a terminal, the
/// Markdown kanban export on a pipe, exactly like the snapshot.
pub fn run_board_command(args: &[String]) -> ExitCode {
    // `board view` is the same surface as `board`; `board export [file]`
    // writes the pipe Markdown shape to a file instead of stdout.
    let args: &[String] = match args.first().map(String::as_str) {
        Some("view") => &args[1..],
        Some("export") => return run_board_export(&args[1..]),
        _ => args,
    };
    let mut layout_vertical = false;
    let mut milestones = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{BOARD_COMMAND_HELP}");
                return ExitCode::SUCCESS;
            }
            "--vertical" => layout_vertical = true,
            "-l" | "--layout" => {}
            "horizontal" if args.iter().any(|a| a == "-l" || a == "--layout") => {}
            "-m" | "--milestones" => milestones = true,
            _ => {}
        }
    }
    // `--layout vertical` is a two-token form; scan pairs too.
    for pair in args.windows(2) {
        if (pair[0] == "-l" || pair[0] == "--layout") && pair[1] == "vertical" {
            layout_vertical = true;
        }
    }
    let project = match ProjectContext::open_runtime(None) {
        Ok(project) => project,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(1);
        }
    };
    if !interactive_terminal() {
        match load_tasks(&project) {
            Ok(tasks) => {
                print!("{}", render_board_markdown(&project, &tasks));
                return ExitCode::SUCCESS;
            }
            Err(error) => {
                eprintln!("error: {error}");
                return ExitCode::from(1);
            }
        }
    }
    match run_app(
        project,
        Entry::Board {
            layout_vertical,
            milestones,
        },
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::from(1)
        }
    }
}

/// Prints a Commander-style option error and its help hint, as the snapshot
/// CLI does for unknown options and missing values.
fn export_option_error(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    eprintln!("Run with --help to see accepted fields and examples.");
    ExitCode::from(1)
}

/// The duplicate-task integrity warning that blocks board and browser
/// exports, formatted like the snapshot formatter (without the repair
/// preview, which only `doctor` prints).
pub(crate) fn duplicate_task_warning(project: &ProjectContext) -> Option<String> {
    let report = hodei_boards_backlog::doctor::diagnose(project).ok()?;
    if report.duplicate_tasks.is_empty() {
        return None;
    }
    let files: usize = report
        .duplicate_tasks
        .iter()
        .map(|group| group.paths.len())
        .sum();
    let mut lines = vec![
        format!(
            "WARNING: {} duplicate task ID {} {} files.",
            report.duplicate_tasks.len(),
            if report.duplicate_tasks.len() == 1 {
                "group affects"
            } else {
                "groups affect"
            },
            files
        ),
        "Until the duplicates are repaired, 'backlog task list', 'backlog search' and 'backlog board export' exit with an error, and their output may be incomplete.".to_string(),
        "A command that names an ID listed below is refused as ambiguous; commands that name other task IDs keep working.".to_string(),
    ];
    for group in &report.duplicate_tasks {
        lines.push(format!("  {}:", group.id));
        for path in &group.paths {
            lines.push(format!("    - {path}"));
        }
    }
    lines.push("Run 'backlog doctor' to preview a safe, human-readable repair.".to_string());
    Some(lines.join("\n"))
}

/// Loads the tasks a board export renders: the cross-branch corpus the
/// snapshot `loadTasks` resolves (working copy plus other branches), with
/// the branch progress lines the snapshot prints while loading.
/// Filesystem-only projects and repositories without other branches read
/// only the working copy and print no branch lines.
fn load_board_export_tasks(project: &ProjectContext) -> Result<(Vec<Task>, Vec<String>), String> {
    let local = load_tasks(project).map_err(|error| error.to_string())?;
    if project.config.filesystem_only == Some(true) {
        return Ok((local, Vec::new()));
    }
    let Some(index_root) = hodei_boards_backlog::branch_view::repository_root(&project.root) else {
        return Ok((local, Vec::new()));
    };
    let config = &project.config;
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let options = hodei_boards_backlog::branch_view::BranchReadOptions {
        active_branch_days: config
            .active_branch_days
            .clone()
            .unwrap_or(hodei_boards_backlog::ConfigNumber::Int(30)),
        include_remote: config.remote_operations != Some(false),
        filesystem_only: false,
        check_active_branches: config.check_active_branches != Some(false),
        task_prefix: prefix.clone(),
    };
    let backlog_dir =
        hodei_boards_backlog::branch_view::relative_backlog_dir(&index_root, &project.backlog_path);
    let mut index = hodei_boards_backlog::branch_view::build_branch_index(
        &index_root,
        &backlog_dir,
        &options,
        &config.statuses,
    );
    let working: Vec<hodei_boards_backlog::branch_view::BranchTask> = local
        .iter()
        .map(|task| {
            let last_modified = task
                .file_path
                .as_ref()
                .and_then(|path| std::fs::metadata(path).ok())
                .and_then(|metadata| metadata.modified().ok())
                .and_then(|moment| {
                    moment
                        .duration_since(std::time::UNIX_EPOCH)
                        .ok()
                        .map(|delta| delta.as_millis() as i64)
                })
                .unwrap_or_default();
            let path = task
                .file_path
                .as_ref()
                .map(|path| {
                    path.strip_prefix(&index_root).map_or_else(
                        |_| path.to_string_lossy().replace('\\', "/"),
                        |relative| relative.to_string_lossy().replace('\\', "/"),
                    )
                })
                .unwrap_or_default();
            hodei_boards_backlog::branch_view::BranchTask {
                id: task.id.clone(),
                title: task.title.clone(),
                status: task.status.clone(),
                kind: hodei_boards_backlog::branch_view::BranchTaskKind::Task,
                path,
                source: hodei_boards_backlog::branch_view::BranchSource {
                    kind: hodei_boards_backlog::branch_view::BranchSourceKind::WorkingCopy,
                    name: "working-copy".to_string(),
                    commit: String::new(),
                    committed_at: 0,
                },
                last_modified,
                created_date: task.created_date.clone(),
            }
        })
        .collect();
    hodei_boards_backlog::branch_view::merge_working_copy(
        &mut index,
        "",
        working,
        &config.statuses,
    );
    let other_branches = index
        .sources
        .iter()
        .filter(|source| {
            source.kind != hodei_boards_backlog::branch_view::BranchSourceKind::WorkingCopy
        })
        .count();
    let mut tasks = Vec::new();
    for winner in &index.tasks {
        let task = match winner.source.kind {
            hodei_boards_backlog::branch_view::BranchSourceKind::WorkingCopy => local
                .iter()
                .find(|task| {
                    hodei_boards_backlog::task::canonical_task_id(&task.id, &prefix)
                        == hodei_boards_backlog::task::canonical_task_id(&winner.id, &prefix)
                })
                .cloned(),
            _ => {
                let blob = std::process::Command::new("git")
                    .args(["cat-file", "blob"])
                    .arg(format!("{}:{}", winner.source.commit, winner.path))
                    .current_dir(&index_root)
                    .output()
                    .ok()
                    .filter(|output| output.status.success())
                    .and_then(|output| String::from_utf8(output.stdout).ok());
                blob.and_then(|content| hodei_boards_backlog::task::parse_task(&content, None).ok())
            }
        };
        if let Some(task) = task {
            tasks.push(task);
        }
    }
    let progress = if other_branches > 0 {
        // The snapshot wording follows the remote-operations setting:
        // with remotes disabled it scans local branches only.
        let loading = if config.remote_operations != Some(false) {
            "  Loading tasks from local and remote branches......"
        } else {
            "  Loading tasks from local branches......"
        };
        vec![
            loading.to_string(),
            format!("  Indexing {other_branches} other local branches......"),
            "  Applying latest task states from branch scans......".to_string(),
        ]
    } else {
        Vec::new()
    };
    Ok((tasks, progress))
}

fn run_board_export(args: &[String]) -> ExitCode {
    let mut positionals: Vec<String> = Vec::new();
    let mut force = false;
    let mut readme = false;
    let mut export_version: Option<String> = None;
    let mut index = 0;
    let mut after_separator = false;
    while index < args.len() {
        let arg = &args[index];
        if after_separator {
            positionals.push(arg.clone());
            index += 1;
            continue;
        }
        match arg.as_str() {
            "-h" | "--help" => {
                print!("Usage: hodei-boards board export [options] [filename]\n\nexport kanban board to markdown file\n\nOptions:\n  --force                     overwrite existing file without confirmation\n  --readme                    export to README.md with markers\n  --export-version <version>  version to include in the export\n  -h, --help                  display help for command\n");
                return ExitCode::SUCCESS;
            }
            "--" => after_separator = true,
            "--force" => force = true,
            "--readme" => readme = true,
            "--export-version" => {
                index += 1;
                match args.get(index) {
                    Some(value) => export_version = Some(value.clone()),
                    None => {
                        return export_option_error(
                            "option '--export-version <version>' argument missing",
                        )
                    }
                }
            }
            other if other.starts_with("--export-version=") => {
                export_version = Some(other["--export-version=".len()..].to_string());
            }
            other if other.starts_with('-') => {
                return export_option_error(&format!("unknown option '{other}'"));
            }
            other => positionals.push(other.to_string()),
        }
        index += 1;
    }
    if positionals.len() > 1 {
        return export_option_error(&format!(
            "too many arguments for 'export'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let filename = positionals.into_iter().next();
    let project = match ProjectContext::open_runtime(None) {
        Ok(project) => project,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(1);
        }
    };
    if let Some(warning) = duplicate_task_warning(&project) {
        eprintln!("{warning}");
        return ExitCode::from(1);
    }
    let (tasks, progress) = match load_board_export_tasks(&project) {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::from(1);
        }
    };
    println!("Loading tasks for export...");
    for line in &progress {
        println!("{line}");
    }
    println!("  Total tasks: {}...", tasks.len());
    let document = render_board_export_document(&project, &tasks);
    if readme {
        // Snapshot seam (src/readme.ts): refresh the marked board section
        // of README.md in the working directory, inserting it before
        // `## License` or appending it at the end.
        // --export-version only labels the section title; without it the
        // CLI version is used, like the snapshot.
        let version = export_version.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
        let timestamp = format_utc_seconds(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        );
        let section = readme_board_section(&project, &document, &version, &timestamp);
        let readme_path = std::env::current_dir()
            .unwrap_or_else(|_| project.root.clone())
            .join("README.md");
        let existing = std::fs::read_to_string(&readme_path).unwrap_or_default();
        let updated = update_readme_with_board(&existing, &section);
        if let Err(error) = std::fs::write(&readme_path, updated) {
            eprintln!("error: {error}");
            return ExitCode::from(1);
        }
        println!("Updated README.md with Kanban board.");
        return ExitCode::SUCCESS;
    }
    let output = filename.unwrap_or_else(|| "Backlog.md".to_string());
    let path = project.root.join(&output);
    if path.exists() && !force {
        // The snapshot readline prompt only reaches a terminal; on a pipe
        // the answer is still read, and EOF cancels silently.
        if std::io::stdin().is_terminal() {
            print!(
                "File \"{}\" already exists. Overwrite? (y/N): ",
                path.display()
            );
            let _ = std::io::stdout().flush();
        }
        let mut answer = String::new();
        match std::io::stdin().read_line(&mut answer) {
            Ok(0) => return ExitCode::SUCCESS,
            Ok(_) => {
                if !answer.to_lowercase().starts_with('y') {
                    println!("Export cancelled.");
                    return ExitCode::SUCCESS;
                }
            }
            Err(_) => return ExitCode::SUCCESS,
        }
    }
    if let Some(parent) = path.parent() {
        if let Err(error) = std::fs::create_dir_all(parent) {
            eprintln!("error: {error}");
            return ExitCode::from(1);
        }
    }
    if let Err(error) = std::fs::write(&path, &document) {
        eprintln!("error: {error}");
        return ExitCode::from(1);
    }
    println!("Exported board to {}", path.display());
    ExitCode::SUCCESS
}

/// Board section written into README.md by `--readme`, with the snapshot
/// title/subtitle/timestamp shape around the Markdown table.
fn readme_board_section(
    project: &ProjectContext,
    document: &str,
    version: &str,
    timestamp: &str,
) -> String {
    let table = document
        .split_once("\n\n")
        .map(|(_, rest)| rest.trim_end())
        .unwrap_or_else(|| document.trim_end());
    format!(
        "## 📊 {} Project Status ({})\n\nThis board was automatically generated by [Backlog.md](https://backlog.md)\n\nGenerated on: {}\n\n{}",
        project.config.project_name, version, timestamp, table
    )
}

/// Applies the snapshot README update rules (src/readme.ts): replace the
/// BOARD_START/BOARD_END span, else insert before `## License`, else
/// append the marked section at the end.
fn update_readme_with_board(existing: &str, section: &str) -> String {
    const BOARD_START: &str = "<!-- BOARD_START -->";
    const BOARD_END: &str = "<!-- BOARD_END -->";
    let start = existing.find(BOARD_START);
    let end = existing.find(BOARD_END);
    if let (Some(start), Some(end)) = (start, end) {
        let pre = &existing[..start + BOARD_START.len()];
        let post = &existing[end..];
        return format!("{pre}\n\n{section}\n\n{post}");
    }
    if let Some(license) = existing.find("## License") {
        let (pre, post) = existing.split_at(license);
        return format!("{pre}{BOARD_START}\n\n{section}\n\n{BOARD_END}\n\n{post}");
    }
    format!("{existing}\n\n{BOARD_START}\n\n{section}\n\n{BOARD_END}")
}

/// Help for the `board` command.
pub const BOARD_COMMAND_HELP: &str = "Usage: hodei-boards board [options]\n\nDisplay tasks in a Kanban board. On a terminal this opens the unified\ntask list/board view (Tab switches); on a pipe it prints the Markdown\nkanban board, like the snapshot.\n\nOptions:\n  -l, --layout <horizontal|vertical>  Board layout (default horizontal)\n  --vertical                          Vertical layout shortcut\n  -m, --milestones                    Group columns by milestone\n  -h, --help                          Display this help\n";

/// Parses a stored task timestamp to Unix seconds for board ordering.
/// Accepts the normalized shapes the store writes (`YYYY-MM-DD`,
/// `YYYY-MM-DDTHH:MM:SS[.fff]Z` and numeric offsets); anything else
/// sorts as the epoch, mirroring the snapshot reader's null date.
fn stored_timestamp_seconds(value: &str) -> i64 {
    let bytes = value.trim().as_bytes();
    let digits =
        |range: std::ops::Range<usize>| -> Option<i64> { value.get(range)?.parse::<i64>().ok() };
    let (Some(year), Some(month), Some(day)) = (digits(0..4), digits(5..7), digits(8..10)) else {
        return 0;
    };
    let mut hour = 0i64;
    let mut minute = 0i64;
    let mut second = 0i64;
    if bytes.len() >= 19 {
        hour = digits(11..13).unwrap_or(0);
        minute = digits(14..16).unwrap_or(0);
        second = digits(17..19).unwrap_or(0);
    }
    // Days from civil date (Howard Hinnant's algorithm).
    let adjusted_year = if month <= 2 { year - 1 } else { year };
    let era = if adjusted_year >= 0 {
        adjusted_year
    } else {
        adjusted_year - 399
    } / 400;
    let year_of_era = adjusted_year - era * 400;
    let shifted_month = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * shifted_month + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let mut instant = days * 86_400 + hour * 3_600 + minute * 60 + second;
    // Apply a trailing numeric offset (`+HH:MM` / `-HHMM`) when present.
    if let Some(sign_index) = value.rfind(['+', '-']) {
        if sign_index >= 19 {
            let sign = if value.as_bytes()[sign_index] == b'-' {
                -1i64
            } else {
                1i64
            };
            let offset = &value[sign_index + 1..];
            let offset_digits: String = offset.chars().filter(|ch| ch.is_ascii_digit()).collect();
            if offset_digits.len() >= 3 {
                let hours: i64 = offset_digits[..2].parse().unwrap_or(0);
                let minutes: i64 = offset_digits[2..4].parse().unwrap_or(0);
                instant -= sign * (hours * 3_600 + minutes * 60);
            }
        }
    }
    instant
}

/// Renders one board table cell with the snapshot shape: optional subtask
/// prefix, uppercase ID, `@assignee` list and `#label` list.
fn board_export_cell(task: &Task) -> String {
    let prefix = if task.parent_task_id.is_some() {
        "└─ "
    } else {
        ""
    };
    let assignees = if task.assignee.is_empty() {
        String::new()
    } else {
        let names: Vec<String> = task
            .assignee
            .iter()
            .map(|name| {
                if name.starts_with('@') {
                    name.clone()
                } else {
                    format!("@{name}")
                }
            })
            .collect();
        format!(" [{}]", names.join(", "))
    };
    let labels = if task.labels.is_empty() {
        String::new()
    } else {
        let tags: Vec<String> = task
            .labels
            .iter()
            .map(|label| format!("#{label}"))
            .collect();
        format!("<br>*{}*", tags.join(" "))
    };
    format!(
        "{prefix}**{}** - {}{}{}",
        task.id.to_uppercase(),
        task.title,
        assignees,
        labels
    )
}

/// Renders the export document (header plus Markdown table) exactly as the
/// snapshot `generateKanbanBoardWithMetadata` writes it to a file.
pub fn render_board_export_document(project: &ProjectContext, tasks: &[Task]) -> String {
    let config = &project.config;
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Status grouping follows `buildKanbanStatusGroups`: configured
    // statuses trimmed and deduplicated, tasks matched case-insensitively
    // to the first configured spelling, unknown statuses appended in
    // first-seen order, and blank-status tasks left out of the board.
    let mut canonical: Vec<(String, String)> = Vec::new();
    let mut ordered: Vec<String> = Vec::new();
    for status in &config.statuses {
        let trimmed = status.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !canonical
            .iter()
            .any(|(lower, _)| lower == &trimmed.to_lowercase())
        {
            canonical.push((trimmed.to_lowercase(), trimmed.to_string()));
        }
        if !ordered.iter().any(|seen| seen == trimmed) {
            ordered.push(trimmed.to_string());
        }
    }
    let mut columns: Vec<BoardColumn> = ordered
        .iter()
        .map(|status| BoardColumn {
            title: status.clone(),
            status: status.clone(),
            tasks: Vec::new(),
        })
        .collect();
    for task in tasks {
        let raw = task.status.trim();
        if raw.is_empty() {
            continue;
        }
        let name = canonical
            .iter()
            .find(|(lower, _)| lower == &raw.to_lowercase())
            .map_or_else(|| raw.to_string(), |(_, spelling)| spelling.clone());
        let index = match columns.iter().position(|column| column.title == name) {
            Some(index) => index,
            None => {
                columns.push(BoardColumn {
                    title: name.clone(),
                    status: name,
                    tasks: Vec::new(),
                });
                columns.len() - 1
            }
        };
        columns[index].tasks.push(task.clone());
    }
    // The snapshot Markdown export sorts each column by updated/created
    // date descending with ID descending as secondary (src/board.ts),
    // unlike the interactive board columns. Mirror that stated order;
    // with equal second-precision stamps the snapshot's async load makes
    // its own order unstable, recorded in the HDB-18 receipt.
    let by_id: std::collections::HashMap<&str, &Task> =
        tasks.iter().map(|task| (task.id.as_str(), task)).collect();
    for column in &mut columns {
        column.tasks.sort_by(|a, b| {
            let date_of = |t: &Task| {
                stored_timestamp_seconds(t.updated_date.as_deref().unwrap_or(&t.created_date))
            };
            date_of(b)
                .cmp(&date_of(a))
                .then_with(|| compare_task_ids(&b.id, &a.id))
        });
        // Subtasks sharing their parent's status nest directly under the
        // parent, depth-first; other subtasks stay top-level rows.
        let mut children: std::collections::HashMap<String, Vec<Task>> =
            std::collections::HashMap::new();
        let mut top: Vec<Task> = Vec::new();
        for task in column.tasks.drain(..) {
            let grouped = task.parent_task_id.as_ref().and_then(|parent_id| {
                by_id.get(parent_id.as_str()).and_then(|parent| {
                    if parent.status == task.status {
                        Some(parent.id.clone())
                    } else {
                        None
                    }
                })
            });
            match grouped {
                Some(parent_id) => children.entry(parent_id).or_default().push(task),
                None => top.push(task),
            }
        }
        let mut ordered_tasks: Vec<Task> = Vec::new();
        let mut emitted: Vec<String> = Vec::new();
        fn push_with_children(
            task: &Task,
            children: &std::collections::HashMap<String, Vec<Task>>,
            ordered: &mut Vec<Task>,
            emitted: &mut Vec<String>,
        ) {
            if emitted.contains(&task.id) {
                return;
            }
            emitted.push(task.id.clone());
            ordered.push(task.clone());
            if let Some(subtasks) = children.get(&task.id) {
                for subtask in subtasks {
                    push_with_children(subtask, children, ordered, emitted);
                }
            }
        }
        for task in &top {
            push_with_children(task, &children, &mut ordered_tasks, &mut emitted);
        }
        column.tasks = ordered_tasks;
    }
    let mut out = String::new();
    out.push_str("# Kanban Board Export (powered by Backlog.md)\n");
    out.push_str(&format!("Generated on: {}\n", format_utc_seconds(seconds)));
    out.push_str(&format!("Project: {}\n\n", config.project_name));
    if columns.is_empty() {
        out.push_str("No tasks found.");
        return out;
    }
    let header: Vec<String> = columns
        .iter()
        .map(|c| {
            if c.title.is_empty() {
                "No Status".to_string()
            } else {
                c.title.clone()
            }
        })
        .collect();
    out.push_str(&format!("| {} |\n", header.join(" | ")));
    out.push_str(&format!("| {} |\n", vec!["---"; header.len()].join(" | ")));
    let height = columns.iter().map(|c| c.tasks.len()).max().unwrap_or(0);
    if height == 0 {
        out.push_str("\nNo tasks found.\n");
    } else {
        for row in 0..height {
            let cells: Vec<String> = columns
                .iter()
                .map(|c| match c.tasks.get(row) {
                    Some(task) => board_export_cell(task),
                    None => String::new(),
                })
                .collect();
            out.push_str(&format!("| {} |\n", cells.join(" | ")));
        }
    }
    out
}

/// Renders the pipe-mode Markdown board (the snapshot export shape).
/// The snapshot prints the document with a trailing newline of its own.
pub fn render_board_markdown(project: &ProjectContext, tasks: &[Task]) -> String {
    format!(
        "Loading tasks...\n{}\n",
        render_board_export_document(project, tasks)
    )
}

/// One board column: a status lane, or a milestone group in milestone mode.
#[derive(Debug, Clone)]
pub struct BoardColumn {
    /// Column title (status or milestone).
    pub title: String,
    /// Lane key written back on move (empty in milestone grouping display).
    pub status: String,
    /// Tasks of the lane in list order.
    pub tasks: Vec<Task>,
}

/// Column order of the snapshot board: ordinal first (tasks with ordinal
/// before those without, ascending), ID ascending — descending in
/// completed lanes.
fn column_order(tasks: &mut Vec<Task>, completed: bool) {
    tasks.sort_by(|a, b| match (a.ordinal, b.ordinal) {
        (Some(x), Some(y)) if x != y => x.cmp(&y),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        _ => {
            if completed {
                compare_task_ids(&b.id, &a.id)
            } else {
                compare_task_ids(&a.id, &b.id)
            }
        }
    });
}

/// Groups tasks into board columns in configured status order, appending
/// lanes for statuses that only appear on tasks.
pub fn board_columns(tasks: &[Task], config: &BacklogConfig, milestones: bool) -> Vec<BoardColumn> {
    let ordered = sort_for_list(tasks, None, config);
    if milestones {
        let mut titles: Vec<String> = Vec::new();
        for task in &ordered {
            let key = task.milestone.clone().unwrap_or_default();
            if !titles.contains(&key) {
                titles.push(key);
            }
        }
        return titles
            .into_iter()
            .map(|key| {
                let label = if key.is_empty() {
                    "No milestone".to_string()
                } else {
                    key.clone()
                };
                BoardColumn {
                    status: key.clone(),
                    title: label,
                    tasks: ordered
                        .iter()
                        .filter(|t| t.milestone.clone().unwrap_or_default() == key)
                        .cloned()
                        .collect(),
                }
            })
            .collect();
    }
    let mut columns: Vec<BoardColumn> = config
        .statuses
        .iter()
        .map(|status| BoardColumn {
            title: status.clone(),
            status: status.clone(),
            tasks: Vec::new(),
        })
        .collect();
    for task in ordered {
        let index = columns
            .iter()
            .position(|c| c.status.eq_ignore_ascii_case(&task.status))
            .unwrap_or_else(|| {
                columns.push(BoardColumn {
                    title: task.status.clone(),
                    status: task.status.clone(),
                    tasks: Vec::new(),
                });
                columns.len() - 1
            });
        columns[index].tasks.push(task);
    }
    for column in &mut columns {
        let completed = is_terminal_status(&column.status, config);
        column_order(&mut column.tasks, completed);
    }
    columns
}

/// Active list/board filters; an unset filter contributes no check.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TuiFilters {
    /// Free-text search over id, title and labels.
    pub search: String,
    /// Status filter, when set.
    pub status: Option<String>,
    /// Priority filter, when set.
    pub priority: Option<String>,
    /// Task type filter, when set.
    pub task_type: Option<String>,
    /// Unassigned-only toggle.
    pub unassigned: bool,
    /// Milestone filter (title or key), when set.
    pub milestone: Option<String>,
    /// Label filter, when set.
    pub label: Option<String>,
}

impl TuiFilters {
    /// Whether any filter restricts the set.
    pub fn is_active(&self) -> bool {
        !self.search.trim().is_empty()
            || self.status.is_some()
            || self.priority.is_some()
            || self.task_type.is_some()
            || self.unassigned
            || self.milestone.is_some()
            || self.label.is_some()
    }

    /// Applies every active filter, preserving the input order.
    pub fn apply(&self, tasks: &[Task]) -> Vec<Task> {
        let query = self.search.trim().to_lowercase();
        tasks
            .iter()
            .filter(|task| {
                if self.unassigned && !task.assignee.is_empty() {
                    return false;
                }
                if let Some(status) = &self.status {
                    if !task.status.eq_ignore_ascii_case(status) {
                        return false;
                    }
                }
                if let Some(priority) = &self.priority {
                    if !task
                        .priority
                        .as_deref()
                        .is_some_and(|v| v.eq_ignore_ascii_case(priority))
                    {
                        return false;
                    }
                }
                if let Some(task_type) = &self.task_type {
                    if !task
                        .task_type
                        .as_deref()
                        .is_some_and(|v| v.eq_ignore_ascii_case(task_type))
                    {
                        return false;
                    }
                }
                if let Some(milestone) = &self.milestone {
                    let own = task.milestone.clone().unwrap_or_default();
                    if !own.eq_ignore_ascii_case(milestone.trim()) {
                        return false;
                    }
                }
                if let Some(label) = &self.label {
                    if !task
                        .labels
                        .iter()
                        .any(|v| v.eq_ignore_ascii_case(label.trim()))
                    {
                        return false;
                    }
                }
                if !query.is_empty() {
                    let haystack = format!("{} {} {}", task.id, task.title, task.labels.join(" "))
                        .to_lowercase();
                    if !query.split_whitespace().all(|term| haystack.contains(term)) {
                        return false;
                    }
                }
                true
            })
            .cloned()
            .collect()
    }

    /// One-line summary for the footer filter indicator.
    pub fn summary(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.search.trim().is_empty() {
            parts.push(format!("search:{}", self.search.trim()));
        }
        if let Some(s) = &self.status {
            parts.push(format!("status:{s}"));
        }
        if let Some(p) = &self.priority {
            parts.push(format!("priority:{p}"));
        }
        if let Some(t) = &self.task_type {
            parts.push(format!("type:{t}"));
        }
        if self.unassigned {
            parts.push("unassigned".to_string());
        }
        if let Some(m) = &self.milestone {
            parts.push(format!("milestone:{m}"));
        }
        if let Some(l) = &self.label {
            parts.push(format!("label:{l}"));
        }
        parts.join(" ")
    }
}

/// Advances a cyclic filter value: unset -> first -> ... -> unset.
pub fn cycle_filter(current: &Option<String>, values: &[String]) -> Option<String> {
    if values.is_empty() {
        return None;
    }
    match current {
        None => Some(values[0].clone()),
        Some(value) => {
            let index = values.iter().position(|v| v == value);
            match index {
                Some(i) if i + 1 < values.len() => Some(values[i + 1].clone()),
                _ => None,
            }
        }
    }
}

/// `(checked, total)` for a checklist.
pub fn checklist_progress(items: &[hodei_boards_backlog::task::ChecklistItem]) -> (usize, usize) {
    (
        items.iter().filter(|item| item.checked).count(),
        items.len(),
    )
}

/// Progress label such as `AC 2/3 · DoD 1/2`, empty when both are absent.
pub fn progress_label(task: &Task) -> String {
    let (ac_done, ac_total) = checklist_progress(&task.acceptance_criteria_items);
    let (dod_done, dod_total) = checklist_progress(&task.definition_of_done_items);
    let mut parts: Vec<String> = Vec::new();
    if ac_total > 0 {
        parts.push(format!("AC {ac_done}/{ac_total}"));
    }
    if dod_total > 0 {
        parts.push(format!("DoD {dod_done}/{dod_total}"));
    }
    parts.join(" · ")
}

/// Builds the detail screen lines for one task (pure; unit-tested).
pub fn detail_lines(task: &Task, _config: &BacklogConfig) -> Vec<String> {
    let mut lines: Vec<String> = vec![
        format!("{} — {}", task.id, task.title),
        String::new(),
        format!("Status:     {}", task.status),
    ];
    if let Some(priority) = &task.priority {
        lines.push(format!("Priority:   {priority}"));
    }
    if let Some(task_type) = &task.task_type {
        lines.push(format!("Type:       {task_type}"));
    }
    if !task.assignee.is_empty() {
        lines.push(format!("Assignee:   {}", task.assignee.join(", ")));
    }
    if !task.labels.is_empty() {
        lines.push(format!("Labels:     {}", task.labels.join(", ")));
    }
    if let Some(milestone) = &task.milestone {
        lines.push(format!("Milestone:  {milestone}"));
    }
    if let Some(due) = &task.due_date {
        lines.push(format!("Due:        {due}"));
    }
    let progress = progress_label(task);
    if !progress.is_empty() {
        lines.push(format!("Progress:   {progress}"));
    }
    let section = |title: &str, body: &str, lines: &mut Vec<String>| {
        let body = body.trim();
        if !body.is_empty() {
            lines.push(String::new());
            lines.push(title.to_string());
            for line in body.lines() {
                lines.push(line.to_string());
            }
        }
    };
    section("Description", &task.description, &mut lines);
    if !task.acceptance_criteria_items.is_empty() {
        lines.push(String::new());
        lines.push("Acceptance Criteria".to_string());
        for item in &task.acceptance_criteria_items {
            let mark = if item.checked { "[x]" } else { "[ ]" };
            lines.push(format!("{mark} {}", item.text));
        }
    }
    if !task.definition_of_done_items.is_empty() {
        lines.push(String::new());
        lines.push("Definition of Done".to_string());
        for item in &task.definition_of_done_items {
            let mark = if item.checked { "[x]" } else { "[ ]" };
            lines.push(format!("{mark} {}", item.text));
        }
    }
    if let Some(plan) = &task.implementation_plan {
        section("Implementation Plan", plan, &mut lines);
    }
    if let Some(notes) = &task.implementation_notes {
        section("Implementation Notes", notes, &mut lines);
    }
    if let Some(summary) = &task.final_summary {
        section("Final Summary", summary, &mut lines);
    }
    if !task.subtasks.is_empty() {
        lines.push(String::new());
        lines.push(format!("Subtasks:   {}", task.subtasks.join(", ")));
    }
    if !task.dependencies.is_empty() {
        lines.push(format!("Depends on: {}", task.dependencies.join(", ")));
    }
    if !task.documentation.is_empty() {
        lines.push(String::new());
        lines.push("Documentation".to_string());
        for doc in &task.documentation {
            lines.push(format!("  {doc}"));
        }
    }
    if !task.references.is_empty() {
        lines.push(String::new());
        lines.push("References".to_string());
        for reference in &task.references {
            lines.push(format!("  {reference}"));
        }
    }
    if !task.questions.is_empty() {
        lines.push(String::new());
        lines.push("Questions & Answers".to_string());
        for question in &task.questions {
            lines.push(format!("  {}. {}", question.index, question.body));
            match &question.answer {
                Some(answer) => lines.push(format!("     Answer: {}", answer.body)),
                None => lines.push("     (unanswered)".to_string()),
            }
            if let Some(decision_id) = &question.decision_id {
                lines.push(format!("     Decision: {decision_id}"));
            }
        }
    }
    lines
}

/// Which top-level surface is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    /// Task list.
    List,
    /// Kanban board.
    Board,
    /// Single-task detail.
    Detail,
    /// New-task composer.
    Composer,
    /// Help overlay (returns to the previous view).
    Help,
    /// Project overview statistics (read-only).
    Overview,
    /// Record family list (documents, decisions, drafts, milestones,
    /// questions, or a menu of families / workspace actions).
    Records,
    /// Single record detail.
    RecordDetail,
    /// Context capsule of the active task (HDB-30).
    Context,
    /// My Work list of the shell actor (HDB-39).
    MyWork,
    /// Detail of one My Work item (HDB-39).
    MyWorkDetail,
}

/// Record families reachable from the records surfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordFamily {
    /// Project or workspace documents.
    Documents,
    /// Project or workspace decisions.
    Decisions,
    /// Draft tasks of the project.
    Drafts,
    /// Project milestones.
    Milestones,
    /// Tasks carrying questions.
    Questions,
}

impl RecordFamily {
    /// Display label used in titles and menus.
    pub fn label(self) -> &'static str {
        match self {
            RecordFamily::Documents => "Documents",
            RecordFamily::Decisions => "Decisions",
            RecordFamily::Drafts => "Drafts",
            RecordFamily::Milestones => "Milestones",
            RecordFamily::Questions => "Questions",
        }
    }
}

/// Where a record lives; writes always use the scope captured in the
/// record, never whatever scope happens to be visible (AC3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecordSource {
    /// Records owned by the opened project.
    Project,
    /// Records owned by the workspace at this manifest path.
    Workspace(PathBuf),
}

/// Menu action bound to a synthetic record row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuAction {
    /// Open a record family in the captured scope.
    OpenFamily(RecordFamily, RecordSource),
    /// Open the overview.
    Overview,
    /// Create a workspace record of this family.
    CreateWorkspace(RecordFamily, PathBuf),
    /// Start moving a project decision into the workspace.
    MoveProjectDecision(PathBuf),
    /// Pick a source project for the move flow (key, absolute path).
    PickProject(String, PathBuf),
    /// Pick a decision of the chosen project for the move flow.
    PickDecision {
        /// Workspace manifest.
        manifest: PathBuf,
        /// Source project key.
        key: String,
        /// Source project path.
        path: PathBuf,
        /// Decision id.
        decision_id: String,
        /// Decision title for the confirmation prompt.
        title: String,
    },
    /// Leave the records surface.
    Back,
}

/// One row of a records list, with its detail lines pre-rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordItem {
    /// Record id (selector written to the CLI use cases).
    pub id: String,
    /// Row label.
    pub title: String,
    /// Extra meta shown after the title (status, dates).
    pub meta: String,
    /// Archived records are readonly, like the snapshot browser.
    pub archived: bool,
    /// File backing the record, for the editor hand-off.
    pub path: Option<PathBuf>,
    /// Scope captured when the row was loaded.
    pub source: RecordSource,
    /// Detail lines shown on Enter.
    pub detail: Vec<String>,
    /// Menu action for synthetic rows (menus and pickers).
    pub menu: Option<MenuAction>,
}

impl RecordItem {
    fn menu_row(title: &str, action: MenuAction, source: RecordSource) -> Self {
        RecordItem {
            id: String::new(),
            title: title.to_string(),
            meta: String::new(),
            archived: false,
            path: None,
            source,
            detail: Vec::new(),
            menu: Some(action),
        }
    }
}

/// Pending workspace decision move awaiting confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingMove {
    /// Workspace manifest.
    pub manifest: PathBuf,
    /// Source project key.
    pub key: String,
    /// Source project path.
    pub path: PathBuf,
    /// Decision id to move.
    pub decision_id: String,
    /// Decision title for the prompt.
    pub title: String,
}

/// Board arrangement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoardLayout {
    /// Columns side by side.
    Horizontal,
    /// Columns stacked vertically.
    Vertical,
}

/// Where a fresh TUI session starts.
#[derive(Debug, Clone)]
pub enum Entry {
    /// Task list, optionally preselecting a task id.
    List {
        /// Task to select initially, when present in the set.
        selected_id: Option<String>,
    },
    /// Kanban board.
    Board {
        /// Start in vertical layout.
        layout_vertical: bool,
        /// Group columns by milestone.
        milestones: bool,
    },
    /// Detail of one task, returning to the list on close.
    Detail {
        /// Task to show.
        task_id: String,
    },
    /// Project overview statistics.
    Overview,
    /// Records menu/list for one family in the opened project.
    Records {
        /// Family to list first.
        family: RecordFamily,
    },
    /// My Work list for one local actor (HDB-39).
    MyWork {
        /// Acting principal the work roles are projected for.
        actor: String,
    },
    /// Workspace records browser menu for this manifest.
    WorkspaceBrowse {
        /// Absolute workspace manifest path.
        manifest: PathBuf,
        /// Manifest load error shown as a recoverable message, if any.
        load_error: Option<String>,
    },
}

/// In-flight board move: a grabbed task plus recruited neighbours and the
/// target slot. The target index counts rows of the target column without
/// the move set, matching the snapshot ghost rendering.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MoveOp {
    /// Grabbed task id.
    pub grabbed_id: String,
    /// Whole move set, grabbed first.
    pub selected_ids: Vec<String>,
    /// Target column index.
    pub target_col: usize,
    /// Insertion index inside the target column (set excluded).
    pub target_index: usize,
    /// Recruitment highlight task id, when walking with Shift+arrows.
    pub highlight_id: Option<String>,
}

/// Composer form state. Field order mirrors the snapshot composer:
/// title, description, due date, status, type, priority, and project
/// (only when the project configures project names).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composer {
    /// Title being typed.
    pub title: String,
    /// Description being typed.
    pub description: String,
    /// Due date being typed (YYYY-MM-DD).
    pub due_date: String,
    /// Chosen status.
    pub status: Option<String>,
    /// Chosen task type.
    pub task_type: Option<String>,
    /// Chosen priority.
    pub priority: Option<String>,
    /// Chosen project.
    pub project: Option<String>,
    /// Focused field row (0 title, 1 description, 2 due date, 3 status,
    /// 4 type, 5 priority, 6 project when configured).
    pub field: usize,
}

impl Composer {
    /// Empty form focused on the title.
    pub fn new() -> Self {
        Composer {
            title: String::new(),
            description: String::new(),
            due_date: String::new(),
            status: None,
            task_type: None,
            priority: None,
            project: None,
            field: 0,
        }
    }
}

/// Focus index of the composer Create-task button: one past the last
/// selector field (6 without configured projects, 7 with project).
fn composer_button_field(config: &BacklogConfig) -> usize {
    if composer_has_project(config) {
        7
    } else {
        6
    }
}

/// Whether the composer exposes the project selector for this config.
fn composer_has_project(config: &BacklogConfig) -> bool {
    config
        .projects
        .as_ref()
        .is_some_and(|projects| projects.iter().any(|p| !p.trim().is_empty()))
}

/// Full TUI state. Pure transitions live here so unit tests can drive keys
/// without a terminal; effects run in [`run_app`].
#[derive(Debug)]
pub struct App {
    /// Current surface.
    pub(crate) view: View,
    /// View restored after help/detail closes.
    pub(crate) return_view: View,
    /// All tasks as last loaded (unfiltered).
    pub tasks: Vec<Task>,
    /// Active filters.
    pub filters: TuiFilters,
    /// Selected index into the filtered list.
    pub selected: usize,
    /// Focused board column.
    pub board_col: usize,
    /// Selected row per board column (kept parallel to columns).
    pub board_rows: Vec<usize>,
    /// Board arrangement.
    pub layout: BoardLayout,
    /// Milestone grouping toggle.
    pub milestones: bool,
    /// Hide empty board columns toggle.
    pub hide_empty: bool,
    /// Detail scroll offset in lines.
    pub detail_scroll: u16,
    /// Transient footer message (errors, copies, move results).
    pub message: Option<String>,
    /// In-flight move operation.
    pub move_op: Option<MoveOp>,
    /// Composer form, when open.
    pub composer: Option<Composer>,
    /// Search input active (typing edits `filters.search`).
    pub searching: bool,
    /// Filter-focus mode active (f key): arrows choose/cycle slots.
    pub filter_focus: bool,
    /// Focused filter slot while filter-focus is active.
    pub filter_slot: usize,
    /// Last rendered list row areas for mouse hit-testing.
    pub row_areas: Vec<(Rect, String)>,
    /// Rows of the records surface as last loaded.
    pub records: Vec<RecordItem>,
    /// Family currently listed, when the records surface shows records.
    pub record_family: Option<RecordFamily>,
    /// Selected index into the visible records.
    pub record_selected: usize,
    /// Scroll offset of overview / record detail.
    pub text_scroll: u16,
    /// Title being typed for a workspace record create, when pending.
    pub pending_create: Option<(RecordFamily, PathBuf, String)>,
    /// Workspace decision move awaiting y/n confirmation.
    pub pending_move: Option<PendingMove>,
    /// Draft count captured at load time for the overview.
    pub overview_drafts: usize,
    /// Whether the overview is the root surface (Esc quits, like the
    /// snapshot standalone overview screen).
    pub overview_is_root: bool,
    /// Surface restored when the records menu closes (set only when the
    /// menu is opened from outside the records surfaces).
    pub records_return: View,
    /// Plain-text rendering of the loaded context capsule (HDB-30).
    pub context_plain: Option<String>,
    /// Task identifier whose context capsule is shown.
    pub context_task_id: String,
    /// Shell actor whose My Work is shown (HDB-39).
    pub work_actor: String,
    /// Rows of the My Work list as last loaded (HDB-39).
    pub work_rows: Vec<crate::work_experience::WorkItemOut>,
    /// Keyboard focus and bulk marks of the My Work list,
    /// driven by the shared core `FocusList` rules (HDB-39).
    pub work_focus: hodei_boards_core::FocusList,
    /// Surface restored when My Work closes.
    pub work_return_view: View,
}

/// Side effect requested by a key transition, executed by the event loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Nothing further.
    None,
    /// Leave the TUI and restore the terminal.
    Quit,
    /// Open the external editor on this task id.
    OpenEditor(String),
    /// Copy this text (task id) to the clipboard.
    CopyText(String),
}

/// Opens a TUI session for an already-open project.
pub fn run_list(project: ProjectContext, selected_id: Option<String>) -> Result<(), String> {
    run_app(project, Entry::List { selected_id })
}

/// Opens a TUI detail session for one task.
pub fn run_detail(project: ProjectContext, task_id: String) -> Result<(), String> {
    run_app(project, Entry::Detail { task_id })
}

/// Opens the project overview TUI (`backlog overview` on a terminal).
pub fn run_overview(project: ProjectContext) -> Result<(), String> {
    run_app(project, Entry::Overview)
}

/// Opens the records surface for a family of the opened project.
pub fn run_records(project: ProjectContext, family: RecordFamily) -> Result<(), String> {
    run_app(project, Entry::Records { family })
}

/// Opens the My Work surface for one local actor (HDB-39).
pub fn run_my_work(project: ProjectContext, actor: String) -> Result<(), String> {
    run_app(project, Entry::MyWork { actor })
}

/// Opens the workspace records browser for an absolute manifest path.
/// The caller resolves the manifest; an unreadable manifest surfaces as
/// a recoverable message inside the browser, like the snapshot.
pub fn run_workspace_browse(manifest: PathBuf) -> Result<(), String> {
    let (project, load_error) = workspace_records_project(&manifest);
    run_app(
        project,
        Entry::WorkspaceBrowse {
            manifest,
            load_error,
        },
    )
}

/// Synthetic project bound to a workspace records store, mirroring the
/// CLI workspace context: configuration is irrelevant for record rows.
/// An unreadable manifest yields a dummy context plus the load error so
/// the browser can start and report it as a recoverable message.
pub fn workspace_records_project(manifest: &PathBuf) -> (ProjectContext, Option<String>) {
    use hodei_boards_backlog::project::ConfigLocation;
    match hodei_boards_backlog::workspace::workspace_record_location(manifest) {
        Ok(location) => (
            ProjectContext {
                root: location.root.clone(),
                backlog_dir_name: location.records_directory.clone(),
                backlog_path: location.root.join(&location.records_directory),
                config_path: manifest.clone(),
                config_source: ConfigLocation::Folder,
                config: BacklogConfig::default(),
                config_written: false,
                checkout: None,
            },
            None,
        ),
        Err(message) => {
            let root = manifest
                .parent()
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            (
                ProjectContext {
                    backlog_path: root.join("backlog"),
                    root,
                    backlog_dir_name: "backlog".to_string(),
                    config_path: manifest.clone(),
                    config_source: ConfigLocation::Folder,
                    config: BacklogConfig::default(),
                    config_written: false,
                    checkout: None,
                },
                Some(message),
            )
        }
    }
}

impl App {
    /// Fresh state over a loaded task set.
    pub fn new(tasks: Vec<Task>, _config: &BacklogConfig, entry: &Entry) -> Self {
        let (view, selected_id) = match entry {
            Entry::List { selected_id } => (View::List, selected_id.clone()),
            Entry::Board { .. } => (View::Board, None),
            Entry::Detail { task_id } => (View::Detail, Some(task_id.clone())),
            Entry::Overview => (View::Overview, None),
            Entry::Records { .. } => (View::Records, None),
            Entry::WorkspaceBrowse { .. } => (View::Records, None),
            Entry::MyWork { .. } => (View::MyWork, None),
        };
        let mut app = App {
            view,
            return_view: View::List,
            tasks,
            filters: TuiFilters::default(),
            selected: 0,
            board_col: 0,
            board_rows: Vec::new(),
            layout: match entry {
                Entry::Board {
                    layout_vertical: true,
                    ..
                } => BoardLayout::Vertical,
                _ => BoardLayout::Horizontal,
            },
            milestones: matches!(
                entry,
                Entry::Board {
                    milestones: true,
                    ..
                }
            ),
            hide_empty: _config.hide_empty_columns.unwrap_or(false),
            detail_scroll: 0,
            message: None,
            move_op: None,
            composer: None,
            searching: false,
            filter_focus: false,
            filter_slot: 0,
            row_areas: Vec::new(),
            records: Vec::new(),
            record_family: None,
            record_selected: 0,
            text_scroll: 0,
            pending_create: None,
            pending_move: None,
            overview_drafts: 0,
            overview_is_root: matches!(entry, Entry::Overview),
            records_return: View::List,
            context_plain: None,
            context_task_id: String::new(),
            work_actor: match entry {
                Entry::MyWork { actor } => actor.clone(),
                _ => String::new(),
            },
            work_rows: Vec::new(),
            work_focus: hodei_boards_core::FocusList::new_loading(),
            work_return_view: View::List,
        };
        if let Some(id) = selected_id {
            if let Some(index) = app.visible_tasks().iter().position(|t| t.id == id) {
                app.selected = index;
            }
        }
        app.sync_board_rows(_config);
        app
    }

    /// Tasks shown in list/detail surfaces: filtered, in list order.
    pub fn visible_tasks(&self) -> Vec<Task> {
        self.tasks.clone()
    }

    /// Filtered tasks in display order (needs config for ordering).
    pub fn display_tasks(&self, config: &BacklogConfig) -> Vec<Task> {
        sort_for_list(&self.filters.apply(&self.tasks), None, config)
    }

    /// Board columns for the current grouping and visibility toggles.
    pub fn columns(&self, config: &BacklogConfig) -> Vec<BoardColumn> {
        let filtered = self.filters.apply(&self.tasks);
        let mut columns = board_columns(&filtered, config, self.milestones);
        if self.hide_empty {
            columns.retain(|c| !c.tasks.is_empty());
            if columns.is_empty() {
                columns = board_columns(&filtered, config, self.milestones);
            }
        }
        columns
    }

    fn sync_board_rows(&self, config: &BacklogConfig) {
        // Row memory is rebuilt lazily by the board renderer; nothing to do.
        let _ = config;
    }

    /// Currently selected task in the list surface.
    pub fn selected_task(&self, config: &BacklogConfig) -> Option<Task> {
        self.display_tasks(config).get(self.selected).cloned()
    }

    /// Currently selected task in the board surface.
    pub fn board_task(&self, config: &BacklogConfig) -> Option<Task> {
        let columns = self.columns(config);
        let column = columns.get(self.board_col)?;
        let row = self.board_rows.get(self.board_col).copied().unwrap_or(0);
        column.tasks.get(row).cloned()
    }

    /// Active task for actions, per surface.
    pub fn active_task(&self, config: &BacklogConfig) -> Option<Task> {
        match self.view {
            View::Board => self.board_task(config),
            _ => self.selected_task(config),
        }
    }

    /// Whether a write is pending (open composer, create title, or move
    /// confirmation). Scope changes are refused while one is pending so
    /// the write can never land in another project or workspace (AC3).
    pub fn pending_write(&self) -> bool {
        self.composer.is_some() || self.pending_create.is_some() || self.pending_move.is_some()
    }

    /// Records visible under the active records search text.
    pub fn visible_records(&self) -> Vec<RecordItem> {
        let query = self.filters.search.trim().to_lowercase();
        if query.is_empty() {
            return self.records.clone();
        }
        self.records
            .iter()
            .filter(|item| {
                let haystack = format!("{} {} {}", item.id, item.title, item.meta).to_lowercase();
                query.split_whitespace().all(|term| haystack.contains(term))
            })
            .cloned()
            .collect()
    }

    /// Currently selected record row, if any.
    pub fn selected_record(&self) -> Option<RecordItem> {
        self.visible_records().get(self.record_selected).cloned()
    }

    /// Replaces the My Work rows and drives the shared core
    /// focus list to the ready (or empty) state (HDB-39).
    pub fn set_work_rows(&mut self, rows: Vec<crate::work_experience::WorkItemOut>) {
        let ids: Vec<String> = rows.iter().map(|row| row.item.task_id.clone()).collect();
        self.work_rows = rows;
        self.work_focus.set_ready(ids);
    }

    /// Currently focused My Work row, if any.
    pub fn selected_work_item(&self) -> Option<crate::work_experience::WorkItemOut> {
        let id = self.work_focus.focused_id()?;
        self.work_rows
            .iter()
            .find(|row| row.item.task_id == id)
            .cloned()
    }

    /// Opens My Work for `actor`, requesting a fresh load through
    /// the shared use case (HDB-39).
    pub fn open_my_work(&mut self, actor: String) -> Effect {
        self.work_return_view = View::List;
        self.work_actor = actor.clone();
        self.work_rows.clear();
        self.work_focus.set_loading();
        self.view = View::MyWork;
        self.message = None;
        Effect::LoadMyWork(actor)
    }

    /// Replaces the records rows and keeps the selection in range.
    pub fn set_records(&mut self, items: Vec<RecordItem>, family: Option<RecordFamily>) {
        self.records = items;
        self.record_family = family;
        self.record_selected = 0;
        self.text_scroll = 0;
        self.searching = false;
        self.filters.search.clear();
        self.view = View::Records;
    }

    /// Project records menu (families plus overview and back).
    pub fn records_menu(&self) -> Vec<RecordItem> {
        let source = RecordSource::Project;
        let mut items: Vec<RecordItem> = [
            RecordFamily::Documents,
            RecordFamily::Decisions,
            RecordFamily::Drafts,
            RecordFamily::Milestones,
            RecordFamily::Questions,
        ]
        .iter()
        .map(|family| {
            RecordItem::menu_row(
                family.label(),
                MenuAction::OpenFamily(*family, source.clone()),
                source.clone(),
            )
        })
        .collect();
        items.push(RecordItem::menu_row(
            "Overview",
            MenuAction::Overview,
            source.clone(),
        ));
        items.push(RecordItem::menu_row("Back", MenuAction::Back, source));
        items
    }

    /// Workspace records menu, mirroring the snapshot row order.
    pub fn workspace_menu(manifest: &PathBuf) -> Vec<RecordItem> {
        let source = RecordSource::Workspace(manifest.clone());
        vec![
            RecordItem::menu_row(
                "Documents",
                MenuAction::OpenFamily(RecordFamily::Documents, source.clone()),
                source.clone(),
            ),
            RecordItem::menu_row(
                "Decisions",
                MenuAction::OpenFamily(RecordFamily::Decisions, source.clone()),
                source.clone(),
            ),
            RecordItem::menu_row(
                "Create a document",
                MenuAction::CreateWorkspace(RecordFamily::Documents, manifest.clone()),
                source.clone(),
            ),
            RecordItem::menu_row(
                "Create a decision",
                MenuAction::CreateWorkspace(RecordFamily::Decisions, manifest.clone()),
                source.clone(),
            ),
            RecordItem::menu_row(
                "Move a project decision to the workspace",
                MenuAction::MoveProjectDecision(manifest.clone()),
                source.clone(),
            ),
            RecordItem::menu_row("Quit", MenuAction::Back, source),
        ]
    }

    /// Opens the records menu, or refuses while a write is pending.
    pub fn open_records_menu(&mut self) -> bool {
        if self.pending_write() {
            self.message =
                Some("Finish or cancel the pending write before switching scope.".into());
            return false;
        }
        if self.view != View::Records && self.view != View::RecordDetail {
            self.return_view = match self.view {
                View::Board => View::Board,
                View::Detail | View::Context => View::Detail,
                _ => View::List,
            };
            self.records_return = self.return_view;
        }
        let items = self.records_menu();
        self.set_records(items, None);
        self.message = None;
        true
    }

    /// Opens the overview, or refuses while a write is pending.
    pub fn open_overview(&mut self) -> bool {
        if self.pending_write() {
            self.message =
                Some("Finish or cancel the pending write before switching scope.".into());
            return false;
        }
        if self.view != View::Records
            && self.view != View::RecordDetail
            && self.view != View::Overview
        {
            self.return_view = match self.view {
                View::Board => View::Board,
                View::Detail | View::Context => View::Detail,
                _ => View::List,
            };
            self.records_return = self.return_view;
        }
        self.view = View::Overview;
        self.text_scroll = 0;
        self.message = None;
        true
    }

    fn move_record_selection(&mut self, delta: i64) {
        let len = self.visible_records().len() as i64;
        if len == 0 {
            self.record_selected = 0;
            return;
        }
        let next = (self.record_selected as i64 + delta).clamp(0, len - 1);
        self.record_selected = next as usize;
        self.message = None;
    }

    fn clamp_record_selected(&mut self) {
        let len = self.visible_records().len();
        if len == 0 || self.record_selected >= len {
            self.record_selected = len.saturating_sub(1);
        }
    }
}

/// Effect variant carried from key handling to the event loop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// No effect.
    None,
    /// Restore the terminal and exit.
    Quit,
    /// Suspend the TUI and run the external editor on a task file.
    OpenEditor(String),
    /// Copy text to the clipboard (OSC 52).
    CopyText(String),
    /// Move the selected set to the move target.
    ConfirmMove(MoveOp),
    /// Create a task from the composer form.
    CreateTask(Composer),
    /// Persist the hide-empty-columns toggle value to config.yml.
    PersistHideEmpty(bool),
    /// Archive one task by id.
    Archive(String),
    /// Suspend the TUI and run the external editor on a record file.
    OpenEditorPath(PathBuf, String),
    /// Archive one record; the item carries its captured scope.
    ArchiveRecord(RecordItem, Option<RecordFamily>),
    /// Promote one draft to a task by id.
    PromoteDraft(String),
    /// Create a workspace record after editing its body externally.
    CreateWorkspaceRecord {
        /// Family to create.
        family: RecordFamily,
        /// Workspace manifest owning the record.
        manifest: PathBuf,
        /// Typed title.
        title: String,
    },
    /// Move a confirmed project decision into the workspace.
    PromoteWorkspaceDecision(PendingMove),
    /// Load one record family in the captured scope.
    LoadRecords(RecordFamily, RecordSource),
    /// Start the workspace move flow at the project picker.
    StartMovePick(PathBuf),
    /// Load one project's decisions for the workspace move flow.
    LoadProjectDecisions {
        /// Workspace manifest.
        manifest: PathBuf,
        /// Source project key.
        key: String,
        /// Source project path.
        path: PathBuf,
    },
    /// Load and render the context capsule of one task (HDB-30).
    LoadContext(String),
    /// Load My Work rows for one actor through the shared use
    /// case (HDB-39).
    LoadMyWork(String),
}

pub(crate) fn page_size() -> usize {
    10
}

fn reload(app: &mut App, project: &ProjectContext) {
    if let Ok(tasks) = load_tasks(project) {
        app.tasks = tasks;
    }
    let config = &project.config;
    app.clamp_selected(config);
    if !app.work_actor.trim().is_empty() {
        match crate::work_experience::my_work_local(
            project,
            &app.work_actor.clone(),
            &hodei_boards_core::WorkFilter::default(),
        ) {
            Ok(report) => app.set_work_rows(report.items),
            Err(error) => app.work_focus.set_error(error.to_string()),
        }
    }
}

fn move_message(outcome: &MoveOutcome, target: &str) -> String {
    let mut message = format!("Moved {} task(s) to {target}", outcome.moved_tasks.len());
    if !outcome.failures.is_empty() {
        let failures: Vec<String> = outcome
            .failures
            .iter()
            .map(|f| format!("{}: {}", f.task_id, f.reason))
            .collect();
        message.push_str(&format!("; failed: {}", failures.join("; ")));
    }
    message
}

/// Builds the document and decision stores for a record scope.
fn stores_for_source(
    project: &ProjectContext,
    source: &RecordSource,
) -> Result<
    (
        hodei_boards_backlog::documents::DocumentStore,
        hodei_boards_backlog::decisions::DecisionStore,
    ),
    String,
> {
    match source {
        RecordSource::Project => Ok((
            hodei_boards_backlog::documents::DocumentStore::from_project(project),
            hodei_boards_backlog::decisions::DecisionStore::from_project(project),
        )),
        RecordSource::Workspace(manifest) => {
            let location = hodei_boards_backlog::workspace::workspace_record_location(manifest)?;
            let backlog_path = location.root.join(&location.records_directory);
            Ok((
                hodei_boards_backlog::documents::DocumentStore::from_roots(
                    &location.root,
                    &location.records_directory,
                    &backlog_path,
                ),
                hodei_boards_backlog::decisions::DecisionStore::from_roots(
                    &location.root,
                    &location.records_directory,
                    &backlog_path,
                ),
            ))
        }
    }
}

/// Loads the rows of one record family from its captured scope.
pub fn load_record_items(
    project: &ProjectContext,
    tasks: &[Task],
    family: RecordFamily,
    source: &RecordSource,
) -> Result<Vec<RecordItem>, String> {
    let (docs, decisions) = stores_for_source(project, source)?;
    match family {
        RecordFamily::Documents => {
            let mut items = Vec::new();
            for (documents, archived) in [
                (docs.list_documents(), false),
                (docs.list_archived_documents(), true),
            ] {
                for document in documents.map_err(|error| error.to_string())? {
                    let mut detail = vec![format!("{} — {}", document.id, document.title)];
                    if !document.doc_type.is_empty() {
                        detail.push(format!("Type:     {}", document.doc_type));
                    }
                    if !document.created_date.is_empty() {
                        detail.push(format!("Created:  {}", document.created_date));
                    }
                    if !document.tags.is_empty() {
                        detail.push(format!("Tags:     {}", document.tags.join(", ")));
                    }
                    detail.push(String::new());
                    detail.extend(document.raw_content.lines().map(str::to_string));
                    items.push(RecordItem {
                        id: if document.id.is_empty() {
                            document.path.clone()
                        } else {
                            document.id.clone()
                        },
                        title: document.title.clone(),
                        meta: document.doc_type.clone(),
                        archived: archived || document.archived,
                        path: Some(docs.file_path(&document)),
                        source: source.clone(),
                        detail,
                        menu: None,
                    });
                }
            }
            Ok(items)
        }
        RecordFamily::Decisions => {
            let mut items = Vec::new();
            for (list, archived) in [
                (decisions.list_decisions(), false),
                (decisions.list_archived_decisions(), true),
            ] {
                for decision in list.map_err(|error| error.to_string())? {
                    items.push(RecordItem {
                        id: decision.id.clone(),
                        title: decision.title.clone(),
                        meta: decision.status.clone(),
                        archived: archived || decision.archived,
                        path: Some(decisions.file_path(&decision)),
                        source: source.clone(),
                        detail: hodei_boards_backlog::decisions::format_decision_plain_text(
                            &decision,
                        )
                        .lines()
                        .map(str::to_string)
                        .collect(),
                        menu: None,
                    });
                }
            }
            Ok(items)
        }
        RecordFamily::Drafts => {
            let drafts = hodei_boards_backlog::lifecycle::list_drafts(project);
            Ok(drafts
                .iter()
                .map(|task| RecordItem {
                    id: task.id.clone(),
                    title: task.title.clone(),
                    meta: task.status.clone(),
                    archived: false,
                    path: task.file_path.clone(),
                    source: source.clone(),
                    detail: detail_lines(task, &project.config),
                    menu: None,
                })
                .collect())
        }
        RecordFamily::Milestones => {
            let mut items = Vec::new();
            for (milestones, archived) in [
                (
                    hodei_boards_backlog::milestones::list_active_milestones(project),
                    false,
                ),
                (
                    hodei_boards_backlog::milestones::list_archived_milestones(project),
                    true,
                ),
            ] {
                for milestone in milestones {
                    let mut detail = vec![milestone.title.clone()];
                    if let Some(due) = &milestone.due_date {
                        detail.push(format!("Due:        {due}"));
                    }
                    if !milestone.description.is_empty() {
                        detail.push(String::new());
                        detail.push("Description".to_string());
                        detail.extend(milestone.description.lines().map(str::to_string));
                    }
                    items.push(RecordItem {
                        id: milestone.title.clone(),
                        title: milestone.title.clone(),
                        meta: milestone.due_date.clone().unwrap_or_default(),
                        archived: archived || milestone.archived,
                        path: Some(milestone.file_path.clone()),
                        source: source.clone(),
                        detail,
                        menu: None,
                    });
                }
            }
            Ok(items)
        }
        RecordFamily::Questions => {
            let mut items = Vec::new();
            for task in tasks {
                if task.questions.is_empty() {
                    continue;
                }
                let mut detail = vec![format!("{} — {}", task.id, task.title), String::new()];
                for question in &task.questions {
                    detail.push(format!("{}. {}", question.index, question.body));
                    match &question.answer {
                        Some(answer) => detail.push(format!("   Answer: {}", answer.body)),
                        None => detail.push("   (unanswered)".to_string()),
                    }
                    if let Some(decision_id) = &question.decision_id {
                        detail.push(format!("   Decision: {decision_id}"));
                    }
                }
                let open = task
                    .questions
                    .iter()
                    .filter(|question| question.answer.is_none())
                    .count();
                items.push(RecordItem {
                    id: task.id.clone(),
                    title: task.title.clone(),
                    meta: format!("{} question(s), {open} open", task.questions.len()),
                    archived: false,
                    path: task.file_path.clone(),
                    source: source.clone(),
                    detail,
                    menu: None,
                });
            }
            Ok(items)
        }
    }
}

/// Days since the Unix epoch for a `yyyy-mm-dd` prefix (Hinnant's
/// civil-from-days inverse); `None` when the prefix is not a date.
fn day_number(date_prefix: &str) -> Option<i64> {
    let bytes = date_prefix.as_bytes();
    if bytes.len() < 10 {
        return None;
    }
    let year: i64 = date_prefix.get(0..4)?.parse().ok()?;
    if bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let month: i64 = date_prefix.get(5..7)?.parse().ok()?;
    let day: i64 = date_prefix.get(8..10)?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let shifted_year = if month <= 2 { year - 1 } else { year };
    let era = if shifted_year >= 0 {
        shifted_year
    } else {
        shifted_year - 399
    } / 400;
    let year_of_era = shifted_year - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Some(era * 146097 + day_of_era - 719468)
}

/// Overview lines shared by the TUI boxes and the pipe plain text.
pub fn overview_lines(tasks: &[Task], draft_count: usize, config: &BacklogConfig) -> Vec<String> {
    let total = tasks.len();
    let mut lines = vec![
        format!("{} - Project Overview", config.project_name),
        String::new(),
        "Status Overview:".to_string(),
    ];
    let mut counted: Vec<String> = Vec::new();
    let mut status_rows: Vec<(String, usize)> = config
        .statuses
        .iter()
        .map(|status| {
            counted.push(status.to_lowercase());
            (
                status.clone(),
                tasks
                    .iter()
                    .filter(|t| t.status.eq_ignore_ascii_case(status))
                    .count(),
            )
        })
        .collect();
    for task in tasks {
        if !counted.contains(&task.status.to_lowercase()) {
            counted.push(task.status.to_lowercase());
            status_rows.push((
                task.status.clone(),
                tasks
                    .iter()
                    .filter(|t| t.status.eq_ignore_ascii_case(&task.status))
                    .count(),
            ));
        }
    }
    for (status, count) in &status_rows {
        let pct = if total > 0 { count * 100 / total } else { 0 };
        lines.push(format!("  {status}: {count} tasks ({pct}%)"));
    }
    let done: usize = status_rows
        .iter()
        .filter(|(status, _)| is_terminal_status(status, config))
        .map(|(_, count)| *count)
        .sum();
    let completion = if total > 0 { done * 100 / total } else { 0 };
    lines.push(String::new());
    lines.push(format!("  Total Tasks: {total}"));
    lines.push(format!("  Completion: {completion}%"));
    if draft_count > 0 {
        lines.push(format!("  Drafts: {draft_count}"));
    }
    lines.push(String::new());
    lines.push("Priority Breakdown:".to_string());
    // Seed the breakdown with the configured (or default) priorities, then
    // append any other priority value present on a task in first-seen order,
    // mirroring the oracle's priorityCounts map (values are normalized by
    // trimming, collapsing whitespace and lowercasing before counting).
    let mut priority_rows: Vec<(String, String, usize)> = priority_options(config)
        .into_iter()
        .map(|(label, value)| (label, value, 0))
        .collect();
    let mut no_priority = 0usize;
    for task in tasks {
        let normalized = task.priority.as_deref().map(|value| {
            value
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        });
        match normalized {
            Some(value) if !value.is_empty() => {
                if let Some(row) = priority_rows
                    .iter_mut()
                    .find(|(_, row_value, _)| *row_value == value)
                {
                    row.2 += 1;
                } else {
                    let label = value
                        .split(' ')
                        .map(|word| {
                            let mut chars = word.chars();
                            match chars.next() {
                                Some(first) => {
                                    first.to_uppercase().collect::<String>() + chars.as_str()
                                }
                                None => String::new(),
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    priority_rows.push((label, value, 1));
                }
            }
            _ => no_priority += 1,
        }
    }
    for (label, _, count) in &priority_rows {
        if *count > 0 {
            let pct = if total > 0 { count * 100 / total } else { 0 };
            lines.push(format!("  {label}: {count} tasks ({pct}%)"));
        }
    }
    if no_priority > 0 {
        let pct = if total > 0 {
            no_priority * 100 / total
        } else {
            0
        };
        lines.push(format!("  No Priority: {no_priority} tasks ({pct}%)"));
    }
    let today = day_number(&format_utc_seconds(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    ));
    let day_of = |task: &Task, updated: bool| -> Option<i64> {
        let raw = if updated {
            task.updated_date
                .clone()
                .unwrap_or_else(|| task.created_date.clone())
        } else {
            task.created_date.clone()
        };
        day_number(&raw)
    };
    let recent = |updated: bool| -> Vec<&Task> {
        let Some(today) = today else {
            return Vec::new();
        };
        tasks
            .iter()
            .filter(|task| {
                !(updated && task.updated_date.is_none())
                    && day_of(task, updated).is_some_and(|day| today.saturating_sub(day) < 7)
            })
            .collect()
    };
    lines.push(String::new());
    lines.push("Recent Activity:".to_string());
    lines.push("  Recently Created:".to_string());
    let created = recent(false);
    if created.is_empty() {
        lines.push("    No tasks created in the last 7 days".to_string());
    } else {
        for task in created {
            lines.push(format!("    {} - {}", task.id, task.title));
        }
    }
    lines.push(String::new());
    lines.push("  Recently Updated:".to_string());
    let updated = recent(true);
    if updated.is_empty() {
        lines.push("    No tasks updated in the last 7 days".to_string());
    } else {
        for task in updated {
            lines.push(format!("    {} - {}", task.id, task.title));
        }
    }
    let ages: Vec<i64> = tasks
        .iter()
        .filter_map(|task| match (today, day_of(task, false)) {
            (Some(today), Some(created)) => Some(today - created),
            _ => None,
        })
        .collect();
    let average_age = if ages.is_empty() {
        0
    } else {
        ages.iter().sum::<i64>() / ages.len() as i64
    };
    let stale: Vec<&Task> = tasks
        .iter()
        .filter(|task| {
            matches!(
                (today, day_of(task, true)),
                (Some(today), Some(day)) if today - day > 30 && !is_terminal_status(&task.status, config)
            )
        })
        .collect();
    let ids_terminal: std::collections::HashSet<&str> = tasks
        .iter()
        .filter(|task| is_terminal_status(&task.status, config))
        .map(|task| task.id.as_str())
        .collect();
    let blocked: Vec<&Task> = tasks
        .iter()
        .filter(|task| {
            !is_terminal_status(&task.status, config)
                && task
                    .dependencies
                    .iter()
                    .any(|dep| !ids_terminal.contains(dep.as_str()))
        })
        .collect();
    lines.push(String::new());
    lines.push("Project Health:".to_string());
    lines.push(format!("  Average Task Age: {average_age} days"));
    lines.push(String::new());
    lines.push("  Stale Tasks (>30 days without updates):".to_string());
    if stale.is_empty() {
        lines.push("    No stale tasks".to_string());
    } else {
        for task in stale {
            lines.push(format!("    {} - {}", task.id, task.title));
        }
    }
    lines.push(String::new());
    lines.push("  Blocked Tasks (waiting on dependencies):".to_string());
    if blocked.is_empty() {
        lines.push("    No blocked tasks".to_string());
    } else {
        for task in blocked {
            lines.push(format!("    {} - {}", task.id, task.title));
        }
    }
    lines
}

/// Pipe shape of `overview`, mirroring the snapshot plain text output.
pub fn render_overview_plain(tasks: &[Task], draft_count: usize, config: &BacklogConfig) -> String {
    let mut out = String::from("\n");
    let body = overview_lines(tasks, draft_count, config);
    out.push_str(&format!("{}\n{}\n\n", body[0], "=".repeat(40)));
    for line in &body[2..] {
        out.push_str(line);
        out.push('\n');
    }
    out.push('\n');
    out
}

/// Runs the interactive loop until quit, signal, or a fatal terminal error.
pub fn run_app(mut project: ProjectContext, entry: Entry) -> Result<(), String> {
    let tasks = load_tasks(&project).map_err(|e| e.to_string())?;
    let mut app = App::new(tasks, &project.config, &entry);
    app.overview_drafts = hodei_boards_backlog::lifecycle::list_drafts(&project).len();
    match &entry {
        Entry::Records { family } => {
            match load_record_items(
                &project,
                &app.tasks.clone(),
                *family,
                &RecordSource::Project,
            ) {
                Ok(items) => app.set_records(items, Some(*family)),
                Err(message) => {
                    let items = app.records_menu();
                    app.set_records(items, None);
                    app.message = Some(message);
                }
            }
        }
        Entry::MyWork { actor } => {
            match crate::work_experience::my_work_local(
                &project,
                actor,
                &hodei_boards_core::WorkFilter::default(),
            ) {
                Ok(report) => app.set_work_rows(report.items),
                Err(error) => app.work_focus.set_error(error.to_string()),
            }
        }
        Entry::WorkspaceBrowse {
            manifest,
            load_error,
        } => {
            let items = App::workspace_menu(manifest);
            app.set_records(items, None);
            app.message = load_error.clone();
        }
        _ => {}
    }
    let signalled = Arc::new(AtomicBool::new(false));
    spawn_signal_watcher(Arc::clone(&signalled));
    let guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(std::io::stdout());
    let mut terminal = Terminal::new(backend).map_err(|e| {
        guard.restore();
        e.to_string()
    })?;
    let result = run_loop(&mut terminal, &mut app, &mut project, &signalled);
    let _ = terminal.show_cursor();
    guard.restore();
    result
}

fn run_loop(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
    project: &mut ProjectContext,
    signalled: &Arc<AtomicBool>,
) -> Result<(), String> {
    loop {
        if signalled.load(Ordering::SeqCst) {
            return Ok(());
        }
        terminal
            .draw(|frame| draw(frame, app, &project.config))
            .map_err(|e| e.to_string())?;
        if !event::poll(Duration::from_millis(100)).map_err(|e| e.to_string())? {
            continue;
        }
        match event::read().map_err(|e| e.to_string())? {
            Event::Key(key) => {
                let effect = app.handle_key(key, &project.config);
                if !apply_effect(terminal, app, project, effect)? {
                    return Ok(());
                }
            }
            Event::Mouse(mouse) => handle_mouse(app, mouse, &project.config),
            Event::Resize(_, _) => {}
            _ => {}
        }
    }
}

/// Applies an effect; returns false when the loop must exit.
fn apply_effect(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    app: &mut App,
    project: &mut ProjectContext,
    effect: Effect,
) -> Result<bool, String> {
    match effect {
        Effect::None => Ok(true),
        Effect::Quit => Ok(false),
        Effect::LoadContext(task_id) => {
            let request = crate::task_context::ContextRequestParams::new(
                task_id.clone(),
                crate::task_claims::claim_now(),
            );
            app.context_plain = Some(crate::task_context::local_context_plain(project, &request));
            app.context_task_id = task_id;
            app.detail_scroll = 0;
            app.view = View::Context;
            Ok(true)
        }
        Effect::LoadMyWork(actor) => {
            match crate::work_experience::my_work_local(
                project,
                &actor,
                &hodei_boards_core::WorkFilter::default(),
            ) {
                Ok(report) => {
                    app.work_actor = actor;
                    app.set_work_rows(report.items);
                }
                Err(error) => app.work_focus.set_error(error.to_string()),
            }
            Ok(true)
        }
        Effect::CopyText(text) => {
            copy_osc52(terminal.backend_mut(), &text);
            app.message = Some(format!("Copied {text} to clipboard"));
            Ok(true)
        }
        Effect::OpenEditor(task_id) => {
            // Suspend: leave alternate screen/raw mode, run the editor on
            // the real terminal, then re-enter and refresh by task id so
            // focus and selection survive the hand-off.
            let selected_before = app.selected;
            let board_col_before = app.board_col;
            match open_external_editor(project, &task_id) {
                Ok(()) => {
                    enable_raw_mode().map_err(|e| e.to_string())?;
                    let mut stdout = std::io::stdout();
                    stdout
                        .execute(EnterAlternateScreen)
                        .map_err(|e| e.to_string())?;
                    stdout
                        .execute(event::EnableMouseCapture)
                        .map_err(|e| e.to_string())?;
                    reload(app, project);
                    app.selected = selected_before;
                    app.board_col = board_col_before;
                    app.clamp_selected(&project.config);
                    if let Some(index) = app
                        .display_tasks(&project.config)
                        .iter()
                        .position(|t| t.id == task_id)
                    {
                        app.selected = index;
                    }
                    app.message = Some(format!("Reloaded {task_id} after editor"));
                }
                Err(message) => {
                    enable_raw_mode().map_err(|e| e.to_string())?;
                    let mut stdout = std::io::stdout();
                    let _ = stdout.execute(EnterAlternateScreen);
                    let _ = stdout.execute(event::EnableMouseCapture);
                    app.message = Some(format!("Failed to open editor: {message}"));
                }
            }
            Ok(true)
        }
        Effect::CreateTask(draft) => {
            let title = draft.title.trim().to_string();
            if title.is_empty() {
                app.message = Some("Title is required to create a task.".into());
                return Ok(true);
            }
            let description = draft.description.trim().to_string();
            let due_date = draft.due_date.trim().to_string();
            let input = CreateTaskInput {
                title,
                description: (!description.is_empty()).then_some(description),
                status: draft.status.clone(),
                priority: draft.priority.clone(),
                task_type: draft.task_type.clone(),
                project: draft.project.clone(),
                due_date: (!due_date.is_empty()).then_some(due_date),
                ..Default::default()
            };
            match create_task(project, input) {
                Ok(created) => {
                    let new_id = created.task.id.clone();
                    app.composer = None;
                    app.view = app.return_view;
                    reload(app, project);
                    if let Some(index) = app
                        .display_tasks(&project.config)
                        .iter()
                        .position(|t| t.id == new_id)
                    {
                        app.selected = index;
                    }
                    app.message = Some(format!("Created {new_id}"));
                }
                Err(error) => {
                    app.message = Some(error.to_string());
                }
            }
            Ok(true)
        }
        Effect::ConfirmMove(op) => {
            let columns = app.columns(&project.config);
            let Some(target) = columns.get(op.target_col) else {
                app.message = Some("Invalid move target.".into());
                return Ok(true);
            };
            let target_status = target.status.clone();
            let ordered_ids = ordered_move_ids(app, &op, &columns);
            let milestone_target = if app.milestones {
                Some(Some(target.status.clone()))
            } else {
                None
            };
            let first_status = if app.milestones {
                app.tasks
                    .iter()
                    .find(|t| t.id == op.grabbed_id)
                    .map(|t| t.status.clone())
                    .unwrap_or_else(|| target_status.clone())
            } else {
                target_status.clone()
            };
            match move_tasks_to_status(project, &ordered_ids, &first_status, milestone_target) {
                Ok(outcome) => {
                    app.message = Some(move_message(&outcome, &target.title));
                    reload(app, project);
                    app.board_col = op
                        .target_col
                        .min(app.columns(&project.config).len().saturating_sub(1));
                }
                Err(error) => {
                    app.message = Some(format!("Move failed: {error}"));
                }
            }
            Ok(true)
        }
        Effect::PersistHideEmpty(value) => {
            project.config.hide_empty_columns = Some(value);
            if let Err(error) = project.save_config() {
                app.message = Some(format!("Failed to persist hide-empty-columns: {error}"));
            }
            Ok(true)
        }
        Effect::Archive(task_id) => {
            match archive_task(project, &task_id) {
                Ok(_) => {
                    app.message = Some(format!("Archived {task_id}"));
                    reload(app, project);
                }
                Err(error) => {
                    app.message = Some(format!("Archive failed: {error}"));
                }
            }
            Ok(true)
        }
        Effect::LoadRecords(family, source) => {
            match load_record_items(project, &app.tasks.clone(), family, &source) {
                Ok(items) => {
                    app.set_records(items, Some(family));
                    app.message = None;
                }
                Err(message) => {
                    app.message = Some(message);
                }
            }
            Ok(true)
        }
        Effect::StartMovePick(manifest) => {
            match hodei_boards_backlog::workspace::read_workspace_projects(&manifest) {
                Ok(projects) => {
                    let source = RecordSource::Workspace(manifest.clone());
                    let items: Vec<RecordItem> = projects
                        .iter()
                        .map(|project| {
                            RecordItem::menu_row(
                                &project
                                    .name
                                    .clone()
                                    .map(|name| format!("{name} ({})", project.id))
                                    .unwrap_or_else(|| project.id.clone()),
                                MenuAction::PickProject(project.id.clone(), project.path.clone()),
                                source.clone(),
                            )
                        })
                        .collect();
                    app.set_records(items, None);
                    app.message = Some("Source project".into());
                }
                Err(message) => app.message = Some(message),
            }
            Ok(true)
        }
        Effect::LoadProjectDecisions {
            manifest,
            key,
            path,
        } => {
            match hodei_boards_backlog::workspace::open_project_readonly(&path) {
                Ok(source_project) => {
                    let store = hodei_boards_backlog::decisions::DecisionStore::from_project(
                        &source_project,
                    );
                    match store.list_decisions() {
                        Ok(decisions) => {
                            let source = RecordSource::Workspace(manifest.clone());
                            let items: Vec<RecordItem> = decisions
                                .iter()
                                .map(|decision| {
                                    RecordItem::menu_row(
                                        &format!(
                                            "{} — {} ({})",
                                            decision.id, decision.title, decision.status
                                        ),
                                        MenuAction::PickDecision {
                                            manifest: manifest.clone(),
                                            key: key.clone(),
                                            path: path.clone(),
                                            decision_id: decision.id.clone(),
                                            title: decision.title.clone(),
                                        },
                                        source.clone(),
                                    )
                                })
                                .collect();
                            app.set_records(items, None);
                            app.message = Some(format!("Decisions in {key}"));
                        }
                        Err(error) => app.message = Some(error.to_string()),
                    }
                }
                Err(message) => app.message = Some(message),
            }
            Ok(true)
        }
        Effect::ArchiveRecord(item, family) => {
            match archive_record_with_scope(project, &item, family) {
                Ok(()) => {
                    app.message = Some(format!("Archived {}", item.id));
                    if let Some(family) = family {
                        if let Ok(items) =
                            load_record_items(project, &app.tasks.clone(), family, &item.source)
                        {
                            let (selected, scroll) = (app.record_selected, app.text_scroll);
                            app.set_records(items, Some(family));
                            app.record_selected = selected;
                            app.text_scroll = scroll;
                            app.clamp_record_selected();
                        }
                    }
                }
                Err(message) => app.message = Some(message),
            }
            Ok(true)
        }
        Effect::PromoteDraft(draft_id) => {
            match hodei_boards_backlog::lifecycle::promote_draft(project, &draft_id) {
                Ok(task) => {
                    app.message = Some(format!("Promoted {draft_id} to {}", task.id));
                    reload(app, project);
                    if let Ok(items) = load_record_items(
                        project,
                        &app.tasks.clone(),
                        RecordFamily::Drafts,
                        &RecordSource::Project,
                    ) {
                        app.set_records(items, Some(RecordFamily::Drafts));
                    }
                }
                Err(error) => app.message = Some(format!("Promote failed: {error}")),
            }
            Ok(true)
        }
        Effect::OpenEditorPath(path, label) => {
            match run_editor_on_path(terminal, project, &path) {
                Ok(()) => {
                    app.message = Some(format!("Reloaded {label} after editor"));
                    reload(app, project);
                    if matches!(app.view, View::Records | View::RecordDetail) {
                        if let Some(family) = app.record_family {
                            let source = app
                                .selected_record()
                                .map(|item| item.source.clone())
                                .unwrap_or(RecordSource::Project);
                            if let Ok(items) =
                                load_record_items(project, &app.tasks.clone(), family, &source)
                            {
                                let selected = app.record_selected;
                                let was_detail = app.view == View::RecordDetail;
                                app.set_records(items, Some(family));
                                app.record_selected = selected;
                                app.clamp_record_selected();
                                if was_detail {
                                    app.view = View::RecordDetail;
                                }
                            }
                        }
                    }
                }
                Err(message) => {
                    app.message = Some(format!("Failed to open editor: {message}"));
                }
            }
            Ok(true)
        }
        Effect::CreateWorkspaceRecord {
            family,
            manifest,
            title,
        } => {
            let result =
                create_workspace_record_via_editor(terminal, project, family, &manifest, &title);
            app.message = Some(match result {
                Ok(message) => message,
                Err(message) => message,
            });
            if app
                .message
                .as_deref()
                .is_some_and(|m| m.starts_with("Created workspace"))
            {
                let items = App::workspace_menu(&manifest);
                app.set_records(items, None);
            }
            Ok(true)
        }
        Effect::PromoteWorkspaceDecision(pending) => {
            match hodei_boards_backlog::workspace::promote_workspace_decision(
                &pending.manifest,
                &pending.key,
                &pending.decision_id,
                Some(&pending.path),
            ) {
                Ok(decision) => {
                    app.message = Some(format!(
                        "Moved {}/{} to workspace as {}.",
                        pending.key, pending.decision_id, decision.id
                    ));
                }
                Err(error) => app.message = Some(error.to_string()),
            }
            let items = App::workspace_menu(&pending.manifest);
            app.set_records(items, None);
            Ok(true)
        }
    }
}

/// Archives one record through its family's CLI use case in the scope
/// captured on the row.
fn archive_record_with_scope(
    project: &ProjectContext,
    item: &RecordItem,
    family: Option<RecordFamily>,
) -> Result<(), String> {
    let family = family.ok_or_else(|| "No record family selected.".to_string())?;
    match family {
        RecordFamily::Documents => {
            let (store, _) = stores_for_source(project, &item.source)?;
            store
                .archive_document(&item.id)
                .map_err(|error| format!("Archive failed: {error}"))?;
        }
        RecordFamily::Decisions => {
            let (_, store) = stores_for_source(project, &item.source)?;
            store
                .archive_decision(&item.id)
                .map_err(|error| format!("Archive failed: {error}"))?;
        }
        RecordFamily::Drafts => {
            hodei_boards_backlog::lifecycle::archive_draft(project, &item.id)
                .map_err(|error| format!("Archive failed: {error}"))?;
        }
        RecordFamily::Milestones => {
            hodei_boards_backlog::milestones::archive_milestone(project, &item.id)
                .map_err(|error| format!("Archive failed: {error}"))?;
        }
        RecordFamily::Questions => {
            return Err("Questions belong to a task; archive the task from the list.".into());
        }
    }
    Ok(())
}

/// Creates a workspace record: the body is edited in the external editor
/// on a scratch file (registered difference from the snapshot inline
/// multiline prompt), then written through the record store.
fn create_workspace_record_via_editor(
    terminal: &mut Terminal<CrosstermBackend<std::io::Stdout>>,
    project: &ProjectContext,
    family: RecordFamily,
    manifest: &PathBuf,
    title: &str,
) -> Result<String, String> {
    let source = RecordSource::Workspace(manifest.clone());
    let (mut docs, mut decisions) = stores_for_source(project, &source)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let scratch = std::env::temp_dir().join(format!("hodei-boards-record-{stamp}.md"));
    let template = match family {
        RecordFamily::Decisions => "# Decision\n\n## Context\n\n## Decision\n\n## Consequences\n",
        _ => "# Body\n",
    };
    std::fs::write(&scratch, template).map_err(|error| error.to_string())?;
    let edited = run_editor_on_path(terminal, project, &scratch);
    let body = std::fs::read_to_string(&scratch).unwrap_or_default();
    let _ = std::fs::remove_file(&scratch);
    edited?;
    let created = match family {
        RecordFamily::Documents => {
            let document = docs
                .create_document(hodei_boards_backlog::documents::DocumentCreateInput {
                    title: title.to_string(),
                    content: Some(body),
                    ..Default::default()
                })
                .map_err(|error| error.to_string())?;
            format!("Created workspace {} — {}", document.id, document.title)
        }
        RecordFamily::Decisions => {
            let decision = decisions
                .create_decision(hodei_boards_backlog::decisions::DecisionCreateInput {
                    title: title.to_string(),
                    decision: Some(body),
                    ..Default::default()
                })
                .map_err(|error| error.to_string())?;
            format!("Created workspace {} — {}", decision.id, decision.title)
        }
        _ => return Err("Only documents and decisions can be created here.".into()),
    };
    let _ = (&mut docs, &mut decisions);
    Ok(created)
}

fn ordered_move_ids(app: &App, op: &MoveOp, columns: &[BoardColumn]) -> Vec<String> {
    let _ = app;
    let mut ordered: Vec<String> = Vec::new();
    if let Some(column) = columns.get(op.target_col) {
        for task in &column.tasks {
            if op.selected_ids.contains(&task.id) && !ordered.contains(&task.id) {
                ordered.push(task.id.clone());
            }
        }
    }
    for id in &op.selected_ids {
        if !ordered.contains(id) {
            ordered.push(id.clone());
        }
    }
    ordered
}

#[cfg(test)]
mod tests {
    use super::render::work_detail_lines;
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    use hodei_boards_backlog::task::ChecklistItem;

    fn config() -> BacklogConfig {
        BacklogConfig {
            project_name: "Fixture".into(),
            statuses: vec!["To Do".into(), "In Progress".into(), "Done".into()],
            priorities: Some(vec!["high".into(), "low".into()]),
            task_types: Some(vec!["bug".into(), "feature".into()]),
            ..Default::default()
        }
    }

    fn task(id: &str, title: &str, status: &str) -> Task {
        Task {
            id: id.into(),
            title: title.into(),
            status: status.into(),
            ordinal: match id {
                "TASK-1" => Some(1000),
                "TASK-2" => Some(2000),
                _ => Some(3000),
            },
            ..Default::default()
        }
    }

    fn fixture() -> Vec<Task> {
        vec![
            task("TASK-1", "Alpha task", "To Do"),
            task("TASK-2", "Beta 🚀 review", "To Do"),
            task("TASK-3", "Gamma fix", "In Progress"),
        ]
    }

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn filters_match_search_status_and_unassigned() {
        let tasks = fixture();
        let mut tasks = tasks;
        tasks[0].assignee = vec!["ana".into()];
        let by_search = TuiFilters {
            search: "beta review".into(),
            ..Default::default()
        };
        assert_eq!(by_search.apply(&tasks).len(), 1);
        assert_eq!(by_search.apply(&tasks)[0].id, "TASK-2");
        let by_status = TuiFilters {
            status: Some("In Progress".into()),
            ..Default::default()
        };
        assert_eq!(by_status.apply(&tasks)[0].id, "TASK-3");
        let unassigned = TuiFilters {
            unassigned: true,
            ..Default::default()
        };
        assert_eq!(unassigned.apply(&tasks).len(), 2);
    }

    #[test]
    fn cycle_filter_walks_values_then_unset() {
        let values = vec!["a".to_string(), "b".to_string()];
        assert_eq!(cycle_filter(&None, &values).as_deref(), Some("a"));
        assert_eq!(
            cycle_filter(&Some("a".into()), &values).as_deref(),
            Some("b")
        );
        assert_eq!(cycle_filter(&Some("b".into()), &values), None);
        assert_eq!(cycle_filter(&None, &[]), None);
    }

    #[test]
    fn recruit_prefers_below_then_above_and_skips_set() {
        let ids: Vec<String> = ["TASK-1", "TASK-2", "TASK-3"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(
            App::recruit_nearest(&["TASK-2".into()], "TASK-2", &ids).as_deref(),
            Some("TASK-3")
        );
        assert_eq!(
            App::recruit_nearest(&["TASK-2".into(), "TASK-3".into()], "TASK-2", &ids).as_deref(),
            Some("TASK-1")
        );
        assert_eq!(App::recruit_nearest(&ids, "TASK-2", &ids), None);
    }

    #[test]
    fn detail_lines_show_progress_and_checks() {
        let mut item = task("TASK-1", "Alpha", "To Do");
        item.acceptance_criteria_items = vec![
            ChecklistItem {
                index: 1,
                text: "first".into(),
                checked: true,
            },
            ChecklistItem {
                index: 2,
                text: "second".into(),
                checked: false,
            },
        ];
        item.definition_of_done_items = vec![ChecklistItem {
            index: 1,
            text: "ship".into(),
            checked: true,
        }];
        let lines = detail_lines(&item, &config());
        let joined = lines.join("\n");
        assert!(joined.contains("Progress:   AC 1/2 · DoD 1/1"), "{joined}");
        assert!(joined.contains("[x] first"));
        assert!(joined.contains("[ ] second"));
    }

    #[test]
    fn board_columns_follow_configured_status_order() {
        let columns = board_columns(&fixture(), &config(), false);
        assert_eq!(columns.len(), 3);
        assert_eq!(columns[0].tasks.len(), 2);
        assert_eq!(columns[1].tasks.len(), 1);
        assert_eq!(columns[2].tasks.len(), 0);
    }

    #[test]
    fn list_keys_navigate_search_and_compose() {
        let config = config();
        let mut app = App::new(
            fixture(),
            &config,
            &Entry::List {
                selected_id: Some("TASK-2".into()),
            },
        );
        assert_eq!(app.selected, 1);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('j')), &config),
            Effect::None
        );
        assert_eq!(app.selected, 2);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('k')), &config),
            Effect::None
        );
        assert_eq!(app.selected, 1);
        // Search narrows live.
        app.handle_key(key(KeyCode::Char('/')), &config);
        for c in "beta".chars() {
            app.handle_key(key(KeyCode::Char(c)), &config);
        }
        app.handle_key(key(KeyCode::Enter), &config);
        assert_eq!(app.display_tasks(&config).len(), 1);
        // Composer submits through the effect seam: Enter advances like
        // Tab and only creates from the Create-task button (field 6
        // without configured projects).
        app.handle_key(key(KeyCode::Char('n')), &config);
        for c in "New thing".chars() {
            app.handle_key(key(KeyCode::Char(c)), &config);
        }
        assert_eq!(app.handle_key(key(KeyCode::Enter), &config), Effect::None);
        assert_eq!(app.composer.as_ref().map(|c| c.field), Some(1));
        for _ in 0..5 {
            app.handle_key(key(KeyCode::Tab), &config);
        }
        assert_eq!(app.composer.as_ref().map(|c| c.field), Some(6));
        match app.handle_key(key(KeyCode::Enter), &config) {
            Effect::CreateTask(draft) => assert_eq!(draft.title, "New thing"),
            other => panic!("expected CreateTask, got {other:?}"),
        }
        // Esc cancels the composer back to the list with selection kept.
        app.handle_key(key(KeyCode::Char('n')), &config);
        app.handle_key(key(KeyCode::Esc), &config);
        assert_eq!(app.view, View::List);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('q')), &config),
            Effect::Quit
        );
    }

    #[test]
    fn board_move_recruits_and_confirms_set() {
        let config = config();
        let mut app = App::new(
            fixture(),
            &config,
            &Entry::Board {
                layout_vertical: false,
                milestones: false,
            },
        );
        app.handle_key(key(KeyCode::Char('m')), &config);
        assert!(app.move_op.is_some());
        app.handle_key(key(KeyCode::Char('M')), &config);
        app.handle_key(key(KeyCode::Right), &config);
        match app.handle_key(key(KeyCode::Enter), &config) {
            Effect::ConfirmMove(op) => {
                assert_eq!(op.selected_ids.len(), 2);
                assert!(op.selected_ids.iter().any(|id| id == "TASK-1"));
                assert!(op.selected_ids.iter().any(|id| id == "TASK-2"));
                assert_eq!(op.target_col, 1);
            }
            other => panic!("expected ConfirmMove, got {other:?}"),
        }
        // Esc cancels a fresh move without effects.
        app.handle_key(key(KeyCode::Char('m')), &config);
        app.handle_key(key(KeyCode::Esc), &config);
        assert!(app.move_op.is_none());
    }

    #[test]
    fn markdown_board_has_export_shape() {
        let project = ProjectContext {
            root: PathBuf::from("/tmp"),
            backlog_dir_name: "backlog".into(),
            backlog_path: PathBuf::from("/tmp/backlog"),
            config_path: PathBuf::from("/tmp/backlog/config.yml"),
            config_source: hodei_boards_backlog::project::ConfigLocation::Folder,
            config: config(),
            config_written: false,
            checkout: None,
        };
        let markdown = render_board_markdown(&project, &fixture());
        assert!(markdown.contains("# Kanban Board Export (powered by Backlog.md)"));
        assert!(markdown.contains("| To Do | In Progress | Done |"));
        assert!(markdown.contains("**TASK-1** - Alpha task"));
        assert!(markdown.contains("**TASK-3** - Gamma fix"));
    }

    #[test]
    fn composer_carries_description_and_due_date() {
        let config = config();
        let mut app = App::new(fixture(), &config, &Entry::List { selected_id: None });
        app.handle_key(key(KeyCode::Char('n')), &config);
        for c in "New thing".chars() {
            app.handle_key(key(KeyCode::Char(c)), &config);
        }
        app.handle_key(key(KeyCode::Tab), &config);
        for c in "Some description".chars() {
            app.handle_key(key(KeyCode::Char(c)), &config);
        }
        app.handle_key(key(KeyCode::Tab), &config);
        for c in "2030-01-15".chars() {
            app.handle_key(key(KeyCode::Char(c)), &config);
        }
        // From the due-date field, Tab x4 reaches the Create button
        // (status, type, priority, button); Enter submits only there.
        for _ in 0..4 {
            app.handle_key(key(KeyCode::Tab), &config);
        }
        match app.handle_key(key(KeyCode::Enter), &config) {
            Effect::CreateTask(draft) => {
                assert_eq!(draft.title, "New thing");
                assert_eq!(draft.description, "Some description");
                assert_eq!(draft.due_date, "2030-01-15");
            }
            other => panic!("expected CreateTask, got {other:?}"),
        }
    }

    #[test]
    fn readme_update_appends_replaces_and_inserts_before_license() {
        let section = "## Board";
        assert_eq!(
            update_readme_with_board("", section),
            "\n\n<!-- BOARD_START -->\n\n## Board\n\n<!-- BOARD_END -->"
        );
        let marked =
            "# T\n\n<!-- BOARD_START -->\n\nold\n\n<!-- BOARD_END -->\n\n## License\nMIT\n";
        assert_eq!(
            update_readme_with_board(marked, section),
            "# T\n\n<!-- BOARD_START -->\n\n## Board\n\n<!-- BOARD_END -->\n\n## License\nMIT\n"
        );
        let licensed = "# T\n\n## License\nMIT\n";
        assert_eq!(
            update_readme_with_board(licensed, section),
            "# T\n\n<!-- BOARD_START -->\n\n## Board\n\n<!-- BOARD_END -->\n\n## License\nMIT\n"
        );
    }

    #[test]
    fn shift_h_requests_hide_empty_persistence() {
        let config = config();
        let mut app = App::new(
            fixture(),
            &config,
            &Entry::Board {
                layout_vertical: false,
                milestones: false,
            },
        );
        assert!(!app.hide_empty);
        let shift_h = KeyEvent::new(KeyCode::Char('H'), KeyModifiers::SHIFT);
        assert_eq!(
            app.handle_key(shift_h, &config),
            Effect::PersistHideEmpty(true)
        );
        assert!(app.hide_empty);
        assert_eq!(
            app.handle_key(shift_h, &config),
            Effect::PersistHideEmpty(false)
        );
        assert!(!app.hide_empty);
    }

    #[test]
    fn filters_match_milestone_and_label() {
        let mut tasks = fixture();
        tasks[0].milestone = Some("M1".into());
        tasks[0].labels = vec!["ui".into()];
        tasks[1].labels = vec!["api".into()];
        let by_milestone = TuiFilters {
            milestone: Some("m1".into()),
            ..Default::default()
        };
        assert_eq!(by_milestone.apply(&tasks).len(), 1);
        assert_eq!(by_milestone.apply(&tasks)[0].id, "TASK-1");
        let by_label = TuiFilters {
            label: Some("API".into()),
            ..Default::default()
        };
        assert_eq!(by_label.apply(&tasks).len(), 1);
        assert_eq!(by_label.apply(&tasks)[0].id, "TASK-2");
        assert!(by_milestone.is_active() && by_label.is_active());
        assert!(by_milestone.summary().contains("milestone:m1"));
    }

    fn work_row(
        task_id: &str,
        roles: &[&str],
        claim_state: &str,
    ) -> crate::work_experience::WorkItemOut {
        let scope = hodei_boards_core::ExperienceScope {
            account: "local".to_string(),
            project_id: Some("proj".to_string()),
            source_id: "src".to_string(),
        };
        crate::work_experience::WorkItemOut {
            deep_link: format!("boards://local/src/{task_id}"),
            item: hodei_boards_core::WorkItemView {
                task_id: task_id.to_string(),
                title: format!("Title {task_id}"),
                status: "To Do".to_string(),
                scope,
                is_assignee: roles.contains(&"assignee"),
                claim_role: hodei_boards_core::ClaimRoleView {
                    state: claim_state.to_string(),
                    holder_subject: None,
                    holder_kind: None,
                    generation: None,
                    lease_expires_at_unix: None,
                    provider: None,
                },
                agent_execution: None,
                roles: roles.iter().map(|role| role.to_string()).collect(),
                team: None,
                work_type: None,
                iteration: None,
                planning_state: hodei_boards_core::PLANNING_STATE_ABSENT.to_string(),
                parent_task_id: None,
                dependencies: Vec::new(),
            },
        }
    }

    #[test]
    fn my_work_keyboard_focus_marks_detail_and_copy() {
        let config = config();
        let mut app = App::new(
            fixture(),
            &config,
            &Entry::MyWork {
                actor: "alice".to_string(),
            },
        );
        assert_eq!(app.view, View::MyWork);
        assert_eq!(app.work_focus.state(), hodei_boards_core::NavState::Loading);
        app.set_work_rows(vec![
            work_row("TASK-1", &["assignee"], "none"),
            work_row("TASK-2", &["claim-holder"], "held-by-principal"),
            work_row("TASK-3", &["assignee", "claim-holder"], "held-by-principal"),
        ]);
        assert_eq!(app.work_focus.focused_id(), Some("TASK-1"));
        // Keyboard journey: j/k, End, Home, Space marks (bulk).
        app.handle_key(key(KeyCode::Char('j')), &config);
        assert_eq!(app.work_focus.focused_id(), Some("TASK-2"));
        app.handle_key(key(KeyCode::Char(' ')), &config);
        app.handle_key(key(KeyCode::End), &config);
        assert_eq!(app.work_focus.focused_id(), Some("TASK-3"));
        app.handle_key(key(KeyCode::Char(' ')), &config);
        assert_eq!(app.work_focus.marked_ids(), ["TASK-2", "TASK-3"]);
        // Bulk copy carries exactly the marked ids.
        assert_eq!(
            app.handle_key(key(KeyCode::Char('y')), &config),
            Effect::CopyText("TASK-2,TASK-3".to_string())
        );
        // Enter opens the detail with the three roles apart.
        app.handle_key(key(KeyCode::Enter), &config);
        assert_eq!(app.view, View::MyWorkDetail);
        let lines = work_detail_lines(&app.selected_work_item().expect("row"));
        let joined = lines.join("\n");
        assert!(joined.contains("Assignee (human): yes"), "{joined}");
        assert!(
            joined.contains("Claim holder: held-by-principal"),
            "{joined}"
        );
        assert!(joined.contains("boards://local/src/TASK-3"), "{joined}");
        app.handle_key(key(KeyCode::Esc), &config);
        assert_eq!(app.view, View::MyWork);
        app.handle_key(key(KeyCode::Esc), &config);
        assert_eq!(app.view, View::List);
    }

    #[test]
    fn my_work_empty_and_error_states_hold_no_stale_rows() {
        let config = config();
        let mut app = App::new(
            fixture(),
            &config,
            &Entry::MyWork {
                actor: "alice".to_string(),
            },
        );
        app.set_work_rows(vec![work_row("TASK-1", &["assignee"], "none")]);
        assert!(app.work_focus.toggle_mark_focused());
        app.set_work_rows(Vec::new());
        assert_eq!(app.work_focus.state(), hodei_boards_core::NavState::Empty);
        assert_eq!(app.work_focus.focused_index(), None);
        assert!(app.work_focus.marked_ids().is_empty());
        assert!(app.selected_work_item().is_none());

        app.work_focus.set_error("load failed");
        assert_eq!(app.work_focus.state(), hodei_boards_core::NavState::Error);
        assert_eq!(app.work_focus.error(), Some("load failed"));
        // Enter on an empty/error list never opens a detail.
        app.handle_key(key(KeyCode::Enter), &config);
        assert_eq!(app.view, View::MyWork);
    }

    #[test]
    fn list_m_without_actor_explains_how_to_open_my_work() {
        let config = config();
        let mut app = App::new(fixture(), &config, &Entry::List { selected_id: None });
        app.handle_key(key(KeyCode::Char('m')), &config);
        assert_eq!(app.view, View::List);
        let message = app.message.clone().expect("message");
        assert!(message.contains("work my-work --tui --actor"), "{message}");
    }

    #[test]
    fn detail_c_requests_context_capsule_and_context_returns_to_detail() {
        let config = config();
        let mut app = App::new(fixture(), &config, &Entry::List { selected_id: None });
        app.view = View::Detail;
        match app.handle_key(key(KeyCode::Char('c')), &config) {
            Effect::LoadContext(task_id) => assert!(!task_id.is_empty()),
            other => panic!("expected LoadContext, got {other:?}"),
        }
        app.view = View::Context;
        app.context_plain = Some("Context capsule ctx-demo".into());
        assert_eq!(app.handle_key(key(KeyCode::Esc), &config), Effect::None);
        assert_eq!(app.view, View::Detail);
    }

    #[test]
    fn overview_lines_report_status_priority_and_drafts() {
        let mut tasks = fixture();
        tasks[0].priority = Some("high".into());
        tasks[0].created_date = "2000-01-01".into();
        let config = config();
        let lines = overview_lines(&tasks, 2, &config);
        let joined = lines.join("\n");
        assert!(joined.contains("Fixture - Project Overview"), "{joined}");
        assert!(joined.contains("To Do: 2 tasks (66%)"), "{joined}");
        assert!(joined.contains("Total Tasks: 3"), "{joined}");
        assert!(joined.contains("Drafts: 2"), "{joined}");
        assert!(joined.contains("high: 1 tasks (33%)"), "{joined}");
        assert!(joined.contains("No Priority: 2 tasks (66%)"), "{joined}");
        let plain = render_overview_plain(&tasks, 2, &config);
        assert!(plain.contains("=".repeat(40).as_str()), "{plain}");
        assert!(plain.contains("Status Overview:"), "{plain}");
        assert!(plain.contains("Project Health:"), "{plain}");
    }

    #[test]
    fn overview_uses_default_priorities_and_requires_updated_date() {
        let mut config = config();
        config.priorities = None;
        let today = format_utc_seconds(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        );
        let mut tasks = vec![task("TASK-1", "Alpha task", "To Do")];
        tasks[0].priority = Some("high".into());
        tasks[0].created_date = today.clone();
        let lines = overview_lines(&tasks, 0, &config);
        let joined = lines.join("\n");
        assert!(joined.contains("High: 1 tasks (100%)"), "{joined}");
        assert!(joined.contains("TASK-1 - Alpha task"), "{joined}");
        assert!(
            joined.contains("No tasks updated in the last 7 days"),
            "{joined}"
        );
        tasks[0].updated_date = Some(today);
        let joined = overview_lines(&tasks, 0, &config).join("\n");
        assert!(
            !joined.contains("No tasks updated in the last 7 days"),
            "{joined}"
        );
    }

    #[test]
    fn overview_counts_priorities_outside_the_configured_set() {
        // Configured priorities that do not include the value present on a
        // task: the extra value still appears in the breakdown.
        let mut config = config();
        config.priorities = Some(vec!["Urgent".into(), "Normal".into()]);
        let mut extra = task("TASK-1", "Alpha task", "To Do");
        extra.priority = Some("high".into());
        let joined = overview_lines(&[extra], 0, &config).join("\n");
        assert!(joined.contains("High: 1 tasks (100%)"), "{joined}");
        // Configured values keep their seeded positions; extras are appended
        // in first-seen order after them.
        let mut first_extra = task("TASK-1", "Alpha task", "To Do");
        first_extra.priority = Some("critical".into());
        let mut configured = task("TASK-2", "Beta task", "To Do");
        configured.priority = Some("Urgent".into());
        let joined = overview_lines(&[first_extra, configured], 0, &config).join("\n");
        let urgent_at = joined.find("Urgent: 1 tasks (50%)").expect(&joined);
        let critical_at = joined.find("Critical: 1 tasks (50%)").expect(&joined);
        assert!(urgent_at < critical_at, "{joined}");
        // Without a priorities key the defaults apply, and a value outside
        // them is still counted (case and surrounding whitespace normalized).
        config.priorities = None;
        let mut outside = task("TASK-1", "Alpha task", "To Do");
        outside.priority = Some("  CRITICAL ".into());
        let joined = overview_lines(&[outside], 0, &config).join("\n");
        assert!(joined.contains("Critical: 1 tasks (100%)"), "{joined}");
    }

    #[test]
    fn create_title_echoes_typed_text() {
        let config = config();
        let mut app = App::new(fixture(), &config, &Entry::List { selected_id: None });
        app.pending_create = Some((
            RecordFamily::Documents,
            PathBuf::from("ws.yml"),
            String::new(),
        ));
        app.message = Some("Title: (Enter edits body, Esc cancels)".into());
        app.handle_key(key(KeyCode::Char('H')), &config);
        app.handle_key(key(KeyCode::Char('i')), &config);
        let message = app.message.clone().unwrap_or_default();
        assert!(message.contains("Title: Hi"), "{message}");
        app.handle_key(key(KeyCode::Backspace), &config);
        let message = app.message.clone().unwrap_or_default();
        assert!(message.contains("Title: H"), "{message}");
        assert!(!message.contains("Title: Hi"), "{message}");
    }

    #[test]
    fn record_detail_w_on_draft_reports_questions_message() {
        let config = config();
        let mut app = App::new(fixture(), &config, &Entry::List { selected_id: None });
        app.set_records(
            vec![RecordItem {
                id: "DRAFT-1".into(),
                title: "Draft idea".into(),
                meta: String::new(),
                archived: false,
                path: Some(PathBuf::from("backlog/drafts/task-1 - Draft idea.md")),
                source: RecordSource::Project,
                detail: vec!["Draft idea".into()],
                menu: None,
            }],
            Some(RecordFamily::Drafts),
        );
        app.view = View::RecordDetail;
        app.handle_key(key(KeyCode::Char('w')), &config);
        assert_eq!(
            app.message.as_deref(),
            Some("Questions are available on tasks after draft promotion.")
        );
    }

    #[test]
    fn records_navigation_and_scope_guard() {
        let config = config();
        let mut app = App::new(fixture(), &config, &Entry::List { selected_id: None });
        // `r` opens the records menu; Enter on Documents requests a load.
        assert_eq!(
            app.handle_key(key(KeyCode::Char('r')), &config),
            Effect::None
        );
        assert_eq!(app.view, View::Records);
        assert_eq!(app.records.len(), 7);
        app.record_selected = 1;
        assert_eq!(
            app.handle_key(key(KeyCode::Enter), &config),
            Effect::LoadRecords(RecordFamily::Decisions, RecordSource::Project)
        );
        // A pending composer write blocks scope changes (AC3).
        app.view = View::List;
        app.composer = Some(Composer::new());
        assert!(app.pending_write());
        assert!(!app.open_records_menu());
        assert_eq!(app.view, View::List);
        assert!(!app.open_overview());
        assert_eq!(app.view, View::List);
        // Cancelling the composer releases the guard.
        app.composer = None;
        assert!(app.open_records_menu());
        // Esc from a family returns to the menu, search narrows rows.
        app.set_records(
            vec![
                RecordItem {
                    id: "DOC-1".into(),
                    title: "Guide".into(),
                    meta: String::new(),
                    archived: false,
                    path: None,
                    source: RecordSource::Project,
                    detail: vec!["x".into()],
                    menu: None,
                },
                RecordItem {
                    id: "DOC-2".into(),
                    title: "Other".into(),
                    meta: String::new(),
                    archived: true,
                    path: None,
                    source: RecordSource::Project,
                    detail: vec!["y".into()],
                    menu: None,
                },
            ],
            Some(RecordFamily::Documents),
        );
        app.filters.search = "guide".into();
        assert_eq!(app.visible_records().len(), 1);
        app.filters.search.clear();
        let effect = app.handle_key(key(KeyCode::Char('a')), &config);
        assert!(matches!(effect, Effect::ArchiveRecord(_, _)), "{effect:?}");
        app.record_selected = 1;
        assert_eq!(
            app.handle_key(key(KeyCode::Char('a')), &config),
            Effect::None
        );
        assert!(app.message.unwrap().contains("readonly"));
    }

    #[test]
    fn detail_lines_show_docs_references_and_questions() {
        let mut item = task("TASK-1", "Alpha", "To Do");
        item.documentation = vec!["DOC-1".into()];
        item.references = vec!["decision-1".into()];
        item.questions = vec![hodei_boards_backlog::questions::TaskQuestion {
            index: 1,
            body: "Which approach?".into(),
            created_date: "2026-01-01".into(),
            author: None,
            answer: None,
            decision_id: None,
            pending_decision_id: None,
            promotion_id: None,
        }];
        let joined = detail_lines(&item, &config()).join("\n");
        assert!(joined.contains("Documentation"), "{joined}");
        assert!(joined.contains("DOC-1"), "{joined}");
        assert!(joined.contains("decision-1"), "{joined}");
        assert!(joined.contains("Which approach?"), "{joined}");
        assert!(joined.contains("(unanswered)"), "{joined}");
    }

    #[test]
    fn osc52_payload_is_base64() {
        let mut buf: Vec<u8> = Vec::new();
        copy_osc52(&mut buf, "TASK-1");
        let text = String::from_utf8(buf).unwrap();
        assert!(text.starts_with("\x1b]52;c;"), "{text:?}");
        assert!(text.contains("VEFTSy0x"));
    }

    /// Renders one frame into a fresh `TestBackend` of the given size
    /// and flattens its buffer to text (one rtrimmed line per row) for
    /// golden comparisons. A fresh backend per size mirrors the full
    /// repaint after a resize: the loop ignores `Event::Resize` and
    /// redraws the whole frame at the new area.
    fn rendered_lines(width: u16, height: u16, app: &mut App, config: &BacklogConfig) -> String {
        let mut terminal = Terminal::new(ratatui::backend::TestBackend::new(width, height))
            .expect("test terminal");
        terminal
            .draw(|frame| draw(frame, app, config))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let area = buffer.area;
        let mut out = String::new();
        for y in area.top()..area.bottom() {
            let mut line = String::new();
            for x in area.left()..area.right() {
                line.push_str(buffer[(x, y)].symbol());
            }
            out.push_str(line.trim_end());
            out.push('\n');
        }
        out.trim_end_matches('\n').to_string()
    }

    const JOURNEY_LIST_80: &str = r##"Fixture — Tasks [horizontal]
┌ Tasks (3) ───────────────────────────────────────────────────────────────────┐
│TASK-1 Alpha task                                                             │
│TASK-2 Beta 🚀  review                                                         │
│TASK-3 Gamma fix                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
└──────────────────────────────────────────────────────────────────────────────┘
j/k move · Enter detail · n new · e editor · m my work · / search · s/p/t/u filt"##;
    const JOURNEY_SEARCH_80: &str = r##"Fixture — Tasks [horizontal]  (filters: search:beta)
┌ Tasks (1) ───────────────────────────────────────────────────────────────────┐
│TASK-2 Beta 🚀  review                                                         │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
└──────────────────────────────────────────────────────────────────────────────┘
j/k move · Enter detail · n new · e editor · m my work · / search · s/p/t/u filt"##;
    const JOURNEY_SEARCH_40: &str = r##"Fixture — Tasks [horizontal]  (filters:
┌ Tasks (1) ───────────────────────────┐
│TASK-2 Beta 🚀  review                 │
│                                      │
│                                      │
│                                      │
│                                      │
│                                      │
│                                      │
│                                      │
└──────────────────────────────────────┘
j/k move · Enter detail · n new · e edit"##;
    const JOURNEY_BOARD_80: &str = r##"Fixture — Board [vertical]
┌ To Do (2) ───────────────────────────────────────────────────────────────────┐
│TASK-1 Alpha task                                                             │
│                                                                              │
│TASK-2 Beta 🚀  review                                                         │
│                                                                              │
│                                                                              │
└──────────────────────────────────────────────────────────────────────────────┘
┌ In Progress (1) ─────────────────────────────────────────────────────────────┐
│TASK-3 Gamma fix                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
└──────────────────────────────────────────────────────────────────────────────┘
┌ Done (0) ────────────────────────────────────────────────────────────────────┐
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
│                                                                              │
└──────────────────────────────────────────────────────────────────────────────┘
j/k/h/l move · Enter detail · m move · M recruit · n new · e editor · o overview"##;

    /// AC1 journey (HDB-151 characterization): one durable keyboard
    /// sequence with a simulated resize and exit, pinning the effects,
    /// the OSC 52 payload for the copied id and the exact rendered text
    /// at each step. The golden blocks below were captured from the
    /// pre-extraction baseline, so they must survive the split of
    /// `tui.rs` into keymap/update/render/terminal unchanged.
    #[test]
    fn keyboard_resize_quit_journey_matches_baseline() {
        let config = config();
        let mut app = App::new(
            fixture(),
            &config,
            &Entry::List {
                selected_id: Some("TASK-2".into()),
            },
        );
        assert_eq!(app.selected, 1);
        let list_80 = rendered_lines(80, 24, &mut app, &config);
        assert_eq!(list_80, JOURNEY_LIST_80);

        // Navigation: j moves, a Release event is ignored, k moves
        // back, g goes home.
        assert_eq!(
            app.handle_key(key(KeyCode::Char('j')), &config),
            Effect::None
        );
        assert_eq!(app.selected, 2);
        let mut release = key(KeyCode::Char('j'));
        release.kind = KeyEventKind::Release;
        assert_eq!(app.handle_key(release, &config), Effect::None);
        assert_eq!(app.selected, 2);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('k')), &config),
            Effect::None
        );
        assert_eq!(app.selected, 1);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('g')), &config),
            Effect::None
        );
        assert_eq!(app.selected, 0);

        // Search narrows live to the beta task; Enter closes search.
        assert_eq!(
            app.handle_key(key(KeyCode::Char('/')), &config),
            Effect::None
        );
        for c in "beta".chars() {
            assert_eq!(app.handle_key(key(KeyCode::Char(c)), &config), Effect::None);
        }
        assert_eq!(app.handle_key(key(KeyCode::Enter), &config), Effect::None);
        assert!(!app.searching);
        assert_eq!(app.display_tasks(&config).len(), 1);
        assert_eq!(
            app.selected_task(&config).map(|t| t.id),
            Some("TASK-2".into())
        );

        let search_80 = rendered_lines(80, 24, &mut app, &config);
        assert_eq!(search_80, JOURNEY_SEARCH_80);

        // Copy: the effect payload is the selected id and its OSC 52
        // encoding is the exact base64 bytes for it.
        match app.handle_key(key(KeyCode::Char('y')), &config) {
            Effect::CopyText(text) => {
                assert_eq!(text, "TASK-2");
                let mut buf: Vec<u8> = Vec::new();
                copy_osc52(&mut buf, &text);
                assert_eq!(buf, b"\x1b]52;c;VEFTSy0y\x07");
            }
            other => panic!("expected CopyText, got {other:?}"),
        }

        // Resize: the same state redraws at the smaller size and,
        // resized back, reproduces the 80x24 frame exactly.
        let search_40 = rendered_lines(40, 12, &mut app, &config);
        assert_eq!(search_40, JOURNEY_SEARCH_40);
        assert_eq!(rendered_lines(80, 24, &mut app, &config), search_80);

        // Clearing the search text with Backspace restores all rows.
        assert_eq!(
            app.handle_key(key(KeyCode::Char('/')), &config),
            Effect::None
        );
        for _ in 0..4 {
            assert_eq!(
                app.handle_key(key(KeyCode::Backspace), &config),
                Effect::None
            );
        }
        assert_eq!(app.filters.search, "");
        assert_eq!(app.handle_key(key(KeyCode::Enter), &config), Effect::None);
        assert_eq!(app.display_tasks(&config).len(), 3);
        // Reselect TASK-2 so the board sync below lands on row 1.
        assert_eq!(
            app.handle_key(key(KeyCode::Char('j')), &config),
            Effect::None
        );
        assert_eq!(app.selected, 1);

        // Help opens and Esc returns to the list.
        assert_eq!(
            app.handle_key(key(KeyCode::Char('?')), &config),
            Effect::None
        );
        assert_eq!(app.view, View::Help);
        assert_eq!(app.handle_key(key(KeyCode::Esc), &config), Effect::None);
        assert_eq!(app.view, View::List);

        // Board: Tab syncs to the selected task, j/k/l move, v flips
        // the layout, q quits through the effect seam.
        assert_eq!(app.handle_key(key(KeyCode::Tab), &config), Effect::None);
        assert_eq!(app.view, View::Board);
        assert_eq!(app.board_col, 0);
        assert_eq!(app.board_rows[0], 1);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('j')), &config),
            Effect::None
        );
        assert_eq!(app.board_rows[0], 1);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('k')), &config),
            Effect::None
        );
        assert_eq!(app.board_rows[0], 0);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('l')), &config),
            Effect::None
        );
        assert_eq!(app.board_col, 1);
        assert_eq!(
            app.handle_key(key(KeyCode::Char('v')), &config),
            Effect::None
        );
        assert_eq!(app.layout, BoardLayout::Vertical);

        let board_80 = rendered_lines(80, 24, &mut app, &config);
        assert_eq!(board_80, JOURNEY_BOARD_80);

        assert_eq!(
            app.handle_key(key(KeyCode::Char('q')), &config),
            Effect::Quit
        );
    }
}
