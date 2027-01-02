//! Command-line interface of the local Hodei Boards application.
//!
//! This entry point parses arguments, selects the project and
//! presents results in plain text or versioned JSON; the use cases
//! themselves live in the shared modules (`task_changes`,
//! `task_claims`, `task_context` and peers) behind the CLI, MCP and
//! API surfaces. It covers initialization, configuration, tasks,
//! documents and decisions, change preview/apply and sync, claims,
//! evidence, execution and Fabric receipts, hooks, doctor, work
//! experience, portfolios, the daemon and the MCP stdio server
//! (`mcp start`). Newer surfaces (the browser API, the hosted
//! profiles and the TUI) live in their own modules; this one only
//! forwards to the shared use cases and never invents outcomes:
//! sync results are presented through
//! [`crate::sync_presentation`], which keeps a local success from
//! being shown as a remote confirmation.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use crate::milestone_presentation::present_rename_outcome;
use crate::task_edit_command::{
    parse_task_edit_args, parse_task_edit_indexes, validate_task_edit, TaskEditMode,
};
use crate::task_questions::{
    looks_like_negative_number, parse_positive_question_number, task_answer, task_ask,
};
use crate::watch::{WakePoll, WatchDriver, WatchError};

pub(crate) mod doctor_env;
use hodei_boards_backlog::config::{
    decision_status_values, priority_options, project_values, task_type_values, BacklogConfig,
    ConfigNumber,
};
use hodei_boards_backlog::decisions::Decision;
use hodei_boards_backlog::decisions::{
    format_decision_plain_text, render_decision_list_json, render_decision_view_json,
    validated_question_decision_links, DecisionCreateInput, DecisionStore, DecisionUpdateInput,
};
use hodei_boards_backlog::doctor::{
    CleanupRequest, DoctorHandlers, DoctorReport, DuplicateIdGroup, RepairOutcome, RepairPlan,
    UnreadableRecord,
};
use hodei_boards_backlog::documents::{
    document_selector, Document, DocumentCreateInput, DocumentKind, DocumentStore,
    DocumentUpdateInput,
};
use hodei_boards_backlog::git_write::{self, CommitFailure};
use hodei_boards_backlog::lifecycle::{
    archive_draft, archive_task, delete_decision_confirmed, delete_document_confirmed, delete_task,
    delete_task_confirmed, demote_task, edit_draft, find_task, inspect_lifecycle, list_drafts,
    promote_draft, remove_milestone_confirmed, resolve_draft_path, restore_task, view_draft,
    DeleteConfirmation, LifecycleAction, LifecycleError, LifecycleImpact, LifecycleKind,
};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::milestone_filter::{MilestoneFilterMatcher, MilestoneFilterResolver};
use hodei_boards_backlog::milestones::{
    add_milestone, archive_milestone, build_milestone_buckets, format_task_id_summary,
    list_active_milestones, list_archived_milestones, remove_milestone, rename_milestone,
    restore_milestone, DueDateChange, MilestoneBucket, RenameMilestoneOptions, TaskHandling,
};
use hodei_boards_backlog::mutate::{
    create_task, create_task_with_intent, edit_task, resolve_task_strict, CreateTaskInput,
    CreateTaskIntent, EditTaskInput, MutatedTask, MutationError, Patch, TaskResolution,
    LOCAL_TASK_LOOKUP_HINT, TASK_CREATE_INTENT_OPERATION,
};
use hodei_boards_backlog::project::{
    has_git_repository, initialize_project, normalize_project_backlog_directory,
    resolve_runtime_cwd, ConfigLocation, InitOptions, ProjectContext, ProjectError,
};
use hodei_boards_backlog::promotion::{decision_for_view, promote_answer, PromoteAnswerEdits};
use hodei_boards_backlog::render::{
    normalize_public_date, render_draft_list_json, render_task_list_json, render_task_list_plain,
    render_task_view_json, render_task_view_plain, sort_for_list, summary_of, summary_with_index,
};
use hodei_boards_backlog::search::{
    matches_task_filters, search, search_tasks, LabelMatchMode, SearchCorpus, SearchEntity,
    SearchResult, SearchResultKind, SearchTypes, TaskFilterOptions,
};
use hodei_boards_backlog::status_callback::{
    execute_status_callback, CallbackProfile, StatusCallbackOptions,
};
use hodei_boards_backlog::task::{
    canonical_task_id, load_all_tasks, load_all_tasks_light, load_tasks, parse_task_file,
    perf_load_split_ms, perf_timing_enabled, resolve_task_for_view, sort_tasks, task_readiness,
    ReadinessIndex, Task,
};
use hodei_boards_backlog::{
    build_export_document, existing_extension_fields, extension_import_blocker, parse_extension,
    prepare_import_for_task, update_agent_instruction_file, write_agent_instruction_file,
    AgentInstructionOutcome,
};

macro_rules! println {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}

macro_rules! print {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = write!(std::io::stdout(), $($arg)*);
    }};
}

macro_rules! eprintln {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr(), $($arg)*);
    }};
}

use crate::build_info::version_line;

/// Prints one env-gated phase line (`HDB21_TIMING=1`) for the HDB-21 report.
/// `load_before` is the accumulated read/parse split at phase start, so the
/// line also reports the load split consumed inside the measured window.
/// Inert by default: no timer output when the variable is unset.
fn perf_phase(label: &str, start: Instant, load_before: (f64, f64, f64)) {
    if perf_timing_enabled() {
        let (read_ms, parse_ms, cache_ms) = perf_load_split_ms();
        eprintln!(
            "hdb21-timing phase={} elapsed_ms={:.3} read_ms={:.3} parse_ms={:.3} cache_ms={:.3}",
            label,
            start.elapsed().as_secs_f64() * 1e3,
            read_ms - load_before.0,
            parse_ms - load_before.1,
            cache_ms - load_before.2
        );
    }
}

fn top_usage() -> String {
    format!(
        "{}\n\nhodei-boards — Hodei Boards local CLI\n\nUsage: hodei-boards [OPTIONS] [COMMAND]\n\nOptions:\n  -h, --help     Print this help and exit\n  -V, --version  Print version and build identity and exit\n\nCommands:\n  init [projectName] [options]   Initialize a local Backlog.md-compatible project\n  config get|set|list            Read or update project configuration\n  task list|view|create|edit     Read, create or edit tasks as plain text or versioned JSON\n  task archive|restore|delete    Archive, restore or delete tasks keeping IDs and links\n  task demote                    Move a task back to drafts and release its task ID\n  task explain|claim|renew|release Explain eligibility and reserve tasks with claims\n  task next|why            Choose or explain the next eligible work (reserve with next --claim)\n  task evidence <op> <id>     Link criterion evidence without changing status\n  task run <id> [options]     Run a verification command and record receipt + criterion evidence (R12-RUN)\n  task execution <op> <id>  Emit execution requests and read delivery receipts (HDB-35)\n    task fabric <op> <id>     Associate Fabric runs/publications as Boards evidence (HDB-38)\ndraft list|view|create|edit    Manage drafts by ID as plain text or versioned JSON\n  draft promote|archive          Promote a draft to a task or archive it\n  doc create|update|view|list    Manage Markdown documents by ID or docs-relative path\n  doc search <query>             Search documents with the shared fuzzy index\n  doc archive|restore|delete     Archive, restore or delete managed documents\n  decision create|edit|view|list Manage project decisions by ID\n  decision archive|restore|delete Archive, restore or delete project decisions\n  search [query]              Search tasks, documents and decisions with shared filters\n  sync [options]            Synchronize a previewed change by mode with preview and no involuntary decisions (HDB-77)\n  daemon start|stop|status|ping|notify|recover|resume|install-service|run  Optional background sync daemon over a private user socket (HDB-84)\n  watch --actor <name> --json [options]   Wake feed as NDJSON with cursor, with or without daemon (HDB-369)\n  doctor [--fix] [--yes] [--support] [--metrics] [--json] Diagnose and repair the corpus without losing records; --support prints a redacted bundle (text, or JSON with --json); --metrics prints index measurements\n  hooks status|doctor|install|uninstall|reconcile Manage local Git hook chains (HDB-79) and the Git event registry (HDB-80)\n  worktree start|inspect|cleanup Prepare, verify and preview-clean task worktrees across repos (HDB-86)\n  cleanup [--age days] [--yes] Archive terminal tasks by age, only when confirmed\n  extension export|import        Export or import the portable Hodei extension document\n  interop github preview|apply  Synchronize tasks with GitHub Issues via preview/apply (HDB-377)\n  group create|list|add|remove|delete|projects Manage personal-catalog project groups and scoped project queries (HDB-404)\n  context <id>|explain|bootstrap|bind-session|detach-session [options] Build a context capsule (HDB-30), explain resolution (HDB-67), active project (HDB-384), or compose an agent bootstrap (HDB-87)\n  capabilities discover|describe Discover available capabilities for an actor and version (HDB-89)\n  work my-work|saved-queries|open|panels|sources|shell|projects Work experience: own work, saved queries, deep links, panels (HDB-39)\n  plan iteration|backlog|hierarchy|assign|move-iteration Plan by team and iteration without imposing a process (HDB-40)\n  portfolio list|open|edit|rebuild Multi-project portfolio: blockers and unlockable results without duplicating work (HDB-41)\n  dossier <id> [options]        Work dossier: native, observed and evidence planes without duplicating state (HDB-42)\n  review open|verdict|show <id> Anchored review: package, attributed verdict with freshness, consultation (HDB-375)\n  handoff <id> [options]        Transfer briefing for a second agent: objective, decisions, pending, failed tests, checkpoint (HDB-88)\n  resume <id> [options]         Recover a task since a confirmed point (--since checkpoint): delta or full capsule, adoption assessed (HDB-88)\n  browser [--port N] [--host H] Serve the local API and its events for the original client\n  open [--port N] [--host H] [--no-open] [--idle-seconds N]  Open the verified single local instance for this project (HDB-414)\n  service status|start|stop  Background sync service state (alias of daemon, HDB-414)\n  serve-team [options]        Serve the authenticated team API and gated browser over TLS with separate loopback admin (HDB-281)\n  postgres plan|migrate|observe|ready  Operational PostgreSQL migration cycle: emit plan, apply once, observe readiness, gate the application identity (HDB-426)\n  remote login|use|current|profiles|discover|restore-previous|logout|task Authenticated remote CLI: user profiles over the team server, fail-closed (HDB-287/HDB-387)\n  remote add|list|clone|status|fetch|pull|push|sync Personal remotes and copies without Git in the personal catalog (HDB-365); see 'remote --help'\n  clone <remote>/<space>    Clone or resume a personal copy of a Boards space without Git (HDB-365)\n  fetch|pull|push <remote>  Stage downloads, integrate by field merge, publish pending items with receipt (HDB-365)\n  code-mode-worker [options]  Separate Code Mode team worker process over stdio JSON-lines (HDB-289)\n  board [options]             Kanban board TUI (Markdown on a pipe)\n  overview                    Project statistics TUI (plain text on a pipe)\n  workspace browse            Workspace records browser TUI\n  instructions [guide] [--list]  Show Backlog.md workflow instructions\n  agents --update-instructions   Manage the short Backlog.md CLI nudge in agent instruction files\n  mcp start|config|doctor [options] MCP stdio server, per-client configuration and agent doctor (HDB-290/HDB-434)\n  completion install [--shell <shell>] Install the shell completion script\n\nEnvironment:\n  BACKLOG_CWD   Directory used to resolve the project root (invalid paths fail with exit 1)\n  HODEI_BOARDS_SESSION  Session bound to an active project (context explain --active, bind-session/detach-session)\n  HODEI_BOARDS_CACHE_DIR   Directory for the rebuildable task-read cache (default: $XDG_CACHE_HOME/hodei-boards or ~/.cache/hodei-boards)\n  HODEI_BOARDS_NO_CACHE=1   Disable the rebuildable task-read cache and always read task files directly\n  XDG_CONFIG_HOME/DATA_HOME/STATE_HOME/CACHE_HOME/RUNTIME_DIR  Per-user base dirs for personal descriptors, preferences and cache (native fallbacks; see context explain)\n\nThe local browser API is served with `hodei-boards browser`; it is a single-user local\nsurface without authentication. Task writes are local, filesystem-only and preserving;\nGit commits and batch edits are out of this surface.\n",
        version_line()
    )
}

pub(crate) fn print_help(text: &str) -> ExitCode {
    print!("{text}");
    ExitCode::SUCCESS
}

pub(crate) fn fail(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::from(1)
}

fn fail_exit2(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::from(2)
}

fn report_commit_failure(change: Option<&str>, error: impl std::fmt::Display) -> ExitCode {
    match change {
        Some(change) => eprintln!("{}", CommitFailure::new(change, error)),
        None => eprintln!("{error}"),
    }
    ExitCode::from(1)
}

/// Commits the paths of one applied mutation when auto-commit is enabled.
///
/// The caller prints its success output only after this returns Ok, so a
/// failed commit never reports the command as successful.
fn auto_commit_paths(
    project: &ProjectContext,
    change: Option<&str>,
    message: &str,
    paths: &[PathBuf],
) -> Result<(), ExitCode> {
    if !git_write::auto_commit_enabled(project) {
        return Ok(());
    }
    git_write::add_and_commit(project, message, paths)
        .map_err(|error| report_commit_failure(change, error))
}

/// Stages a move like the oracle (old path with `--all`, new path with `add`)
/// and commits the moved and additional changed paths together.
fn auto_commit_move(
    project: &ProjectContext,
    change: Option<&str>,
    message: &str,
    previous: &Path,
    new_path: &Path,
    also_changed: &[PathBuf],
) -> Result<(), ExitCode> {
    if !git_write::auto_commit_enabled(project) {
        return Ok(());
    }
    git_write::commit_written_file(project, message, Some(previous), new_path, also_changed)
        .map_err(|error| report_commit_failure(change, error))
}

/// Commits a created record, rolling it back when its commit fails, like the oracle.
///
/// Rollback restores the index only while it still holds the entries this
/// operation staged, and removes the file only while its content is still the
/// one the creation wrote. A file changed by a hook or a peer is preserved and
/// reported instead of being deleted.
fn auto_commit_created(
    project: &ProjectContext,
    message: &str,
    path: &Path,
    task_file: bool,
    task_id: &str,
) -> Result<(), ExitCode> {
    if !git_write::auto_commit_enabled(project) {
        return Ok(());
    }
    let created_content = fs::read(path).ok();
    let previous_index = match git_write::read_index_snapshot(project, path) {
        Ok(snapshot) => snapshot,
        Err(error) => return Err(fail(&error.to_string())),
    };
    let mut generated_index: Option<git_write::IndexSnapshot> = None;
    let committed = if task_file {
        git_write::add_and_commit_task_file_with_staged(project, message, path, |snapshot| {
            generated_index = Some(snapshot);
        })
    } else {
        git_write::stage_add_file(project, path).and_then(|()| {
            let snapshot = git_write::read_index_snapshot(project, path)?;
            generated_index = Some(snapshot);
            git_write::commit_files(project, message, &[path.to_path_buf()])
        })
    };
    match committed {
        Ok(()) => Ok(()),
        Err(error) => {
            let mut index_restored = true;
            if let Some(expected) = &generated_index {
                match git_write::restore_index_snapshot_if_matches(
                    project,
                    path,
                    expected,
                    &previous_index,
                ) {
                    Ok(value) => index_restored = value,
                    Err(rollback_error) => {
                        return Err(fail(&format!(
                            "Task creation failed and cleanup also failed: {rollback_error}"
                        )));
                    }
                }
            }
            let current_content = match fs::read(path) {
                Ok(content) => Some(content),
                Err(io_error) if io_error.kind() == std::io::ErrorKind::NotFound => None,
                Err(io_error) => {
                    return Err(fail(&format!(
                        "Task creation failed and cleanup also failed: {io_error}"
                    )));
                }
            };
            let working_restored = if current_content.is_none() {
                true
            } else if index_restored
                && created_content.is_some()
                && current_content == created_content
            {
                match fs::remove_file(path) {
                    Ok(()) => true,
                    Err(io_error) => {
                        return Err(fail(&format!(
                            "Task creation failed and cleanup also failed: {io_error}"
                        )));
                    }
                }
            } else {
                false
            };
            if !working_restored || !index_restored {
                if !index_restored {
                    return Err(fail(&format!(
                        "Task creation failed, and Backlog no longer owned the staged entry for {}. The task file and staged Git state were preserved, {} remains in use, and manual Git review is required before retrying.",
                        path.display(),
                        task_id
                    )));
                }
                return Err(fail(&format!(
                    "Task creation failed, and cleanup could not safely remove the changed file at {}. Your changes were preserved. Review or remove the preserved file before retrying because {} remains in use.",
                    path.display(),
                    task_id
                )));
            }
            Err(fail(&error.to_string()))
        }
    }
}

/// Resolves task or draft files matching the given IDs inside the working copy.
fn record_paths_for_ids(project: &ProjectContext, ids: &[String]) -> Vec<PathBuf> {
    if ids.is_empty() {
        return Vec::new();
    }
    let mut directories = vec![
        project.tasks_dir(),
        project.archived_tasks_dir(),
        project.backlog_path.join("completed"),
        project.drafts_dir(),
        project.archived_drafts_dir(),
    ];
    directories.retain(|directory| directory.is_dir());
    let lowered: Vec<String> = ids.iter().map(|id| id.to_lowercase()).collect();
    let mut paths: Vec<PathBuf> = Vec::new();
    for directory in directories {
        let Ok(entries) = fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|value| value.to_str()) else {
                continue;
            };
            let file_id = name.split(" - ").next().unwrap_or(name).to_lowercase();
            if lowered.contains(&file_id) && !paths.contains(&path) {
                paths.push(path);
            }
        }
    }
    paths
}

fn markdown_files(directory: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|extension| extension == "md"))
        .collect();
    paths.sort();
    paths
}

fn task_edit_commit_message(change: Option<&str>, error: impl std::fmt::Display) -> String {
    match change {
        Some(change) => CommitFailure::new(change, error).to_string(),
        None => error.to_string(),
    }
}

/// Commits one edited record and returns the failure message the oracle would
/// report for it, so callers can either fail the command or record the task
/// failure in a batch without stopping the remaining tasks.
pub(crate) fn commit_task_edit_result(
    project: &ProjectContext,
    previous_path: Option<&Path>,
    result: &MutatedTask,
    draft_mode: bool,
) -> Result<(), String> {
    if !git_write::auto_commit_enabled(project) {
        return Ok(());
    }
    let renamed = previous_path.is_some_and(|previous| previous != result.file_path.as_path());
    if draft_mode {
        if renamed {
            let previous = previous_path.expect("renamed draft has a previous path");
            return git_write::commit_written_file(
                project,
                &format!("Update draft {}", result.task.id),
                Some(previous),
                &result.file_path,
                &[],
            )
            .map_err(|error| error.to_string());
        }
        return git_write::add_and_commit(
            project,
            &format!("{} - Update draft {}", result.task.id, result.task.id),
            &[result.file_path.clone()],
        )
        .map_err(|error| error.to_string());
    }
    if renamed {
        let previous = previous_path.expect("renamed task has a previous path");
        let change = format!("Task {} was renamed", result.task.id);
        return git_write::commit_written_file(
            project,
            &format!("Update task {}", result.task.id),
            Some(previous),
            &result.file_path,
            &[],
        )
        .map_err(|error| task_edit_commit_message(Some(&change), error));
    }
    let message = format!("Update task {}", result.task.id);
    git_write::add_and_commit_task_file(project, &message, &result.file_path)
        .map_err(|error| error.to_string())
}

/// Runs the configured status-change callback for a real status transition.
///
/// Only the trusted local compatible CLI profile exposes callbacks; failures
/// are reported on stderr and never block the persisted status change.
fn run_status_change_callback(
    project: &ProjectContext,
    task: &Task,
    old_status: &str,
    new_status: &str,
) {
    if old_status == new_status {
        return;
    }
    let command = task
        .on_status_change
        .clone()
        .or_else(|| project.config.on_status_change.clone());
    let Some(command) = command else {
        return;
    };
    let result = execute_status_callback(
        CallbackProfile::LocalCompatible,
        &StatusCallbackOptions {
            command,
            task_id: task.id.clone(),
            old_status: old_status.to_string(),
            new_status: new_status.to_string(),
            task_title: task.title.clone(),
            cwd: project.root.clone(),
        },
    );
    if !result.success {
        eprintln!(
            "Status change callback failed for {}: {}",
            task.id,
            result.error.as_deref().unwrap_or("Unknown error")
        );
        if let Some(output) = &result.output {
            eprintln!("Callback output: {output}");
        }
    }
}

/// Environment carrying the workspace manifest for this invocation only.
///
/// The CLI is one-shot, so the selection a command makes through
/// `--workspace-file` (or a `workspace doc|decision` delegation) is
/// passed to the records helpers through the process environment and
/// never shared with another invocation.
const WORKSPACE_FILE_ENV: &str = "HODEI_BOARDS_WORKSPACE_FILE";

fn workspace_records_context(
    file: &Path,
    redact_errors: bool,
) -> Result<ProjectContext, ExitCode> {
    let location = hodei_boards_backlog::workspace::workspace_record_location(file).map_err(
        |message| report_project_context_error(&message, redact_errors),
    )?;
    Ok(ProjectContext {
        root: location.root.clone(),
        backlog_dir_name: location.records_directory.clone(),
        backlog_path: location.root.join(&location.records_directory),
        config_path: file.to_path_buf(),
        config_source: ConfigLocation::Folder,
        config: BacklogConfig::default(),
        config_written: false,
        checkout: None,
    })
}

pub(crate) fn project_context() -> Result<ProjectContext, ExitCode> {
    project_context_inner(false)
}

/// `project_context` for `doctor --support` (HDB-302): the failure goes
/// to stderr through the support redactor with `$HOME` collapsed, so a
/// bundle captured together with its stderr carries no raw paths or
/// secret-looking values. Every other command keeps the raw message.
pub(crate) fn project_context_for_support() -> Result<ProjectContext, ExitCode> {
    project_context_inner(true)
}

fn project_context_inner(redact_errors: bool) -> Result<ProjectContext, ExitCode> {
    if let Ok(file) = std::env::var(WORKSPACE_FILE_ENV) {
        if !file.trim().is_empty() {
            return workspace_records_context(Path::new(&file), redact_errors);
        }
    }
    ProjectContext::open_runtime(None)
        .map_err(|error| report_project_context_error(&error.to_string(), redact_errors))
}

/// Prints a project resolution failure on stderr, redacted only on the
/// `--support` path; other commands keep their historical raw message.
fn report_project_context_error(message: &str, redact_errors: bool) -> ExitCode {
    if redact_errors {
        fail(&support_redact(&support_collapse_home_text(message)))
    } else {
        fail(message)
    }
}

fn parse_bool(value: &str, key: &str) -> Result<bool, String> {
    match value.to_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(format!("{key} must be true or false")),
    }
}

fn parse_positive(value: &str, key: &str) -> Result<i64, String> {
    match ConfigNumber::parse_decimal_prefix(value) {
        ConfigNumber::Int(number) if number > 0 => Ok(number),
        _ => Err(format!("{key} must be a positive number")),
    }
}

fn parse_non_negative(value: &str, key: &str) -> Result<i64, String> {
    match ConfigNumber::parse_decimal_prefix(value) {
        ConfigNumber::Int(number) if number >= 0 => Ok(number),
        _ => Err(format!("{key} must be a non-negative number.")),
    }
}

fn is_negative_number(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('-') else {
        return false;
    };
    !rest.is_empty()
        && rest
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_digit() || ch == '.')
        && rest.parse::<f64>().is_ok()
}

/// Runs the CLI with arguments without the program name.
/// Help text of the MCP command.
pub const MCP_HELP: &str = "Usage: hodei-boards mcp start [options]\n       hodei-boards mcp config [options]\n       hodei-boards mcp doctor [options]\n\nStart the MCP server using the stdio transport, generate the\nper-client configuration that spawns it (HDB-290), or diagnose\nevery agent connection read-only with doctor (HDB-434).\nThe server exposes the project tools and the workflow resources of the\nBacklog.md contract. In a workspace it exposes the workspace tools instead:\nproject routing by key and the records owned by the workspace.\n\nOptions (start):\n  --cwd <path>      Directory to resolve the Backlog root from (overrides BACKLOG_CWD)\n  --workspace-file <path>  Workspace manifest to serve\n  --workspace-project <key>  Serve only this workspace project\n  --debug           Enable debug logging on stderr\n  -h, --help        Display this help\n\nOptions (config): see 'hodei-boards mcp config --help'.\nOptions (doctor): see 'hodei-boards mcp doctor --help'.\n\nEffects:\n  Serves the project of the working directory, or follows the client roots when\n  the root is not pinned. stdout carries only protocol messages.\n";

/// Help text of the MCP config subcommand (HDB-290).
pub const MCP_CONFIG_HELP: &str = "Usage: hodei-boards mcp config [options]\n\nGenerate the JSON configuration for a local MCP client to spawn this\nbinary as a stdio server pinned to one explicit project or workspace.\nThe document is printed to stdout, or written to --output <path>.\nEvery path in it is absolute: the command is the installed binary\n(this executable, or --binary), and the target is pinned through\n--cwd / --workspace-file arguments, the process working directory\nand a minimal environment holding only the pinning variable. The\nspawned server runs directly, without a shell. Deleting the\ngenerated configuration file never deletes project data.\n\nOptions:\n  --client <kind>   Client dialect: generic, claude, cursor, qwen\n                    (mcpServers), vscode (servers) or codex (TOML\n                    mcp_servers); default generic\n  --name <name>     Server key inside the configuration (default hodei-boards)\n  --binary <path>   Binary to spawn (default: this installed executable)\n  --cwd <path>      Project root to pin (default: project of the\n                    current directory); a subdirectory resolves to\n                    its exact project root\n  --workspace-file <path>  Workspace manifest to pin instead of a project\n  --workspace-project <key>  Pin one workspace project by key;\n                    requires an explicit --workspace-file\n  --output <path>   Write the generated document to this new file\n                    instead of stdout (JSON, or TOML for codex)\n  --detect          List personal client profiles (Claude Code,\n                    Codex, Qwen, Cursor; VS Code is explicit-path\n                    only) with path, existence and dialect; file\n                    contents are never read or printed. --client\n                    optionally filters the list\n  --in-place <path> Preview, apply or undo the single server entry\n                    inside an existing personal configuration file\n  --preview         With --in-place, print the action, file sha256\n                    values and a diff without writing anything\n  --undo            With --in-place, remove only this server entry\n  --if-match-sha256 <hex>  With --in-place, refuse when the file no\n                    longer matches the previewed sha256\n  -h, --help        Display this help\n\nIn-place application splices only this server entry (mcpServers\nfor Claude/Cursor/Qwen, servers for VS Code, [mcp_servers.<name>]\nfor Codex) and preserves every other key, server and comment\nbyte for byte. Re-applying is a no-op, undo is idempotent, and a\nstale --if-match-sha256 rejects the edit untouched. --in-place\nrefuses paths inside the pinned project or workspace, and the\nentry never carries a permanent token or URL: it spawns the\nbinary over stdio with only the pinning environment. The\nproprietary Claude Code, Codex and Qwen client binaries are not\nexercised by this command; the generated stdio entry is proven\nby spawning this binary directly.\n\nExit 1 with the reason on stderr and nothing on stdout when the\nbinary, project, workspace file or project key does not exist or\nis ambiguous, so a refused configuration can never be used by\nmistake. Choose exactly one target: --cwd or --workspace-file.\n";

/// Help text of the MCP doctor subcommand (HDB-434): read-only
/// agent diagnosis. No paths, titles or credentials are printed.
pub const MCP_DOCTOR_HELP: &str = "Usage: hodei-boards mcp doctor [options]\n\nDiagnose the effective connection of each agent (the agent\ndoctor): client configuration, stdio and HTTP transport,\nauthentication, permissions and local replica age. It runs\nonly reads (initialize, tools/list and the authenticated\nproject probe), never reserves tasks and never writes. The\nreport is shareable: it contains stable codes and next steps\nonly, never private paths, task titles or credential values,\nand text and JSON give the same next step for every check.\nIt consumes the general doctor environment diagnosis\n(HDB-422) for the replica and environment checks.\n\nOptions:\n  --config <path>    Diagnose this one client configuration\n                    file instead of the detected profiles\n  --client <kind>    Dialect of --config: generic, vscode or\n                    codex (and the profile names mcp config\n                    accepts); default generic\n  --name <name>      Server key inside the configuration\n                    (default hodei-boards)\n  --cwd <path>       Project the entries are expected to pin\n                    (default: project of the current directory)\n  --profiles <path>  Remote profiles file to probe over HTTP\n                    (default: the remote CLI profiles file)\n  --remote-profile <name>  Named remote profile instead of\n                    the selected one\n  --json             Print the same checks as versioned JSON\n  -h, --help         Display this help\n\nExit 1 when any check fails; warnings and informational\nchecks (for example a detected client that is simply not\nconfigured, or no remote profile) do not fail the command.\nA missing explicit --config, a stale entry, an unresponsive\nstdio transport, a TLS failure, a denied identity (401/403),\na credential problem or a down service each fail with their\nown stable code and next step.\n";

/// Help text of the agents command, matching the pinned oracle output.
const AGENTS_HELP: &str = "Usage: backlog agents [options]\n\nmanage the short Backlog.md CLI nudge in agent instruction files\n\nOptions:\n  --update-instructions  update the Backlog.md CLI nudge in agent instruction\n                         files while preserving existing content\n  -h, --help             display help for command\n\n\nInput schema:\nRequired fields:\n  - None\nOptional fields:\n  - --update-instructions: Boolean - Interactively select instruction files and refresh the short Backlog.md CLI nudge\nReads:\n  - Project config and existing agent instruction files when updating\nWrites:\n  - Creates or updates the managed Backlog.md CLI nudge in selected instruction files; preserves existing content outside the managed block. Workspace setup records a custom manifest filename in .backlog-workspace beside the manifest.\nOutput:\n  - Interactive file selection followed by created, updated, or unchanged file summary\nExamples:\n  backlog agents --update-instructions\n\n";

/// Help text of the instructions command.
const INSTRUCTIONS_HELP: &str = "Usage: hodei-boards instructions [options] [guide]\n\nShow Backlog.md workflow instructions.\n\nOptions:\n  --list     List available instruction guides\n  -h, --help Display this help\n";

/// Guides printed by the instructions command, in the order of the oracle index.
const CLI_INSTRUCTIONS: [(&str, &str, &str); 6] = [
    (
        "overview",
        "Required first read before answering any user request",
        include_str!("../assets/cli-instructions/overview.md"),
    ),
    (
        "task-creation",
        "How to search, scope, and create tasks",
        include_str!("../assets/cli-instructions/task-creation.md"),
    ),
    (
        "task-execution",
        "How to plan, update, and work through tasks",
        include_str!("../assets/cli-instructions/task-execution.md"),
    ),
    (
        "task-finalization",
        "How to verify, summarize, and finish work",
        include_str!("../assets/cli-instructions/task-finalization.md"),
    ),
    (
        "init-required",
        "How to initialize Backlog.md in this directory",
        include_str!("../assets/cli-instructions/init-required.md"),
    ),
    (
        "guided-tours",
        "Isolated first-run tours linked to real capabilities",
        include_str!("../assets/cli-instructions/guided-tours.md"),
    ),
];

/// Formats the index of available instruction guides.
fn format_instruction_guide_index() -> String {
    let mut lines: Vec<String> = vec![
        "Backlog.md instructions".to_string(),
        String::new(),
        "Start here:".to_string(),
        format!(
            "  {} {}",
            "'backlog instructions overview'".to_string()
                + &" ".repeat(42usize - "'backlog instructions overview'".len()),
            "Required first read before answering any user request"
        ),
        format!(
            "  {} {}",
            "'backlog <command> --help'".to_string()
                + &" ".repeat(42usize - "'backlog <command> --help'".len()),
            "Show options, fields, and examples"
        ),
        String::new(),
        "Guides:".to_string(),
    ];
    for (key, description, _) in CLI_INSTRUCTIONS {
        lines.push(format!("  {key}"));
        lines.push(format!("    'backlog instructions {key}'"));
        lines.push(format!("      -> {description}"));
    }
    lines.push(String::new());
    lines.join("\n")
}

/// Reads the configuration used to render task IDs and types in the guides.
fn instruction_config() -> hodei_boards_backlog::config::BacklogConfig {
    let cwd = resolve_runtime_cwd(None).unwrap_or_else(|_| std::path::PathBuf::from("."));
    match ProjectContext::open(&cwd) {
        Ok(project) => project.config,
        Err(_) => hodei_boards_backlog::config::BacklogConfig::default(),
    }
}

/// Replaces configured task IDs and types in a guide, like the oracle help schema.
fn render_configured_task_ids(text: &str) -> String {
    let config = instruction_config();
    let task_types = hodei_boards_backlog::config::task_type_values(&config);
    let prefix = config
        .task_prefix
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("task")
        .to_uppercase();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0usize;
    while index < bytes.len() {
        if text[index..].starts_with("{{TASK_TYPE:") {
            if let Some(rest) = text[index + "{{TASK_TYPE:".len()..].split_once("}}") {
                if !rest.0.is_empty() && rest.0.chars().all(|ch| ch.is_ascii_digit()) {
                    let parsed = rest.0.parse::<usize>().unwrap_or(0);
                    let value = task_types
                        .get(parsed.saturating_sub(1))
                        .cloned()
                        .unwrap_or_else(|| "<configured task type>".to_string());
                    out.push_str(&format!("\"{value}\""));
                    index += "{{TASK_TYPE:".len() + rest.0.len() + 2;
                    continue;
                }
            }
        }
        if text[index..].starts_with("{{TASK_ID:") {
            if let Some(rest) = text[index + "{{TASK_ID:".len()..].split_once("}}") {
                if !rest.0.is_empty() && rest.0.chars().all(|ch| ch.is_ascii_digit() || ch == '.') {
                    out.push_str(&format!("{prefix}-{}", rest.0));
                    index += "{{TASK_ID:".len() + rest.0.len() + 2;
                    continue;
                }
            }
        }
        let boundary_before = index == 0 || !is_word_byte(bytes[index - 1]);
        if boundary_before
            && (text[index..].starts_with("BACK-") || text[index..].starts_with("TASK-"))
        {
            let start = index + 5;
            let mut end = start;
            let mut last_was_dot = false;
            while end < bytes.len() {
                let byte = bytes[end];
                if byte.is_ascii_digit() {
                    end += 1;
                    last_was_dot = false;
                } else if byte == b'.' && !last_was_dot && end > start {
                    end += 1;
                    last_was_dot = true;
                } else {
                    break;
                }
            }
            let boundary_after = end == bytes.len() || !is_word_byte(bytes[end]);
            if end > start && bytes[end - 1].is_ascii_digit() && boundary_after {
                out.push_str(&format!("{prefix}-{}", &text[start..end]));
                index = end;
                continue;
            }
        }
        let Some(ch) = text[index..].chars().next() else {
            break;
        };
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

/// Whether a byte can be part of a word for word-boundary checks.
fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Runs the instructions command.
fn run_instructions(args: &[String]) -> ExitCode {
    let mut list = false;
    let mut guide: Option<String> = None;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return print_help(INSTRUCTIONS_HELP),
            "--list" => list = true,
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            other => guide = Some(other.to_string()),
        }
    }
    if list || guide.is_none() {
        print!("{}", format_instruction_guide_index());
        return ExitCode::SUCCESS;
    }
    let guide = guide.expect("the presence of a guide was checked");
    let Some((_, _, text)) = CLI_INSTRUCTIONS.iter().find(|(key, _, _)| *key == guide) else {
        eprintln!("Unknown instruction guide: {guide}");
        eprintln!("Valid guides: overview, task-creation, task-execution, task-finalization, init-required, guided-tours");
        eprintln!("Run \x60backlog instructions\x60 to see available guides.");
        return ExitCode::from(1);
    };
    if guide == "overview"
        && std::env::var(WORKSPACE_FILE_ENV).is_ok_and(|value| !value.trim().is_empty())
    {
        print!("{}\n", WORKSPACE_GUIDE.trim_end());
        return ExitCode::SUCCESS;
    }
    let rendered = render_configured_task_ids(text);
    print!(
        "{}",
        if rendered.ends_with('\n') {
            rendered
        } else {
            format!("{rendered}\n")
        }
    );
    ExitCode::SUCCESS
}

fn json_string(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string())
}

/// Extracts `--file <path>` pairs from workspace record arguments; the
/// manifest choice belongs to the workspace group, not the record parser.
fn take_workspace_file(args: &[String]) -> (Option<String>, Vec<String>) {
    let mut file: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--file" {
            if let Some(value) = args.get(index + 1) {
                file = Some(value.clone());
                index += 2;
                continue;
            }
        }
        if let Some(value) = arg.strip_prefix("--file=") {
            file = Some(value.to_string());
            index += 1;
            continue;
        }
        rest.push(arg.clone());
        index += 1;
    }
    (file, rest)
}

fn resolve_records_manifest(explicit: Option<&str>) -> Result<PathBuf, ExitCode> {
    let cwd = resolve_runtime_cwd(None).map_err(|error| fail(&error.to_string()))?;
    let from_env = std::env::var(WORKSPACE_FILE_ENV)
        .ok()
        .filter(|value| !value.trim().is_empty());
    let chosen = explicit.map(str::to_string).or(from_env);
    hodei_boards_backlog::workspace::resolve_workspace_file(&cwd, chosen.as_deref())
        .map_err(|message| fail(&message))
}

/// Runs the workspace command group: project listing, workspace-owned
/// records, decision promotion and the terminal records browser.
fn run_workspace(args: &[String]) -> ExitCode {
    let Some(command) = args.first().map(String::as_str) else {
        print!("{WORKSPACE_HELP}");
        return ExitCode::SUCCESS;
    };
    match command {
        "-h" | "--help" => print_help(WORKSPACE_HELP),
        "list" => run_workspace_list(&args[1..]),
        "browse" => {
            let (explicit, rest) = take_workspace_file(&args[1..]);
            if rest.iter().any(|arg| arg == "-h" || arg == "--help") {
                return print_help(WORKSPACE_BROWSE_HELP);
            }
            run_workspace_browse_cmd(explicit.as_deref())
        }
        "doc" | "docs" => {
            let (explicit, rest) = take_workspace_file(&args[1..]);
            if matches!(
                rest.first().map(String::as_str),
                Some("-h" | "--help" | "help")
            ) {
                return print_help(WORKSPACE_DOC_HELP);
            }
            let manifest = match resolve_records_manifest(explicit.as_deref()) {
                Ok(path) => path,
                Err(code) => return code,
            };
            std::env::set_var(WORKSPACE_FILE_ENV, &manifest);
            run_doc(&rest)
        }
        "decision" | "decisions" => {
            let (explicit, rest) = take_workspace_file(&args[1..]);
            if matches!(
                rest.first().map(String::as_str),
                Some("-h" | "--help" | "help")
            ) {
                return print_help(WORKSPACE_DECISION_HELP);
            }
            let manifest = match resolve_records_manifest(explicit.as_deref()) {
                Ok(path) => path,
                Err(code) => return code,
            };
            if rest.first().is_some_and(|arg| arg == "promote") {
                let positionals: Vec<&String> = rest[1..]
                    .iter()
                    .filter(|arg| !arg.starts_with('-'))
                    .collect();
                if positionals.len() != 2 {
                    return fail(
                        "error: decision promote requires a project key and a decision ID",
                    );
                }
                return match hodei_boards_backlog::workspace::promote_workspace_decision(
                    &manifest,
                    positionals[0],
                    positionals[1],
                    None,
                ) {
                    Ok(decision) => {
                        println!(
                            "Moved {}/{} to the workspace as {}.",
                            positionals[0], positionals[1], decision.id
                        );
                        ExitCode::SUCCESS
                    }
                    Err(error) => fail(&error.to_string()),
                };
            }
            std::env::set_var(WORKSPACE_FILE_ENV, &manifest);
            run_decision(&rest)
        }
        other if other.starts_with('-') => fail(&format!(
            "error: unknown option '{other}'\nRun with --help to see accepted fields and examples."
        )),
        other => fail(&format!("error: unknown command '{other}'")),
    }
}

const WORKSPACE_BROWSE_HELP: &str = "Usage: hodei-boards workspace browse [--file <path>]\n\nOpen workspace documents and decisions in the terminal. Requires an interactive terminal.\n";

/// Runs `workspace browse`: the terminal workspace records browser.
fn run_workspace_browse_cmd(explicit: Option<&str>) -> ExitCode {
    let manifest = match resolve_records_manifest(explicit) {
        Ok(path) => path,
        Err(code) => return code,
    };
    if !crate::tui::interactive_terminal() {
        return fail("Workspace browse requires an interactive terminal.");
    }
    match crate::tui::run_workspace_browse(manifest) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => fail(&message),
    }
}

const OVERVIEW_HELP: &str = "Usage: hodei-boards overview\n\nDisplay project statistics and metrics. On a terminal this opens the overview TUI; on a pipe it prints plain text.\n";

/// Runs `overview`: statistics TUI on a terminal, plain text on a pipe.
fn run_overview_cmd(args: &[String]) -> ExitCode {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        return print_help(OVERVIEW_HELP);
    }
    let project = match ProjectContext::open_runtime(None) {
        Ok(project) => project,
        Err(_) => {
            return fail("No backlog project found. Initialize one first with: backlog init");
        }
    };
    let started = std::time::Instant::now();
    let tasks = match hodei_boards_backlog::task::load_tasks(&project) {
        Ok(tasks) => tasks,
        Err(error) => return fail(&error.to_string()),
    };
    let drafts = hodei_boards_backlog::lifecycle::list_drafts(&project).len();
    let stats_ms = started.elapsed().as_millis();
    println!(
        "\nPerformance summary: Total time {}ms (stats calculation: {}ms)",
        started.elapsed().as_millis(),
        stats_ms
    );
    if !crate::tui::interactive_terminal() {
        print!(
            "{}",
            crate::tui::render_overview_plain(&tasks, drafts, &project.config)
        );
        return ExitCode::SUCCESS;
    }
    match crate::tui::run_overview(project) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => fail(&message),
    }
}

/// Root entry printed with no command, mirroring the snapshot sections
/// (workspace, uninitialized, or initialized project).
fn root_entry() -> String {
    let cwd = resolve_runtime_cwd(None).unwrap_or_default();
    let in_workspace = matches!(
        hodei_boards_backlog::workspace::find_backlog_context(&cwd, None),
        Ok(Some(
            hodei_boards_backlog::workspace::BacklogContext::Workspace(_)
        ))
    );
    let initialized = ProjectContext::open_runtime(None).is_ok();
    let mut out = String::from(
        "hodei-boards — Hodei Boards local CLI\n\nUsage: hodei-boards [OPTIONS] [COMMAND]\n\n",
    );
    if in_workspace {
        out.push_str("Workspace:\n");
        out.push_str("  hodei-boards workspace list            List projects and their keys\n");
        out.push_str("  hodei-boards --workspace-project <key> board  Open a project board\n");
        out.push_str("  hodei-boards workspace browse        Open the workspace records browser\n");
    } else if !initialized {
        out.push_str("This directory is not initialized for Backlog.md.\n\n");
        out.push_str("Project setup:\n");
        out.push_str(
            "  hodei-boards init                    Initialize Backlog.md interactively\n",
        );
        out.push_str("  hodei-boards init --defaults         Initialize with default settings\n");
        out.push_str("  hodei-boards init --no-git           Initialize without Git integration\n");
    } else {
        out.push_str("Common workflow:\n");
        out.push_str(
            "  hodei-boards search \"query\" --plain                 Search tasks, docs, and decisions\n",
        );
        out.push_str("  hodei-boards task list --plain                      List tasks\n");
        out.push_str("  hodei-boards task view TASK-123 --plain             Read task context\n");
        out.push_str("  hodei-boards task create \"Title\" -d \"Description\"   Create a task\n");
        out.push_str(
            "  hodei-boards board                                  Open the TUI Kanban board\n",
        );
        out.push_str(
            "  hodei-boards overview                               Open the project overview\n",
        );
        out.push_str(
            "  hodei-boards browser                                Open the Web UI Kanban board\n",
        );
    }
    out.push_str("\nLocal instructions:\n");
    out.push_str("  hodei-boards instructions                          List workflow guides\n");
    out.push_str(
        "  hodei-boards instructions overview                 Required first read before answering any user request\n",
    );
    out.push_str(
        "  hodei-boards instructions task-creation            How to search, scope, and create tasks\n",
    );
    out.push_str(
        "  hodei-boards instructions task-execution           How to plan, update, and work through tasks\n",
    );
    out.push_str(
        "  hodei-boards instructions task-finalization        How to verify, summarize, and finish work\n",
    );
    out.push_str(
        "  hodei-boards instructions init-required            How to initialize Backlog.md in this directory\n",
    );
    out.push_str("\nCommand help:\n");
    out.push_str("  hodei-boards <command> --help        Show options, fields, and examples\n");
    out.push_str("\nDocs: https://backlog.md\n");
    out
}

fn run_workspace_list(args: &[String]) -> ExitCode {
    let (explicit, rest) = take_workspace_file(args);
    let mut json = false;
    for arg in &rest {
        match arg.as_str() {
            "-h" | "--help" => return print_help(WORKSPACE_HELP),
            "--json" => json = true,
            "--plain" => {}
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            other => return fail(&format!("error: unexpected argument '{other}'")),
        }
    }
    let manifest = match resolve_records_manifest(explicit.as_deref()) {
        Ok(path) => path,
        Err(code) => return code,
    };
    let projects = match hodei_boards_backlog::workspace::read_workspace_projects(&manifest) {
        Ok(projects) => projects,
        Err(message) => return fail(&message),
    };
    let summaries: Vec<_> = projects
        .iter()
        .map(hodei_boards_backlog::workspace::read_workspace_project_summary)
        .collect();
    if json {
        let mut out = String::from(
            "{\n  \"schemaVersion\": 1,\n  \"kind\": \"workspace-list\",\n  \"projects\": ",
        );
        if summaries.is_empty() {
            out.push_str("[]\n}\n");
            print!("{out}");
            return ExitCode::SUCCESS;
        }
        out.push_str("[\n");
        for (index, summary) in summaries.iter().enumerate() {
            if index > 0 {
                out.push_str(",\n");
            }
            let mut fields: Vec<String> = vec![
                format!("\"id\": {}", json_string(&summary.id)),
                format!("\"name\": {}", json_string(&summary.name)),
                format!(
                    "\"path\": {}",
                    json_string(&summary.path.display().to_string())
                ),
            ];
            if let Some(prefix) = &summary.task_prefix {
                fields.push(format!("\"taskPrefix\": {}", json_string(prefix)));
            }
            if let Some(counts) = &summary.status_counts {
                if counts.is_empty() {
                    fields.push("\"statusCounts\": {}".to_string());
                } else {
                    let pairs: Vec<String> = counts
                        .iter()
                        .map(|(status, count)| {
                            format!(
                                "        {status_key}: {count}",
                                status_key = json_string(status)
                            )
                        })
                        .collect();
                    fields.push(format!(
                        "\"statusCounts\": {{\n{}\n      }}",
                        pairs.join(",\n")
                    ));
                }
            }
            if let Some(error) = &summary.error {
                fields.push(format!("\"error\": {}", json_string(error)));
            }
            out.push_str("    {\n      ");
            out.push_str(&fields.join(",\n      "));
            out.push_str("\n    }");
        }
        out.push_str("\n  ]\n}\n");
        print!("{out}");
        return ExitCode::SUCCESS;
    }
    if summaries.is_empty() {
        println!("No projects in this workspace.");
        return ExitCode::SUCCESS;
    }
    for summary in &summaries {
        println!(
            "{} ({}) — {}",
            summary.name,
            summary.id,
            summary.path.display()
        );
        if let Some(error) = &summary.error {
            println!("  {error}");
        } else {
            let counts = summary
                .status_counts
                .as_ref()
                .map(|counts| {
                    counts
                        .iter()
                        .map(|(status, count)| format!("{status}: {count}"))
                        .collect::<Vec<_>>()
                        .join("  ")
                })
                .unwrap_or_default();
            println!(
                "  Prefix: {}   {}",
                summary.task_prefix.as_deref().unwrap_or_default(),
                counts
            );
        }
    }
    ExitCode::SUCCESS
}

/// Runs the agents command.
fn run_agents(args: &[String]) -> ExitCode {
    let mut update = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return print_help(AGENTS_HELP),
            "--update-instructions" => update = true,
            other => return fail(&format!("error: unknown option '{other}'")),
        }
    }
    if !update {
        print!("{}", AGENTS_HELP);
        return ExitCode::SUCCESS;
    }
    let cwd = match resolve_runtime_cwd(None) {
        Ok(path) => path,
        Err(error) => {
            eprintln!("Failed to update agent instructions");
            eprintln!("{error}");
            return ExitCode::from(1);
        }
    };
    let project = match ProjectContext::open(&cwd) {
        Ok(project) => project,
        Err(_) => {
            eprintln!("Failed to update agent instructions");
            eprintln!("No Backlog project or workspace found.");
            return ExitCode::from(1);
        }
    };
    match select_agent_instruction_files() {
        AgentFileSelection::Aborted | AgentFileSelection::Cancelled => ExitCode::SUCCESS,
        AgentFileSelection::Confirmed(selected) => {
            let files: Vec<&str> = AGENT_FILE_OPTIONS
                .iter()
                .zip(selected.iter())
                .filter(|(_, chosen)| **chosen)
                .map(|((_, file), _)| *file)
                .collect();
            if files.is_empty() {
                println!("No files selected for update.");
                return ExitCode::SUCCESS;
            }
            let mut written: Vec<PathBuf> = Vec::new();
            for file in &files {
                match update_agent_instruction_file(&project.root, file) {
                    Ok(AgentInstructionOutcome::Unchanged) => {}
                    Ok(_) => written.push(project.root.join(file)),
                    Err(error) => {
                        eprintln!("Failed to update agent instructions");
                        eprintln!("{error}");
                        return ExitCode::from(1);
                    }
                }
            }
            if git_write::auto_commit_enabled(&project) && !written.is_empty() {
                if let Err(error) =
                    git_write::add_and_commit(&project, "Add AI agent instructions", &written)
                {
                    eprintln!("Failed to update agent instructions");
                    eprintln!("{error}");
                    return ExitCode::from(1);
                }
            }
            println!(
                "Updated {} agent instruction file(s): {}",
                files.len(),
                files.join(", ")
            );
            ExitCode::SUCCESS
        }
    }
}

/// Message of the agent instruction file selector.
const AGENT_SELECT_MESSAGE: &str =
    "Select agent instruction files to update (space toggles selections; enter confirms)";

/// Selectable agent instruction files as (label, project-relative path) pairs.
const AGENT_FILE_OPTIONS: [(&str, &str); 4] = [
    ("CLAUDE.md (Claude Code)", "CLAUDE.md"),
    (
        "AGENTS.md (Codex, Antigravity, Jules, Amp, Cursor, Zed, Warp, Aider, GitHub, RooCode)",
        "AGENTS.md",
    ),
    ("GEMINI.md (Google CLI)", "GEMINI.md"),
    (
        "Copilot (GitHub Copilot)",
        ".github/copilot-instructions.md",
    ),
];

/// Outcome of the interactive agent file selector.
enum AgentFileSelection {
    /// Enter confirmed the current selection flags, in option order.
    Confirmed([bool; 4]),
    /// Escape cancelled the selector; nothing is written.
    Cancelled,
    /// Input ended (EOF, or Ctrl-C/Ctrl-D on a terminal); nothing is written
    /// and no summary follows, matching the oracle prompt on end of input.
    Aborted,
}

/// Restores the terminal modes that were active before the selector ran.
struct RawTerminal {
    saved: Option<nix::sys::termios::Termios>,
}

impl RawTerminal {
    fn enter(stdin_is_terminal: bool) -> Self {
        if !stdin_is_terminal {
            return Self { saved: None };
        }
        use std::os::unix::io::AsFd;
        let stdin = std::io::stdin();
        let Ok(mut raw) = nix::sys::termios::tcgetattr(stdin.as_fd()) else {
            return Self { saved: None };
        };
        let saved = raw.clone();
        nix::sys::termios::cfmakeraw(&mut raw);
        raw.output_flags
            .insert(nix::sys::termios::OutputFlags::OPOST);
        let _ =
            nix::sys::termios::tcsetattr(stdin.as_fd(), nix::sys::termios::SetArg::TCSANOW, &raw);
        Self { saved: Some(saved) }
    }
}

impl Drop for RawTerminal {
    fn drop(&mut self) {
        if let Some(saved) = &self.saved {
            use std::os::unix::io::AsFd;
            let stdin = std::io::stdin();
            let _ = nix::sys::termios::tcsetattr(
                stdin.as_fd(),
                nix::sys::termios::SetArg::TCSANOW,
                saved,
            );
        }
    }
}

/// Unbuffered key reader over standard input.
///
/// The selector polls descriptor 0 to delimit escape sequences, so keys must
/// be read straight from the descriptor: the buffered standard-input handle
/// would hide already-read key bytes from the poll and misread sequences.
struct AgentKeyReader;

impl std::io::Read for AgentKeyReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        use std::os::unix::io::AsFd;
        let stdin = std::io::stdin();
        nix::unistd::read(stdin.as_fd(), buffer).map_err(std::io::Error::from)
    }
}

fn read_agent_key_byte(input: &mut impl std::io::Read) -> Option<u8> {
    let mut buffer = [0u8; 1];
    match input.read(&mut buffer) {
        Ok(1) => Some(buffer[0]),
        _ => None,
    }
}

fn poll_agent_key_byte(input: &mut impl std::io::Read) -> Option<u8> {
    use std::os::unix::io::AsFd;
    let stdin = std::io::stdin();
    let mut descriptors = [nix::poll::PollFd::new(
        stdin.as_fd(),
        nix::poll::PollFlags::POLLIN,
    )];
    if nix::poll::poll(&mut descriptors, 50u16).unwrap_or(0) <= 0 {
        return None;
    }
    read_agent_key_byte(input)
}

enum AgentEscapeKey {
    Up,
    Down,
    Cancel,
    Ignore,
}

fn read_agent_escape_key(input: &mut impl std::io::Read) -> AgentEscapeKey {
    let Some(second) = poll_agent_key_byte(input) else {
        return AgentEscapeKey::Cancel;
    };
    match second {
        b'[' | b'O' => match poll_agent_key_byte(input) {
            Some(b'A') => AgentEscapeKey::Up,
            Some(b'B') => AgentEscapeKey::Down,
            _ => AgentEscapeKey::Ignore,
        },
        _ => AgentEscapeKey::Cancel,
    }
}

fn agent_prompt_lines(selected: &[bool; 4]) -> Vec<String> {
    let mut lines = vec!["│".to_string(), format!("◆  {AGENT_SELECT_MESSAGE}")];
    for (index, (label, _)) in AGENT_FILE_OPTIONS.iter().enumerate() {
        let mark = if selected[index] { "◼" } else { "◻" };
        lines.push(format!("│  {mark} {label}"));
    }
    lines.push("│  ↑/↓ to navigate • Space: select • Enter: confirm".to_string());
    lines.push("└".to_string());
    lines
}

fn write_agent_prompt_lines(
    output: &mut impl std::io::Write,
    lines: &[String],
    move_up: usize,
    clear_lines: bool,
) {
    if move_up > 0 {
        let _ = write!(output, "\x1b[{move_up}A");
    }
    for line in lines {
        if clear_lines {
            let _ = write!(output, "\r\x1b[2K{line}\n");
        } else {
            let _ = write!(output, "{line}\n");
        }
    }
    let _ = output.flush();
}

fn finish_agent_prompt(output: &mut impl std::io::Write, rendered: usize, lines: &[String]) {
    write_agent_prompt_lines(output, lines, rendered, true);
    let blanks = rendered.saturating_sub(lines.len());
    for _ in 0..blanks {
        let _ = write!(output, "\r\x1b[2K\n");
    }
    if blanks > 0 {
        let _ = write!(output, "\x1b[{blanks}A");
    }
    let _ = write!(output, "\x1b[?25h");
    let _ = output.flush();
}

/// Presents the multiselect prompt for agent instruction files on stdout and
/// reads the selection keys from stdin.
///
/// Space toggles the pointed file, arrows and `j`/`k` move the point, Enter
/// confirms, and Escape cancels. On a terminal the input is read without line
/// buffering; piped input is consumed with the same keys. End of input closes
/// the prompt silently, like the oracle prompt over a closed stdin.
fn select_agent_instruction_files() -> AgentFileSelection {
    use std::io::{IsTerminal, Write as _};
    let stdin_is_terminal = std::io::stdin().is_terminal();
    let _terminal = RawTerminal::enter(stdin_is_terminal);
    let mut input = AgentKeyReader;
    let mut output = std::io::stdout().lock();
    let mut selected = [false; 4];
    let mut cursor = 0usize;
    let _ = write!(output, "\x1b[?25l");
    write_agent_prompt_lines(&mut output, &agent_prompt_lines(&selected), 0, false);
    let rendered = agent_prompt_lines(&selected).len();
    loop {
        let Some(byte) = read_agent_key_byte(&mut input) else {
            return AgentFileSelection::Aborted;
        };
        match byte {
            3 | 4 if stdin_is_terminal => return AgentFileSelection::Aborted,
            b' ' => {
                selected[cursor] = !selected[cursor];
                write_agent_prompt_lines(
                    &mut output,
                    &agent_prompt_lines(&selected),
                    rendered,
                    true,
                );
            }
            b'j' => {
                cursor = (cursor + 1) % AGENT_FILE_OPTIONS.len();
                write_agent_prompt_lines(
                    &mut output,
                    &agent_prompt_lines(&selected),
                    rendered,
                    true,
                );
            }
            b'k' => {
                cursor = (cursor + AGENT_FILE_OPTIONS.len() - 1) % AGENT_FILE_OPTIONS.len();
                write_agent_prompt_lines(
                    &mut output,
                    &agent_prompt_lines(&selected),
                    rendered,
                    true,
                );
            }
            b'\r' | b'\n' => {
                let chosen: Vec<&str> = AGENT_FILE_OPTIONS
                    .iter()
                    .zip(selected.iter())
                    .filter(|(_, flag)| **flag)
                    .map(|((label, _), _)| *label)
                    .collect();
                let summary = if chosen.is_empty() {
                    "none".to_string()
                } else {
                    chosen.join(", ")
                };
                finish_agent_prompt(
                    &mut output,
                    rendered,
                    &[
                        format!("◇  {AGENT_SELECT_MESSAGE}"),
                        format!("│  {summary}"),
                    ],
                );
                return AgentFileSelection::Confirmed(selected);
            }
            0x1b => match read_agent_escape_key(&mut input) {
                AgentEscapeKey::Up => {
                    cursor = (cursor + AGENT_FILE_OPTIONS.len() - 1) % AGENT_FILE_OPTIONS.len();
                    write_agent_prompt_lines(
                        &mut output,
                        &agent_prompt_lines(&selected),
                        rendered,
                        true,
                    );
                }
                AgentEscapeKey::Down => {
                    cursor = (cursor + 1) % AGENT_FILE_OPTIONS.len();
                    write_agent_prompt_lines(
                        &mut output,
                        &agent_prompt_lines(&selected),
                        rendered,
                        true,
                    );
                }
                AgentEscapeKey::Cancel => {
                    finish_agent_prompt(
                        &mut output,
                        rendered,
                        &[
                            format!("■  {AGENT_SELECT_MESSAGE}"),
                            "│".to_string(),
                            "│".to_string(),
                            "●  Agent instruction update cancelled.".to_string(),
                        ],
                    );
                    return AgentFileSelection::Cancelled;
                }
                AgentEscapeKey::Ignore => {}
            },
            _ => {}
        }
    }
}

const PROJECT_SELECTION_REQUIRED: &str =
    "Choose a project with --workspace-project <key>. Run backlog workspace list to see the project keys.";

const WORKSPACE_GUIDE: &str = include_str!("../assets/cli-instructions/workspace.md");

const WORKSPACE_HELP: &str = "Usage: hodei-boards workspace [options] [command]\n\nManage the projects, documents and decisions in a workspace.\n\nCommands:\n  list [--file <path>] [--plain | --json]  List the projects in a workspace and their task counts\n  browse [--file <path>]                   Open workspace documents and decisions in the terminal\n  doc ...                                  Manage documents owned by the workspace\n  decision ...                             Manage decisions owned by the workspace\n  decision promote <project> <decision>    Move a project decision to this workspace\n\nOptions:\n  --workspace-project <key>  Run this command in the project listed under this workspace key\n  --workspace-file <path>    Use this workspace manifest instead of backlog-workspace.yml\n  -h, --help                 Display this help\n";

const WORKSPACE_DOC_HELP: &str = "Usage: hodei-boards workspace doc [options] [command]\n\nOptions:\n  --file <path>             workspace manifest path\n  -h, --help                display help for command\n\nCommands:\n  create [options] <title>\n  update [options] <docId>  update a document\n  archive <docId>           move a document into the archive, keeping its ID\n                            reserved\n  restore <docId>           move an archived document back to the docs folder\n  delete <docId>            permanently delete an archived document, releasing\n                            its ID\n  list [options]\n  search [options] <query>  search documents using the shared fuzzy index\n  view [options] <docId>    view a document\n  help [command]            display help for command\n";

const WORKSPACE_DECISION_HELP: &str = "Usage: hodei-boards workspace decision [options] [command]\n\nOptions:\n  --file <path>                   workspace manifest path\n  -h, --help                      display help for command\n\nCommands:\n  promote <project> <decisionId>  move a project decision to this workspace\n  create [options] <title>        create a decision\n  edit [options] <decisionId>     edit decision content, title, status or\n                                  replacement link\n  view [options] <decisionId>     view an active or archived decision\n  archive <decisionId>            move a decision into the archive, keeping its\n                                  ID reserved\n  restore <decisionId>            move an archived decision back to the\n                                  decisions folder\n  delete <decisionId>             permanently delete an archived decision,\n                                  releasing its ID\n  list [options]                  list decisions\n  help [command]                  display help for command\n";

/// Parses the leading workspace selection options and applies them for
/// this invocation: `--workspace-project` resolves the named checkout
/// and points the ordinary project commands at it, exactly like the
/// pinned runtime, while commands that would otherwise run against an
/// ambiguous workspace stop and ask for an explicit project.
fn apply_workspace_selection(args: &[String]) -> Result<Vec<String>, ExitCode> {
    let mut workspace_project: Option<String> = None;
    let mut workspace_file: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        let token = &args[index];
        let (name, inline) = match token.split_once('=') {
            Some((name, value)) if name.starts_with("--workspace-") => {
                (name, Some(value.to_string()))
            }
            _ => (token.as_str(), None),
        };
        let target = match name {
            "--workspace-project" => &mut workspace_project,
            "--workspace-file" => &mut workspace_file,
            _ => break,
        };
        let value = match inline {
            Some(value) => {
                index += 1;
                value
            }
            None => {
                let Some(value) = args.get(index + 1) else {
                    return Err(fail(&format!(
                        "error: option '{name} <key>' argument missing"
                    )));
                };
                index += 2;
                value.clone()
            }
        };
        *target = Some(value);
    }
    let rest: Vec<String> = args[index..].to_vec();
    let Some(command) = rest.first().map(String::as_str) else {
        return Ok(rest);
    };
    if workspace_project.is_none() && command.starts_with('-') {
        return Ok(rest);
    }
    // HDB-302: on the `doctor --support` path every resolution failure
    // below (invalid BACKLOG_CWD, ambiguous candidates, workspace
    // file) is reported redacted with $HOME collapsed, like the
    // failure `project_context_for_support` prints later. Other
    // commands keep the raw messages.
    let support_redact_errors =
        command == "doctor" && rest.iter().any(|arg| arg == "--support");
    let cwd = match resolve_runtime_cwd(None) {
        Ok(cwd) => cwd,
        Err(error) => {
            if support_redact_errors && workspace_project.is_none() && workspace_file.is_none() {
                // Defer to run_doctor_support: it prints the bundle
                // with the project unavailable and reports this same
                // failure on stderr, redacted. An explicit workspace
                // selection failure stays an error (also redacted).
                return Ok(rest);
            }
            return Err(report_project_context_error(
                &error.to_string(),
                support_redact_errors,
            ));
        }
    };
    if let Some(project_key) = &workspace_project {
        if command == "workspace" {
            return Err(fail(
                "Choose a workspace command or a project command with --workspace-project.",
            ));
        }
        if command == "mcp" && rest.iter().any(|arg| arg == "--cwd") {
            return Err(fail("Choose either --cwd or --workspace-project."));
        }
        // `browser export` keeps its own `--file` refusal (the snapshot
        // "uses one project" error), so the mutual exclusion below only
        // guards the serving command.
        let browser_export = command == "browser"
            && rest
                .iter()
                .find(|arg| !arg.starts_with('-'))
                .is_some_and(|first| first == "export");
        if command == "browser" && !browser_export && rest.iter().any(|arg| arg == "--file") {
            return Err(fail("Choose either browser --file or --workspace-project."));
        }
        if command == "open" && rest.iter().any(|arg| arg == "--file") {
            return Err(fail("Choose either open --file or --workspace-project."));
        }
        // Explicit project selection may be entered from a subdirectory
        // of a member project (HDB-67): search enclosing folders for
        // the manifest instead of stopping at the nearest project.
        let manifest = match workspace_file.as_deref() {
            Some(file) => hodei_boards_backlog::workspace::resolve_workspace_file(&cwd, Some(file))
                .map_err(|message| {
                    report_project_context_error(&message, support_redact_errors)
                })?,
            None => match hodei_boards_backlog::workspace::find_workspace_file_upwards(&cwd) {
                Ok(Some(file)) => file,
                Ok(None) => cwd.join(hodei_boards_backlog::workspace::DEFAULT_WORKSPACE_FILE),
                Err(message) => {
                    return Err(report_project_context_error(
                        &message,
                        support_redact_errors,
                    ))
                }
            },
        };
        let project =
            hodei_boards_backlog::workspace::select_workspace_project(&manifest, project_key)
                .map_err(|message| {
                    report_project_context_error(&message, support_redact_errors)
                })?;
        std::env::set_var("BACKLOG_CWD", &project.path);
        return Ok(rest);
    }
    if let Some(file) = &workspace_file {
        let manifest = hodei_boards_backlog::workspace::resolve_workspace_file(&cwd, Some(file))
            .map_err(|message| {
                report_project_context_error(&message, support_redact_errors)
            })?;
        std::env::set_var(WORKSPACE_FILE_ENV, &manifest);
    }
    // `context explain` only reports resolution (HDB-67); like the
    // other read-only entry points it stays available from a workspace
    // root or an ambiguous subdirectory instead of demanding a
    // selection before it can explain the candidates. An explicit
    // `task ... --personal <selector>` (HDB-386) is exempt too: the
    // personal path resolves through the catalog only, so the legacy
    // workspace probe below (ancestor walk plus Git probe) must not
    // run before dispatch.
    let exempt = matches!(
        command,
        "workspace" | "init" | "browser" | "open" | "service" | "mcp" | "instructions" | "agents"
    ) || ((command == "task" || command == "tasks")
        && rest
            .iter()
            .take_while(|arg| arg.as_str() != "--")
            .any(|arg| arg == "--personal" || arg.starts_with("--personal=")))
        || (command == "sync" && rest.iter().any(|arg| arg == "--all"))
        || (command == "context"
            && rest.get(1).is_some_and(|subcommand| {
                matches!(
                    subcommand.as_str(),
                    "explain" | "bind-session" | "detach-session"
                )
            }));
    if !exempt && !command.starts_with('-') {
        if workspace_file.is_some() {
            return Err(fail(PROJECT_SELECTION_REQUIRED));
        }
        match hodei_boards_backlog::workspace::find_backlog_context(&cwd, None) {
            Ok(Some(hodei_boards_backlog::workspace::BacklogContext::Workspace(_))) => {
                return Err(fail(PROJECT_SELECTION_REQUIRED));
            }
            Ok(_) => {}
            Err(message) => {
                if !support_redact_errors {
                    return Err(report_project_context_error(
                        &message,
                        support_redact_errors,
                    ));
                }
                // `doctor --support` continues: the bundle reports the
                // project as unavailable and project_context_for_support
                // re-reports the resolution failure, redacted.
            }
        }
    }
    if command == "instructions" {
        let context =
            hodei_boards_backlog::workspace::find_backlog_context(&cwd, workspace_file.as_deref());
        if let Ok(Some(hodei_boards_backlog::workspace::BacklogContext::Workspace(file))) = context
        {
            std::env::set_var(WORKSPACE_FILE_ENV, &file);
        }
    }
    Ok(rest)
}

/// Runs the local CLI over `args` (arguments without the program
/// name, as passed by `main`) and returns the process exit code.
/// No arguments print the root entry help. In a hosted-mode
/// process the local filesystem surfaces refuse instead of
/// serving records outside the hosted filter, except for the
/// capability-discovery commands that serve no records.
pub fn run<I: IntoIterator<Item = String>>(args: I) -> ExitCode {
    let args: Vec<String> = args.into_iter().collect();
    let args = match apply_workspace_selection(&args) {
        Ok(args) => args,
        Err(code) => return code,
    };
    let Some(first) = args.first() else {
        print!("{}", root_entry());
        return ExitCode::SUCCESS;
    };
    // HDB-27: the local CLI (and the TUI commands behind it) are
    // single-user filesystem surfaces with no credential channel.
    // In a hosted-mode process they refuse outright instead of
    // serving records outside the hosted filter. Capability
    // discovery (HDB-89) is exempt: it serves no records and its
    // whole job is reporting that refusal as a denied verdict.
    if crate::hosted::hosted_mode_requested()
        && !matches!(
            first.as_str(),
            "-h" | "--help"
                | "-V"
                | "--version"
                | "capabilities"
                | "discover"
                | "describe"
                | "serve-team"
                | "postgres"
                | "remote"
                | "clone"
                | "fetch"
                | "pull"
                | "push"
                | "code-mode-worker"
        )
    {
        return fail(
            "error: hosted profile: the local CLI is a local-profile surface and refuses to serve records in hosted mode",
        );
    }
    match first.as_str() {
        "-h" | "--help" => print!("{}", top_usage()),
        "-V" | "--version" => println!("{}", version_line()),
        "init" => return run_init(&args[1..]),
        "config" => return run_config(&args[1..]),
        "task" | "tasks" => return run_with_cli_idempotency("task", &args[1..]),
        "branch" | "branches" => return run_branch(&args[1..]),
        "draft" => return run_draft(&args[1..]),
        "lifecycle" => return run_lifecycle(&args[1..]),
        "doc" | "docs" => return run_with_cli_idempotency("doc", &args[1..]),
        "decision" | "decisions" => return run_with_cli_idempotency("decision", &args[1..]),
        "search" => return run_search(&args[1..]),
        "doctor" => return run_doctor(&args[1..]),
        "hooks" => return run_hooks(&args[1..]),
        "sync" => return run_sync(&args[1..]),
        "daemon" => return crate::daemon::run_cli(&args[1..]),
        "watch" => return run_watch(&args[1..]),
        "worktree" => return run_worktree(&args[1..]),
        "start" => return run_worktree_start_alias(&args[1..]),
        "cleanup" => return run_cleanup(&args[1..]),
        "milestone" | "milestones" => return run_milestone(first, &args[1..]),
        "extension" => return run_extension(&args[1..]),
        "interop" => return crate::interop_github::run_cli(&args[1..]),
        "group" => return run_group(&args[1..]),
        "context" => return run_context(&args[1..]),
        "capabilities" => return run_capabilities(&args[1..]),
        "discover" | "describe" => {
            let mut routed = vec![first.clone()];
            routed.extend(args[1..].iter().cloned());
            return run_capabilities(&routed);
        }
        "work" => return run_work(&args[1..]),
        "plan" => return run_plan(&args[1..]),
        "portfolio" => return run_portfolio(&args[1..]),
        "dossier" => return run_dossier(&args[1..]),
        "review" => return run_review(&args[1..]),
        "handoff" => return run_handoff(&args[1..]),
        "resume" => return run_resume(&args[1..]),
        "board" => return crate::tui::run_board_command(&args[1..]),
        "overview" => return run_overview_cmd(&args[1..]),
        "browser" => {
            if let Some(code) = crate::browser_export::route(&args[1..]) {
                return code;
            }
            return crate::browser::run(&args[1..]);
        }
        "open" => return crate::browser::run_open(&args[1..]),
        "service" => return crate::daemon::run_cli(&args[1..]),
        "serve-team" => return crate::team_server::run(&args[1..]),
        "postgres" => return crate::postgres_cycle::run(&args[1..]),
        "remote" => return crate::interfaces::remote_cli::run_cli(&args[1..]),
        "clone" | "fetch" | "pull" | "push" => {
            let mut routed = vec![first.clone()];
            routed.extend(args[1..].iter().cloned());
            return crate::interfaces::personal_remotes::run(&routed);
        }
        "code-mode-worker" => return crate::code_mode_worker::run_worker_cli(&args[1..]),
        "instructions" => return run_instructions(&args[1..]),
        "agents" => return run_agents(&args[1..]),
        "workspace" => return run_workspace(&args[1..]),
        "mcp" => return crate::mcp::run(&args[1..]),
        "completion" => return crate::completion::run(&args[1..]),
        other if other.starts_with('-') => {
            return fail_exit2(&format!(
                "error: unexpected argument '{other}'\n\n{}",
                top_usage()
            ));
        }
        other => {
            return fail(&format!(
                "error: unknown command '{other}'\nRun 'hodei-boards --help' to see available commands."
            ));
        }
    }
    ExitCode::SUCCESS
}

const INIT_HELP: &str = "Usage: hodei-boards init [options] [projectName]\n\nInitialize a local Backlog.md-compatible project layout and configuration.\nNon-interactive: a project name is required.\n\nOptions:\n  --no-git                      Initialize without Git integration (filesystem-only)\n  --personal                    Personal managed storage under the per-user Boards dirs (no Git, nothing written to the current directory; HDB-386)\n  --slug <slug>                 Personal directory slug below projects/ (with --personal)\n  --writer <id>                 Personal writer identity journaled with mutations (with --personal)\n  --defaults                    Use default values for all prompts\n  --backlog-dir <path>          backlog, .backlog, or a project-relative path\n  --config-location <location>  folder or root (backlog.config.yml)\n  --task-prefix <prefix>        Task ID prefix (letters only, default task)\n  --agent-instructions <list>   claude, agents, gemini, copilot, cursor, none\n  --integration-mode <mode>     cli, mcp, or none (default cli)\n  --check-branches <boolean>    Check task states across active branches\n  --include-remote <boolean>    Include remote branches\n  --branch-days <number>        Days a branch stays active (default 30)\n  --bypass-git-hooks <boolean>  Bypass git hooks on commits\n  --zero-padded-ids <number>    Zero-padding digits for task IDs\n  --default-editor <editor>     Default editor command\n  --web-port <number>           Web UI port (default 6420)\n  --auto-open-browser <boolean> Open browser automatically\n  -h, --help                    Display this help\n\nEffects:\n  Creates the backlog directory layout (tasks, drafts, docs, decisions, milestones, archive/*)\n  and writes config.yml or backlog.config.yml. --no-git never invokes Git.\n  Exit 1 on invalid options, missing project name, or missing Git repository without --no-git.\n";

fn next_value(args: &[String], index: &mut usize, option: &str) -> Result<String, ExitCode> {
    *index += 1;
    args.get(*index)
        .cloned()
        .ok_or_else(|| fail(&format!("error: option '{option}' argument missing")))
}

fn fail_to_stdout(message: &str) -> ExitCode {
    println!("{message}");
    ExitCode::from(1)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IntegrationMode {
    Mcp,
    Cli,
    None,
}

fn normalize_integration_mode(value: &str) -> Option<IntegrationMode> {
    let normalized = value.trim().to_lowercase();
    match normalized.as_str() {
        "mcp" | "connector" | "model-context-protocol" | "model_context_protocol" => {
            Some(IntegrationMode::Mcp)
        }
        "cli" | "legacy" | "commands" | "command" | "instructions" | "instruction" | "agent"
        | "agents" => Some(IntegrationMode::Cli),
        "none" | "skip" | "manual" | "later" | "no" => Some(IntegrationMode::None),
        _ => None,
    }
}

fn agent_instruction_files(value: &str) -> Result<Vec<&'static str>, ExitCode> {
    let mut files: Vec<&'static str> = Vec::new();
    for instruction in value.split(',').map(|entry| entry.trim().to_lowercase()) {
        let mapped = match instruction.as_str() {
            "cursor" | "agents" => "AGENTS.md",
            "claude" => "CLAUDE.md",
            "gemini" => "GEMINI.md",
            "copilot" => ".github/copilot-instructions.md",
            "none" => "none",
            _ => {
                eprintln!("Invalid agent instruction: {instruction}");
                eprintln!("Valid options are: cursor, claude, agents, gemini, copilot, none");
                return Err(ExitCode::from(1));
            }
        };
        if mapped != "none" && !files.contains(&mapped) {
            files.push(mapped);
        }
    }
    Ok(files)
}

/// Strips the boolean `--personal` flag from `init` arguments
/// (HDB-386): `Some` only when the explicit personal selection is
/// present before `--`; the legacy profile runs unchanged otherwise.
fn strip_personal_init_flag(args: &[String]) -> Option<Result<Vec<String>, String>> {
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            out.extend(args[index..].iter().cloned());
            return None;
        }
        if arg == "--personal" {
            out.extend(args[index + 1..].iter().cloned());
            return Some(Ok(out));
        }
        if let Some(value) = arg.strip_prefix("--personal=") {
            if value.is_empty() {
                return Some(Err("error: option '--personal' argument missing".to_string()));
            }
            return Some(Err(
                "error: --personal for init takes no value; the project name is the positional argument"
                    .to_string(),
            ));
        }
        out.push(arg.clone());
        index += 1;
    }
    None
}

/// Extracts `--personal <selector>` (or `--personal=<selector>`)
/// from task arguments (HDB-386): `Some` only when the explicit
/// personal selection is present before `--`. Tokens after the
/// flag (or before it) keep their order for the personal handler.
fn extract_personal_selection(
    args: &[String],
) -> Option<Result<(String, Vec<String>), String>> {
    let mut out = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            return None;
        }
        if arg == "--personal" {
            let selector = args
                .get(index + 1)
                .cloned()
                .filter(|value| !value.is_empty() && !value.starts_with('-'));
            return Some(match selector {
                Some(selector) => {
                    out.extend(args[index + 2..].iter().cloned());
                    Ok((selector, out))
                }
                None => Err("error: option '--personal' argument missing".to_string()),
            });
        }
        if let Some(value) = arg.strip_prefix("--personal=") {
            if value.is_empty() {
                return Some(Err("error: option '--personal' argument missing".to_string()));
            }
            out.extend(args[index + 1..].iter().cloned());
            return Some(Ok((value.to_string(), out)));
        }
        out.push(arg.clone());
        index += 1;
    }
    None
}

fn run_init(args: &[String]) -> ExitCode {
    if let Some(personal) = strip_personal_init_flag(args) {
        return match personal {
            Ok(cleaned) => crate::personal_project::init_command(&cleaned),
            Err(message) => fail(&message),
        };
    }
    let mut options = InitOptions::default();
    let mut project_name: Option<String> = None;
    let mut agent_instructions: Option<String> = None;
    let mut integration_mode: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        match arg.as_str() {
            "-h" | "--help" => return print_help(INIT_HELP),
            "--no-git" => options.no_git = true,
            "--defaults" => {}
            "--backlog-dir" => match next_value(args, &mut index, "--backlog-dir") {
                Ok(value) => options.backlog_directory = Some(value),
                Err(code) => return code,
            },
            "--config-location" => match next_value(args, &mut index, "--config-location") {
                Ok(value) => match value.trim().to_lowercase().as_str() {
                    "folder" => options.config_location = Some(ConfigLocation::Folder),
                    "root" => options.config_location = Some(ConfigLocation::Root),
                    _ => {
                        return fail("Invalid --config-location value. Use 'folder' or 'root'.");
                    }
                },
                Err(code) => return code,
            },
            "--task-prefix" => match next_value(args, &mut index, "--task-prefix") {
                Ok(value) => options.task_prefix = Some(value),
                Err(code) => return code,
            },
            "--agent-instructions" => match next_value(args, &mut index, "--agent-instructions") {
                Ok(value) => agent_instructions = Some(value),
                Err(code) => return code,
            },
            "--integration-mode" => match next_value(args, &mut index, "--integration-mode") {
                Ok(value) => integration_mode = Some(value),
                Err(code) => return code,
            },
            "--check-branches" => match next_value(args, &mut index, "--check-branches") {
                Ok(value) => match parse_bool(&value, "checkBranches") {
                    Ok(flag) => options.check_branches = Some(flag),
                    Err(message) => return fail(&message),
                },
                Err(code) => return code,
            },
            "--include-remote" => match next_value(args, &mut index, "--include-remote") {
                Ok(value) => match parse_bool(&value, "includeRemote") {
                    Ok(flag) => options.include_remote = Some(flag),
                    Err(message) => return fail(&message),
                },
                Err(code) => return code,
            },
            "--branch-days" => match next_value(args, &mut index, "--branch-days") {
                Ok(value) => match parse_non_negative(&value, "branchDays") {
                    Ok(number) => match u32::try_from(number) {
                        Ok(number) => options.branch_days = Some(number),
                        Err(_) => return fail("branchDays must be a non-negative number."),
                    },
                    Err(message) => return fail(&message),
                },
                Err(code) => return code,
            },
            "--bypass-git-hooks" => match next_value(args, &mut index, "--bypass-git-hooks") {
                Ok(value) => match parse_bool(&value, "bypassGitHooks") {
                    Ok(flag) => options.bypass_git_hooks = Some(flag),
                    Err(message) => return fail(&message),
                },
                Err(code) => return code,
            },
            "--zero-padded-ids" => match next_value(args, &mut index, "--zero-padded-ids") {
                Ok(value) => match parse_non_negative(&value, "zeroPaddedIds") {
                    Ok(number) => match u32::try_from(number) {
                        Ok(number) => options.zero_padded_ids = Some(number),
                        Err(_) => return fail("zeroPaddedIds must be a non-negative number."),
                    },
                    Err(message) => return fail(&message),
                },
                Err(code) => return code,
            },
            "--default-editor" => match next_value(args, &mut index, "--default-editor") {
                Ok(value) => options.default_editor = Some(value),
                Err(code) => return code,
            },
            "--web-port" => match next_value(args, &mut index, "--web-port") {
                Ok(value) => match value.trim().parse::<u16>() {
                    Ok(port) if port > 0 => options.web_port = Some(port),
                    _ => return fail("Invalid web port. Must be a number between 1 and 65535."),
                },
                Err(code) => return code,
            },
            "--auto-open-browser" => match next_value(args, &mut index, "--auto-open-browser") {
                Ok(value) => match parse_bool(&value, "autoOpenBrowser") {
                    Ok(flag) => options.auto_open_browser = Some(flag),
                    Err(message) => return fail(&message),
                },
                Err(code) => return code,
            },
            "--install-claude-agent" => {
                if let Err(code) = next_value(args, &mut index, "--install-claude-agent") {
                    return code;
                }
            }
            "--workspace-project" | "--workspace-file" => {
                if let Err(code) = next_value(args, &mut index, arg) {
                    return code;
                }
            }
            other if other.starts_with('-') => {
                return fail(&format!(
                    "error: unknown option '{other}'\nRun with --help to see accepted fields and examples."
                ));
            }
            positional => {
                if project_name.is_none() {
                    project_name = Some(positional.to_string());
                } else {
                    return fail(&format!("error: unexpected argument '{positional}'"));
                }
            }
        }
        index += 1;
    }
    let integration_option = match integration_mode.as_deref() {
        Some(value) => match normalize_integration_mode(value) {
            Some(mode) => Some(mode),
            None => {
                return fail(&format!(
                    "Invalid integration mode: {value}. Valid options are: mcp, cli, none"
                ));
            }
        },
        None => None,
    };
    let mut effective_integration = integration_option.unwrap_or(IntegrationMode::Cli);
    if integration_option.is_none() && agent_instructions.is_some() {
        effective_integration = IntegrationMode::Cli;
    }
    if effective_integration == IntegrationMode::Mcp && agent_instructions.is_some() {
        return fail(
            "The MCP connector option cannot be combined with --agent-instructions or --install-claude-agent.",
        );
    }
    if effective_integration == IntegrationMode::None && agent_instructions.is_some() {
        return fail(
            "Skipping AI integration cannot be combined with --agent-instructions or --install-claude-agent.",
        );
    }
    let agent_files: Vec<&'static str> = if effective_integration == IntegrationMode::Cli {
        match agent_instructions.as_deref() {
            Some(value) => match agent_instruction_files(value) {
                Ok(files) => files,
                Err(code) => return code,
            },
            None => vec!["AGENTS.md"],
        }
    } else {
        Vec::new()
    };
    if let Some(raw_directory) = options.backlog_directory.as_deref() {
        if normalize_project_backlog_directory(raw_directory).is_none() {
            return fail(
                "Invalid --backlog-dir value. Use 'backlog', '.backlog', or a project-relative path inside the project.",
            );
        }
    }
    let custom_directory = options
        .backlog_directory
        .as_deref()
        .and_then(normalize_project_backlog_directory)
        .is_some_and(|directory| directory != "backlog" && directory != ".backlog");
    if custom_directory {
        if options.config_location == Some(ConfigLocation::Folder) {
            return fail("Custom backlog directories require --config-location root.");
        }
        options.config_location = Some(ConfigLocation::Root);
    }
    let Some(project_name) = project_name else {
        return fail_to_stdout("Project name is required when no interactive terminal is available. Supply it with `backlog init \"My Project\" --defaults`.");
    };
    let cwd = match resolve_runtime_cwd(None) {
        Ok(path) => path,
        Err(error) => return fail(&error.to_string()),
    };
    if !options.no_git && !has_git_repository(&cwd) {
        return fail_to_stdout(&ProjectError::GitRepositoryRequired.to_string());
    }
    if let Some(prefix) = options.task_prefix.as_deref() {
        if !prefix.is_empty() {
            if !prefix.chars().all(|ch| ch.is_ascii_alphabetic()) {
                return fail("Task prefix must contain only letters (a-z, A-Z).");
            }
            if ["draft", "doc", "decision"].contains(&prefix.to_lowercase().as_str()) {
                return fail(&format!(
                    "Task prefix \"{prefix}\" is reserved for drafts, docs, or decisions. Choose a different prefix."
                ));
            }
        }
    }
    options.project_name = project_name.clone();
    let outcome = match initialize_project(&cwd, &options) {
        Ok(outcome) => outcome,
        Err(error) => return fail(&error.to_string()),
    };
    for file in &agent_files {
        if let Err(error) = write_agent_instruction_file(&cwd, file) {
            return fail(&error.to_string());
        }
    }
    println!("Initialized backlog project: {project_name}");
    println!("Backlog directory: {}", outcome.backlog_dir_name);
    let config_relative = outcome
        .config_path
        .strip_prefix(&cwd)
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| outcome.config_path.display().to_string());
    println!("Config location: {config_relative}");
    println!(
        "Git integration: {}",
        if options.no_git {
            "disabled (filesystem-only)"
        } else {
            "enabled"
        }
    );
    if agent_files.is_empty() {
        println!("Agent instructions: skipped");
    }
    if !options.no_git && outcome.config.remote_operations == Some(true) && !has_git_remote(&cwd) {
        eprintln!("Warning: remoteOperations is enabled but no git remotes are configured. Remote features will be skipped until a remote is added (e.g., 'git remote add origin <url>') or disable remoteOperations via 'backlog config set remoteOperations false'.");
    }
    ExitCode::SUCCESS
}

fn has_git_remote(root: &Path) -> bool {
    let dot_git = root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        match std::fs::read_to_string(&dot_git) {
            Ok(content) => {
                let trimmed = content.trim();
                match trimmed.strip_prefix("gitdir:") {
                    Some(rest) => {
                        let candidate = PathBuf::from(rest.trim());
                        if candidate.is_absolute() {
                            candidate
                        } else {
                            root.join(candidate)
                        }
                    }
                    None => return false,
                }
            }
            Err(_) => return false,
        }
    } else {
        return false;
    };
    std::fs::read_to_string(git_dir.join("config"))
        .map(|content| {
            content
                .lines()
                .any(|line| line.trim_start().starts_with("[remote "))
        })
        .unwrap_or(false)
}

const CONFIG_AVAILABLE_KEYS: &str = "Available keys: defaultEditor, projectName, defaultAssignee, defaultStatus, statuses, decisionStatuses, labels, priorities, types, projects, milestones, definitionOfDone, dateFormat, maxColumnWidth, defaultPort, autoOpenBrowser, hideEmptyColumns, remoteOperations, autoCommit, filesystemOnly, bypassGitHooks, zeroPaddedIds, checkActiveBranches, activeBranchDays";

const CONFIG_HELP: &str = "Usage: hodei-boards config [options] [command]\n\nManage project configuration.\n\nCommands:\n  get <key>          Print a configuration value\n  set <key> <value>  Update a configuration value (preserves comments and custom keys)\n  list               List all configuration values\n\nExamples:\n  hodei-boards config get projectName\n  hodei-boards config set autoCommit true\n  hodei-boards config list\n\nExit 1 when no project is found, when a key is unknown, or when a value is invalid.\n";

fn config_usage_error(message: &str) -> ExitCode {
    fail(&format!(
        "{message}\nRun with --help to see accepted fields and examples."
    ))
}

fn run_config(args: &[String]) -> ExitCode {
    let Some(subcommand) = args.first() else {
        return fail("config requires a subcommand: get, set, or list. Run 'hodei-boards config --help' for details.");
    };
    if subcommand == "-h" || subcommand == "--help" {
        return print_help(CONFIG_HELP);
    }
    let rest = &args[1..];
    if rest.iter().any(|arg| arg == "-h" || arg == "--help") {
        return print_help(CONFIG_HELP);
    }
    if subcommand.starts_with('-') && !is_negative_number(subcommand) {
        return config_usage_error(&format!("error: unknown option '{subcommand}'"));
    }
    if let Some(option) = rest
        .iter()
        .find(|arg| arg.starts_with('-') && !is_negative_number(arg))
    {
        return config_usage_error(&format!("error: unknown option '{option}'"));
    }
    match subcommand.as_str() {
        "get" => config_get(rest),
        "set" => config_set(rest),
        "list" => config_list(rest),
        _ => config_usage_error(&format!(
            "error: too many arguments for 'config'. Expected 0 arguments but got {}: {}.",
            args.len(),
            args.join(", ")
        )),
    }
}

fn config_get(args: &[String]) -> ExitCode {
    let Some(key) = args.first() else {
        return config_usage_error("error: missing required argument 'key'");
    };
    if args.len() > 1 {
        return config_usage_error(&format!(
            "error: too many arguments for 'get'. Expected 1 argument but got {}: {}.",
            args.len(),
            args.join(", ")
        ));
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let config = &project.config;
    match key.as_str() {
        "defaultEditor" => match config
            .default_editor
            .clone()
            .filter(|value| !value.is_empty())
        {
            Some(value) => println!("{value}"),
            None => return fail("defaultEditor is not set"),
        },
        "projectName" => println!("{}", config.project_name),
        "defaultAssignee" => println!(
            "{}",
            config
                .default_assignee
                .clone()
                .unwrap_or_default()
                .join(", ")
        ),
        "defaultStatus" => println!("{}", config.default_status.clone().unwrap_or_default()),
        "statuses" => println!("{}", config.statuses.join(", ")),
        "decisionStatuses" => println!("{}", decision_status_values(config).join(", ")),
        "labels" => println!("{}", config.labels.join(", ")),
        "priorities" => println!(
            "{}",
            priority_options(config)
                .into_iter()
                .map(|(label, _)| label)
                .collect::<Vec<_>>()
                .join(", ")
        ),
        "types" => println!("{}", task_type_values(config).join(", ")),
        "projects" => println!("{}", project_values(config).join(", ")),
        "milestones" => println!("{}", list_milestone_ids(&project)),
        "definitionOfDone" => println!(
            "{}",
            config
                .definition_of_done
                .clone()
                .unwrap_or_default()
                .join(", ")
        ),
        "dateFormat" => println!("{}", config.date_format),
        "maxColumnWidth" => println!(
            "{}",
            config
                .max_column_width
                .map(|value| value.to_string())
                .unwrap_or_default()
        ),
        "defaultPort" => println!(
            "{}",
            config
                .default_port
                .map(|value| value.to_string())
                .unwrap_or_default()
        ),
        "autoOpenBrowser" => println!(
            "{}",
            config
                .auto_open_browser
                .map(|value| value.to_string())
                .unwrap_or_default()
        ),
        "hideEmptyColumns" => println!(
            "{}",
            config
                .hide_empty_columns
                .map(|value| value.to_string())
                .unwrap_or_else(|| "false".to_string())
        ),
        "remoteOperations" => println!(
            "{}",
            config
                .remote_operations
                .map(|value| value.to_string())
                .unwrap_or_default()
        ),
        "autoCommit" => println!(
            "{}",
            config
                .auto_commit
                .map(|value| value.to_string())
                .unwrap_or_default()
        ),
        "filesystemOnly" => println!(
            "{}",
            config
                .filesystem_only
                .map(|value| value.to_string())
                .unwrap_or_else(|| "false".to_string())
        ),
        "bypassGitHooks" => println!(
            "{}",
            config
                .bypass_git_hooks
                .map(|value| value.to_string())
                .unwrap_or_default()
        ),
        "zeroPaddedIds" => println!(
            "{}",
            config
                .zero_padded_ids
                .map(|value| value.to_string())
                .unwrap_or_else(|| "(disabled)".to_string())
        ),
        "checkActiveBranches" => println!(
            "{}",
            config
                .check_active_branches
                .map(|value| value.to_string())
                .unwrap_or_else(|| "true".to_string())
        ),
        "activeBranchDays" => println!(
            "{}",
            config
                .active_branch_days
                .map(|value| value.to_string())
                .unwrap_or_else(|| "30".to_string())
        ),
        other => {
            eprintln!("Unknown config key: {other}");
            eprintln!("{CONFIG_AVAILABLE_KEYS}");
            return ExitCode::from(1);
        }
    }
    ExitCode::SUCCESS
}

fn list_milestone_ids(project: &ProjectContext) -> String {
    let directory = project.backlog_path.join("milestones");
    let Ok(entries) = std::fs::read_dir(&directory) else {
        return String::new();
    };
    let mut ids: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "md") {
            if let Ok(content) = std::fs::read_to_string(&path) {
                for line in content.lines() {
                    if let Some(rest) = line.strip_prefix("id:") {
                        let id = rest.trim().trim_matches(|c| c == '\'' || c == '"');
                        if !id.is_empty() {
                            ids.push(id.to_string());
                        }
                        break;
                    }
                }
            }
        }
    }
    ids.sort();
    ids.join(", ")
}

fn config_list(args: &[String]) -> ExitCode {
    if !args.is_empty() {
        return config_usage_error(&format!(
            "error: too many arguments for 'list'. Expected 0 arguments but got {}: {}.",
            args.len(),
            args.join(", ")
        ));
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let config = &project.config;
    println!("Configuration:");
    println!("  projectName: {}", config.project_name);
    println!(
        "  defaultEditor: {}",
        config
            .default_editor
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "(not set)".to_string())
    );
    println!(
        "  defaultAssignee: [{}]",
        config
            .default_assignee
            .clone()
            .unwrap_or_default()
            .join(", ")
    );
    println!(
        "  defaultStatus: {}",
        config
            .default_status
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "(not set)".to_string())
    );
    println!("  statuses: [{}]", config.statuses.join(", "));
    println!(
        "  decisionStatuses: [{}]",
        decision_status_values(config).join(", ")
    );
    println!("  labels: [{}]", config.labels.join(", "));
    println!(
        "  priorities: [{}]",
        priority_options(config)
            .into_iter()
            .map(|(label, _)| label)
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!("  types: [{}]", task_type_values(config).join(", "));
    println!("  projects: [{}]", project_values(config).join(", "));
    println!("  milestones: [{}]", list_milestone_ids(&project));
    println!(
        "  definitionOfDone: [{}]",
        config
            .definition_of_done
            .clone()
            .unwrap_or_default()
            .join(", ")
    );
    println!("  dateFormat: {}", config.date_format);
    println!(
        "  maxColumnWidth: {}",
        match config.max_column_width {
            Some(ConfigNumber::Int(value)) if value != 0 => value.to_string(),
            _ => "(not set)".to_string(),
        }
    );
    println!(
        "  autoOpenBrowser: {}",
        config
            .auto_open_browser
            .map(|value| value.to_string())
            .unwrap_or_else(|| "(not set)".to_string())
    );
    println!(
        "  hideEmptyColumns: {}",
        config
            .hide_empty_columns
            .map(|value| value.to_string())
            .unwrap_or_else(|| "(not set)".to_string())
    );
    println!(
        "  defaultPort: {}",
        config
            .default_port
            .map(|value| value.to_string())
            .unwrap_or_else(|| "(not set)".to_string())
    );
    println!(
        "  remoteOperations: {}",
        config
            .remote_operations
            .map(|value| value.to_string())
            .unwrap_or_else(|| "(not set)".to_string())
    );
    println!(
        "  autoCommit: {}",
        config
            .auto_commit
            .map(|value| value.to_string())
            .unwrap_or_else(|| "(not set)".to_string())
    );
    println!(
        "  filesystemOnly: {}",
        config
            .filesystem_only
            .map(|value| value.to_string())
            .unwrap_or_else(|| "false".to_string())
    );
    println!(
        "  bypassGitHooks: {}",
        config
            .bypass_git_hooks
            .map(|value| value.to_string())
            .unwrap_or_else(|| "(not set)".to_string())
    );
    println!(
        "  zeroPaddedIds: {}",
        config
            .zero_padded_ids
            .map(|value| value.to_string())
            .unwrap_or_else(|| "(disabled)".to_string())
    );
    println!(
        "  taskPrefix: {} (read-only)",
        config
            .task_prefix
            .clone()
            .unwrap_or_else(|| "task".to_string())
    );
    println!(
        "  checkActiveBranches: {}",
        config
            .check_active_branches
            .map(|value| value.to_string())
            .unwrap_or_else(|| "true".to_string())
    );
    println!(
        "  activeBranchDays: {}",
        config
            .active_branch_days
            .map(|value| value.to_string())
            .unwrap_or_else(|| "30".to_string())
    );
    ExitCode::SUCCESS
}

fn config_set(args: &[String]) -> ExitCode {
    let Some(key) = args.first() else {
        return config_usage_error("error: missing required argument 'key'");
    };
    let Some(value) = args.get(1) else {
        return config_usage_error("error: missing required argument 'value'");
    };
    if args.len() > 2 {
        return config_usage_error(&format!(
            "error: too many arguments for 'set'. Expected 2 arguments but got {}: {}.",
            args.len(),
            args.join(", ")
        ));
    }
    let mut project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let config: &mut BacklogConfig = &mut project.config;
    match key.as_str() {
        "defaultEditor" => config.default_editor = Some(value.clone()),
        "projectName" => config.project_name = value.clone(),
        "defaultAssignee" => {
            let items: Vec<String> = value
                .split(',')
                .map(|entry| entry.trim().to_string())
                .filter(|entry| !entry.is_empty())
                .collect();
            config.default_assignee = Some(items);
        }
        "defaultStatus" => config.default_status = Some(value.clone()),
        "dateFormat" => config.date_format = value.clone(),
        "maxColumnWidth" => match parse_positive(value, "maxColumnWidth") {
            Ok(width) => config.max_column_width = Some(ConfigNumber::Int(width)),
            Err(message) => return fail(&message),
        },
        "autoOpenBrowser" => match parse_bool(value, "autoOpenBrowser") {
            Ok(flag) => config.auto_open_browser = Some(flag),
            Err(message) => return fail(&message),
        },
        "defaultPort" => match ConfigNumber::parse_decimal_prefix(value) {
            ConfigNumber::Int(port) if (1..=65535).contains(&port) => {
                config.default_port = Some(ConfigNumber::Int(port));
            }
            _ => return fail("defaultPort must be a valid port number (1-65535)"),
        },
        "remoteOperations" => match parse_bool(value, "remoteOperations") {
            Ok(flag) => config.remote_operations = Some(flag),
            Err(message) => return fail(&message),
        },
        "autoCommit" => match parse_bool(value, "autoCommit") {
            Ok(flag) => config.auto_commit = Some(flag),
            Err(message) => return fail(&message),
        },
        "filesystemOnly" => match parse_bool(value, "filesystemOnly") {
            Ok(true) => {
                config.filesystem_only = Some(true);
                config.check_active_branches = Some(false);
                config.remote_operations = Some(false);
                config.auto_commit = Some(false);
                config.bypass_git_hooks = Some(false);
            }
            Ok(false) => config.filesystem_only = Some(false),
            Err(message) => return fail(&message),
        },
        "bypassGitHooks" => match parse_bool(value, "bypassGitHooks") {
            Ok(flag) => config.bypass_git_hooks = Some(flag),
            Err(message) => return fail(&message),
        },
        "zeroPaddedIds" => match parse_non_negative(value, "zeroPaddedIds") {
            Ok(0) => config.zero_padded_ids = None,
            Ok(digits) => config.zero_padded_ids = Some(ConfigNumber::Int(digits)),
            Err(message) => return fail(&message),
        },
        "checkActiveBranches" => match parse_bool(value, "checkActiveBranches") {
            Ok(flag) => config.check_active_branches = Some(flag),
            Err(message) => return fail(&message),
        },
        "activeBranchDays" => match parse_non_negative(value, "activeBranchDays") {
            Ok(days) => config.active_branch_days = Some(ConfigNumber::Int(days)),
            Err(message) => return fail(&message),
        },
        "statuses" | "decisionStatuses" | "labels" | "types" | "priorities" | "projects" => {
            eprintln!("{key} cannot be set directly. View current values with 'backlog config get {key}'.");
            eprintln!("Edit the list in the project config file (\x60backlog/config.yml\x60, \x60.backlog/config.yml\x60, or \x60backlog.config.yml\x60) directly.");
            return ExitCode::from(1);
        }
        "milestones" => {
            eprintln!("milestones cannot be set directly.");
            eprintln!("Use milestone files via milestone commands (e.g. \x60backlog milestone list\x60, \x60backlog milestone add\x60).");
            return ExitCode::from(1);
        }
        "definitionOfDone" => {
            eprintln!("definitionOfDone cannot be set directly.");
            eprintln!("Use \x60backlog config\x60 for interactive editing, update the project config file (\x60backlog/config.yml\x60, \x60.backlog/config.yml\x60, or \x60backlog.config.yml\x60), or use Web UI Settings.");
            return ExitCode::from(1);
        }
        "taskPrefix" | "prefixes" => {
            eprintln!("Task prefix cannot be changed after initialization.");
            eprintln!("The prefix is set during 'backlog init' and is permanent to avoid breaking existing task IDs.");
            return ExitCode::from(1);
        }
        other => {
            eprintln!("Unknown config key: {other}");
            eprintln!("{CONFIG_AVAILABLE_KEYS}");
            return ExitCode::from(1);
        }
    }
    if let Err(error) = project.save_config() {
        return fail(&error.to_string());
    }
    println!("Set {key} = {value}");
    ExitCode::SUCCESS
}

const TASK_HELP: &str = "Usage: hodei-boards task <command> [options]\n\nRead, create, edit or move tasks in the local working copy.\n\nCommands:\n  list [options]            List tasks grouped by status\n  board-cards [options]     Read one cursor page of board cards (shared query core)\n  history-tasks [options]   Read one cursor page of finished work (shared query core)\n  view <id> [options]       Show one task\n  create <title> [options]  Create one task or draft preserving format and IDs\n  edit <id> [options]       Edit one task with preserving, locked writes\n  archive <id>              Move a task off the board into the archive, keeping its ID and links\n  delete <id>               Permanently delete an archived task and clean links to its ID\n  restore <id>              Move an archived task back to the board, keeping its ID and status\n  demote <id>               Move a task back to drafts and release its task ID\n  explain <id> [options]    Explain eligibility (state, dependencies, claim, freshness)\n  semantic-explain <id> [options] Explain why work cannot continue and what evidence is missing or stale, under a bounded budget\n  claim <id> --actor <name> Reserve a task with a native claim\n  renew <id> --actor <name> --generation <n> Renew a claim lease\n  release <id> --actor <name> --generation <n> Release a claim\n  next [options]    Show the next eligible task, or reserve it with --claim --actor <name>\n  why <id> [options] Explain why a task is or is not the next eligible work\n  evidence <op> <id>          Link criterion evidence (list|add|claim|evaluate|accept|export|import)\n  run <id> [options]          Execute a verification command and record a run receipt plus criterion evidence\n  execution <op> <id>         Emit execution requests and delivery receipts (request|deliver|reconcile|state|demo)\n  fabric <op> <id>            Associate Fabric runs/publications with execution requests (register|link|start|observe|status|custody|show)\n  ask <id> <question>       Ask a numbered question on a task\n  answer <id> <n> <answer>  Answer an open question on a task\n  promote-answer <id> <n>   Promote an answered question to a project decision\n\nUse --plain for text output or --json for versioned machine-readable output.\nAdd --personal <selector> after list, view, create or edit to operate\non a personal managed project instead of the checkout profile (HDB-386).\nMutating commands accept --idempotency-key <key> for safe retries (see\n`capabilities describe`).\n";
const TASK_ARCHIVE_HELP: &str = "Usage: hodei-boards task archive <taskId>\n\nMove a task off the board into the archive, keeping its ID and links.\n\nOptions:\n  -h, --help  Display this help\n";
const TASK_DELETE_HELP: &str = "Usage: hodei-boards task delete <taskId>\n\nPermanently delete an archived task and release its ID once no other branch\nor worktree still holds the task. Dependencies and references that other\ntasks and drafts hold to it are removed. A task must be archived first, and a\ntask whose subtasks still exist, as tasks or as drafts, is not deleted.\n\nOptions:\n  -h, --help  Display this help\n";
const TASK_RESTORE_HELP: &str = "Usage: hodei-boards task restore <taskId>\n\nMove an archived task back to the board, keeping its ID and status.\nArchived tasks are read-only, so restore a task before editing it.\n\nOptions:\n  -h, --help  Display this help\n";
const TASK_DEMOTE_HELP: &str = "Usage: hodei-boards task demote <taskId>\n\nMove a task back to drafts, releasing its task ID and cleaning references.\n\nOptions:\n  -h, --help  Display this help\n";

const DRAFT_EDIT_HELP: &str = "Usage: hodei-boards draft edit <draftId> [options]\n\nEdit an existing draft with preserving, locked writes. Drafts keep status Draft.\nThe same field, checklist, section and link options as task edit apply.\n\nOptions:\n  -t, --title <title>           New title (renames the file)\n  -d, --description <text>      Replacement description\n  -s, --status <status>         Only Draft is valid\n  --plain                       Plain text output after editing\n  -h, --help                    Display this help\n\nExit 1 on validation errors, lookup failures or lock contention; failed edits\nleave the tree unchanged.\n";

const TASK_LIST_HELP: &str = "Usage: hodei-boards task list [options]\n\nList tasks grouped by status.\n\nOptions:\n  -s, --status <status>         Filter by status (repeatable or comma-separated)\n  --exclude-status <status>     Exclude status (repeatable or comma-separated)\n  -a, --assignee <assignee>     Filter by assignee\n  --unassigned                  Filter tasks without an assignee\n  -m, --milestone <milestone>   Filter by milestone\n  -p, --parent <taskId>         Filter by parent task ID\n  --priority <priority>         Filter by configured priority\n  --type <type>                 Filter by configured task type\n  --project <project>           Filter by configured project\n  -l, --labels <labels>         Require every comma-separated label\n  --search <query>              Search title, description, notes and metadata\n  --needs-feedback              Only tasks with unanswered questions\n  --ready                       Only ready tasks in the initial status\n  --limit <number>              Limit tasks displayed after sorting\n  --sort <field>                priority, id, or ordinal\n  --max-count <n>               Print at most n items\n  --skip <n>                    Skip n items\n  --count                       Print only the number of matching tasks\n  --plain                       Plain text output\n  --json                        Versioned JSON output (schemaVersion 1)\n  --personal <selector>         Personal managed project by catalog HRN, alias or slug (HDB-386)\n  -h, --help                    Display this help\n\nRead-only: this command never writes task files. Exit 1 when config is invalid,\nno project is found, or a priority/type filter is not configured.\n";

const TASK_VIEW_HELP: &str = "Usage: hodei-boards task view <id> [options]\n\nShow one task from the local working copy.\n\nOptions:\n  --plain   Plain text output\n  --json    Versioned JSON output (schemaVersion 1)\n  --personal <selector>  Personal managed project by catalog HRN, alias or slug (HDB-386)\n  -h, --help Display this help\n\nExit 1 with a lookup hint when the task does not exist.\n";

struct ListOptions {
    status: Vec<String>,
    exclude_status: Vec<String>,
    assignee: Option<String>,
    unassigned: bool,
    milestone: Option<String>,
    parent: Option<String>,
    priority: Option<String>,
    task_type: Vec<String>,
    project: Vec<String>,
    labels: Vec<String>,
    search: Option<String>,
    needs_feedback: bool,
    ready: bool,
    limit: Option<usize>,
    sort: Option<String>,
    max_count: Option<usize>,
    skip: Option<usize>,
    count: bool,
    plain: bool,
    json: bool,
    watch: bool,
}

impl Default for ListOptions {
    fn default() -> Self {
        Self {
            status: Vec::new(),
            exclude_status: Vec::new(),
            assignee: None,
            unassigned: false,
            milestone: None,
            parent: None,
            priority: None,
            task_type: Vec::new(),
            project: Vec::new(),
            labels: Vec::new(),
            search: None,
            needs_feedback: false,
            ready: false,
            limit: None,
            sort: None,
            max_count: None,
            skip: None,
            count: false,
            plain: false,
            json: false,
            watch: false,
        }
    }
}

fn split_values(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect()
}

/// Parses a status filter the way the snapshot does.
///
/// The comma-separated trimmed values win when any survives; when none does,
/// the raw values are kept so a blank-like value (for example `",,"`) still
/// narrows the tasks instead of disabling the filter.
fn parse_status_filter(raw_values: &[String]) -> Vec<String> {
    let parsed = split_values(&raw_values.join(","));
    if parsed.is_empty() {
        raw_values.to_vec()
    } else {
        parsed
    }
}

/// Parses an integer option like the oracle: digits only, saturating huge values.
fn parse_window_positive(value: &str) -> Option<usize> {
    let raw = value.trim();
    let bytes = raw.as_bytes();
    if bytes.is_empty() || !(b'1'..=b'9').contains(&bytes[0]) {
        return None;
    }
    if !bytes.iter().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(raw.parse::<usize>().unwrap_or(usize::MAX))
}

fn parse_window_skip(value: &str) -> Option<usize> {
    let raw = value.trim();
    let bytes = raw.as_bytes();
    if bytes.is_empty() || !bytes.iter().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    Some(raw.parse::<usize>().unwrap_or(usize::MAX))
}

fn parse_list_positive(value: &str, option: &str, command: &str) -> Result<usize, String> {
    parse_window_positive(value).ok_or_else(|| {
        format!("{option} must be a positive integer (1 or greater). Try '{command} --help' for options.")
    })
}

fn parse_list_skip(value: &str, command: &str) -> Result<usize, String> {
    parse_window_skip(value).ok_or_else(|| {
        format!("--skip must be a non-negative integer (0 or greater). Try '{command} --help' for options.")
    })
}

/// Reports a usage error the way the snapshot does, with the help hint.
fn usage_error(message: &str) -> ExitCode {
    fail(&format!(
        "{message}\nRun with --help to see accepted fields and examples."
    ))
}

pub(crate) fn task_usage_error(message: &str) -> ExitCode {
    usage_error(message)
}

const SEARCH_HELP: &str = "Usage: hodei-boards search [options] [query]\n\nSearch tasks, documents and decisions with the shared fuzzy index.\n\nOptions:\n  --type <type>              Limit results to task, document or decision\n  --task-type <type>         Filter task results by configured task type\n  --status <status>          Filter task results by status (not validated)\n  --exclude-status <status>  Exclude task results by status\n  --priority <priority>      Filter task results by configured priority\n  --project <project>        Filter task results by configured project\n  --modified-file <path>     Filter task results by modified file path substring\n  --limit <number>           Limit the total number of results returned\n  --max-count <n>            Print at most n items after filtering and sorting\n  --skip <n>                 Leave out the first n items after filtering and sorting\n  --count                    Print only the number of items\n  --plain                    Plain text output\n  --json                     Versioned JSON output (schemaVersion 1)\n  -h, --help                 Display this help\n\nRead-only: this command never writes task files. Exit 1 when a filter value is not configured, or\nwhen --task-type or --project is used without --type task.\n";

/// Runs the shared search surface over tasks, documents and decisions.
fn run_search(args: &[String]) -> ExitCode {
    let mut plain = false;
    let mut json = false;
    let mut count = false;
    let mut result_types: Option<Vec<String>> = None;
    let mut task_types: Vec<String> = Vec::new();
    let mut statuses_raw: Vec<String> = Vec::new();
    let mut excluded_statuses: Vec<String> = Vec::new();
    let mut priority: Option<String> = None;
    let mut projects: Vec<String> = Vec::new();
    let mut modified_files: Vec<String> = Vec::new();
    let mut limit_raw: Option<String> = None;
    let mut max_count_raw: Option<String> = None;
    let mut skip_raw: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;

    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            positionals.extend(args[index + 1..].iter().cloned());
            break;
        }
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let take_value = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            *index += 1;
            match args.get(*index) {
                Some(value) if !value.starts_with("--") => Ok(value.clone()),
                _ => Err(format!(
                    "error: option '{label}' argument missing\nRun with --help to see accepted fields and examples."
                )),
            }
        };
        match name {
            "-h" | "--help" => return print_help(SEARCH_HELP),
            "--plain" => plain = true,
            "--json" => json = true,
            "--count" => count = true,
            "--type" => match take_value("--type <type>", &mut index) {
                Ok(value) => {
                    // The snapshot treats every --type occurrence as one exact
                    // value: no comma split, no trim and no empty drop.
                    let entries = result_types.get_or_insert_with(Vec::new);
                    entries.push(value);
                }
                Err(message) => return fail(&message),
            },
            "--task-type" => match take_value("--task-type <type>", &mut index) {
                Ok(value) => task_types.extend(split_values(&value)),
                Err(message) => return fail(&message),
            },
            "--status" => match take_value("--status <status>", &mut index) {
                Ok(value) => statuses_raw.push(value),
                Err(message) => return fail(&message),
            },
            "--exclude-status" => match take_value("--exclude-status <status>", &mut index) {
                Ok(value) => excluded_statuses.extend(split_values(&value)),
                Err(message) => return fail(&message),
            },
            "--priority" => match take_value("--priority <priority>", &mut index) {
                Ok(value) => priority = Some(value),
                Err(message) => return fail(&message),
            },
            "--project" => match take_value("--project <project>", &mut index) {
                Ok(value) => projects.extend(split_values(&value)),
                Err(message) => return fail(&message),
            },
            "--modified-file" => match take_value("--modified-file <path>", &mut index) {
                Ok(value) => modified_files.extend(split_values(&value)),
                Err(message) => return fail(&message),
            },
            "--limit" => match take_value("--limit <number>", &mut index) {
                Ok(value) => limit_raw = Some(value),
                Err(message) => return fail(&message),
            },
            "--max-count" => match take_value("--max-count <n>", &mut index) {
                Ok(value) => max_count_raw = Some(value),
                Err(message) => return fail(&message),
            },
            "--skip" => match take_value("--skip <n>", &mut index) {
                Ok(value) => skip_raw = Some(value),
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return usage_error(&format!("error: unknown option '{other}'"));
            }
            other => positionals.push(other.to_string()),
        }
        index += 1;
    }

    if positionals.len() > 1 {
        return usage_error(&format!(
            "error: too many arguments for 'search'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    if plain && json {
        return fail("--json cannot be combined with --plain.");
    }
    if count && json {
        return fail(
            "--count cannot be combined with --json. Try 'backlog search --help' for options.",
        );
    }
    let max_count = match max_count_raw {
        Some(raw) => match parse_list_positive(&raw, "--max-count", "backlog search") {
            Ok(value) => Some(value),
            Err(message) => return fail(&message),
        },
        None => None,
    };
    let skip = match skip_raw {
        Some(raw) => match parse_list_skip(&raw, "backlog search") {
            Ok(value) => Some(value),
            Err(message) => return fail(&message),
        },
        None => None,
    };
    let query = positionals.first().cloned().unwrap_or_default();

    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let config = project.config.clone();

    // The snapshot resolves the result types before the filters and names the
    // unsupported ones, so the warning reaches the caller before any filter
    // error. A selection without a supported type keeps every kind, like the
    // shared index of the snapshot.
    let types = match &result_types {
        Some(values) => {
            let mut selected = SearchTypes {
                task: false,
                document: false,
                decision: false,
            };
            for value in values {
                match value.to_lowercase().as_str() {
                    "task" => selected.task = true,
                    "document" => selected.document = true,
                    "decision" => selected.decision = true,
                    other => {
                        eprintln!(
                            "Ignoring unsupported type '{other}'. Supported: task, document, decision"
                        );
                    }
                }
            }
            selected
        }
        None => {
            if !task_types.is_empty() || !projects.is_empty() || !modified_files.is_empty() {
                SearchTypes {
                    task: true,
                    document: false,
                    decision: false,
                }
            } else {
                SearchTypes::default()
            }
        }
    };

    // The snapshot refuses the task-only filters when the named types leave the
    // tasks out, and it names the option that cannot filter.
    if result_types.is_some() && !types.task {
        if !task_types.is_empty() {
            return fail("--task-type filters task results. Include --type task or omit --type.");
        }
        if !projects.is_empty() {
            return fail("--project filters task results. Include --type task or omit --type.");
        }
    }

    let canonical_excluded = if excluded_statuses.is_empty() {
        Vec::new()
    } else {
        match canonical_status_values(&config, &excluded_statuses, "exclude-status") {
            Ok(values) => values,
            Err(message) => return fail(&message),
        }
    };
    let canonical_task_types = if task_types.is_empty() {
        Vec::new()
    } else {
        match canonical_task_type_values(&config, &task_types, "task-type") {
            Ok(values) => values,
            Err(message) => return fail(&message),
        }
    };
    let canonical_projects = if projects.is_empty() {
        Vec::new()
    } else {
        match canonical_project_values(&config, &projects, &project.config_path) {
            Ok(values) => values,
            Err(message) => return fail(&message),
        }
    };
    let canonical_priority = match canonical_priority_value(&config, priority.as_deref()) {
        Ok(value) => value,
        Err(message) => return fail(&message),
    };
    let limit = match limit_raw {
        Some(raw) => match parse_list_positive(&raw, "--limit", "backlog search") {
            Ok(value) => Some(value),
            Err(message) => return fail(&message),
        },
        None => None,
    };
    let statuses = parse_status_filter(&statuses_raw);

    // The snapshot does not validate the status of a search filter: the value
    // filters the tasks and the documents and the decisions are kept.
    let filters = TaskFilterOptions {
        status: statuses.clone(),
        exclude_status: canonical_excluded,
        task_type: canonical_task_types,
        project: canonical_projects,
        priority: canonical_priority.into_iter().collect(),
        modified_files: modified_files.clone(),
        ..TaskFilterOptions::default()
    };

    let perf_start = Instant::now();
    let perf_load_before = perf_load_split_ms();
    let tasks = match load_tasks(&project) {
        Ok(tasks) => tasks,
        Err(error) => return fail(&error.to_string()),
    };
    let documents = match DocumentStore::from_project(&project).list_documents() {
        Ok(documents) => documents,
        Err(error) => return fail(&error.to_string()),
    };
    let decisions = match DecisionStore::from_project(&project).list_decisions() {
        Ok(decisions) => decisions,
        Err(error) => return fail(&error.to_string()),
    };

    perf_phase("search.load", perf_start, perf_load_before);
    let corpus = SearchCorpus {
        tasks: &tasks,
        documents: &documents,
        decisions: &decisions,
    };
    let results = search(&corpus, &query, types, &filters, limit);
    perf_phase("search.query_total", perf_start, perf_load_before);

    let skip_count = skip.unwrap_or(0);

    if count {
        let printed = search_results_in_printed_order(&results);
        let (selected, _, _, _) = select_search_window(&printed, skip_count, max_count);
        println!("{}", selected.len());
        return ExitCode::SUCCESS;
    }

    if json {
        let (selected, total, cut, next_skip) =
            select_search_window(&results, skip_count, max_count);
        let page = if cut { Some((total, next_skip)) } else { None };
        let render_start = Instant::now();
        let rendered = search_json_document(&selected, &tasks, &config, &project, page);
        perf_phase("search.render_json", render_start, perf_load_split_ms());
        print!("{rendered}");
        return ExitCode::SUCCESS;
    }

    // The snapshot groups plain results by type before it cuts the window.
    let render_start = Instant::now();
    let printed = search_results_in_printed_order(&results);
    let (selected, total, cut, next_skip) = select_search_window(&printed, skip_count, max_count);
    if !selected.is_empty() || total == 0 {
        print_search_results(&selected);
    }
    if cut {
        let shown = selected.len();
        let range = if shown > 0 {
            format!("{}-{}", skip_count + 1, skip_count + shown)
        } else {
            "0".to_string()
        };
        let mut footer = format!("Showing {range} of {total} items.");
        if let Some(next) = next_skip {
            footer.push_str(&format!(" Next: {}", search_next_command(args, next)));
        }
        println!("{footer}");
    }
    perf_phase("search.render_plain", render_start, perf_load_split_ms());
    let _ = plain;
    ExitCode::SUCCESS
}

/// Cuts a window of search results with the same bounds the snapshot uses.
fn select_search_window<'a>(
    items: &'a [SearchResult<'a>],
    skip: usize,
    max_count: Option<usize>,
) -> (Vec<SearchResult<'a>>, usize, bool, Option<usize>) {
    let total = items.len();
    let end = match max_count {
        Some(window) => total.min(skip.saturating_add(window)),
        None => total,
    };
    let selected: Vec<SearchResult<'a>> = items
        .iter()
        .skip(skip)
        .take(end.saturating_sub(skip))
        .cloned()
        .collect();
    let cut = selected.len() < total;
    let next_skip = if end < total { Some(end) } else { None };
    (selected, total, cut, next_skip)
}

/// Groups the results by type the way the plain output of the snapshot does.
fn search_results_in_printed_order<'a>(results: &'a [SearchResult<'a>]) -> Vec<SearchResult<'a>> {
    let mut ordered = Vec::new();
    for kind in [
        SearchResultKind::Task,
        SearchResultKind::Document,
        SearchResultKind::Decision,
    ] {
        for result in results {
            if result.entity.kind() == kind {
                ordered.push(result.clone());
            }
        }
    }
    ordered
}

/// Prints the grouped plain output of the search surface.
fn print_search_results(results: &[SearchResult]) {
    let mut sections: Vec<String> = Vec::new();
    for (kind, heading) in [
        (SearchResultKind::Task, "Tasks:"),
        (SearchResultKind::Document, "Documents:"),
        (SearchResultKind::Decision, "Decisions:"),
    ] {
        let rows: Vec<String> = results
            .iter()
            .filter(|result| result.entity.kind() == kind)
            .map(format_search_result_row)
            .collect();
        if !rows.is_empty() {
            let mut section = String::from(heading);
            for row in rows {
                section.push('\n');
                section.push_str(&row);
            }
            sections.push(section);
        }
    }
    if sections.is_empty() {
        println!("No results found.");
    } else {
        println!("{}", sections.join("\n\n"));
    }
}

/// Formats one result row the way the plain output of the snapshot does.
fn format_search_result_row(result: &SearchResult) -> String {
    let score = format_search_score(result.score);
    match &result.entity {
        SearchEntity::Task(task) => {
            let status = if task.status.is_empty() {
                String::new()
            } else {
                format!(" ({})", task.status)
            };
            let priority = match &task.priority {
                Some(value) if !value.is_empty() => format!(" [{}]", value.to_uppercase()),
                _ => String::new(),
            };
            format!("  {} - {}{status}{priority}{score}", task.id, task.title)
        }
        SearchEntity::Document(document) => {
            format!(
                "  {} - {}{score}",
                document_selector(document),
                document.title
            )
        }
        SearchEntity::Decision(decision) => {
            format!("  {} - {}{score}", decision.id, decision.title)
        }
    }
}

/// Formats the score suffix the way the plain output of the snapshot does.
fn format_search_score(score: Option<f64>) -> String {
    match score {
        None => String::new(),
        Some(value) => {
            let scaled = ((1.0 - value) * 1000.0).round() / 1000.0;
            format!(" [score {scaled:.3}]")
        }
    }
}

/// Builds the command that prints the following window of results.
fn search_next_command(args: &[String], next_skip: usize) -> String {
    let value_flags = [
        "--type",
        "--task-type",
        "--status",
        "--exclude-status",
        "--priority",
        "--project",
        "--modified-file",
        "--limit",
        "--max-count",
    ];
    let mut kept: Vec<String> = vec!["backlog".to_string(), "search".to_string()];
    let mut after_separator: Vec<String> = Vec::new();
    let mut cursor = 0usize;
    while cursor < args.len() {
        let current = args[cursor].clone();
        if current == "--" {
            after_separator = args[cursor..].to_vec();
            break;
        }
        if current == "--skip" {
            cursor += 2;
            continue;
        }
        if current.starts_with("--skip=") {
            cursor += 1;
            continue;
        }
        kept.push(current.clone());
        if value_flags.contains(&current.as_str()) && cursor + 1 < args.len() {
            cursor += 1;
            kept.push(args[cursor].clone());
        }
        cursor += 1;
    }
    kept.push("--skip".to_string());
    kept.push(next_skip.to_string());
    kept.extend(after_separator);
    kept.iter()
        .map(|argument| quote_shell_argument(argument))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Renders the versioned JSON document of one search window.
fn search_json_document(
    results: &[SearchResult],
    all_tasks: &[Task],
    config: &BacklogConfig,
    project: &ProjectContext,
    page: Option<(usize, Option<usize>)>,
) -> String {
    let mut out = String::new();
    let readiness_index = ReadinessIndex::new(all_tasks, config);
    out.push_str("{\n");
    out.push_str("  \"schemaVersion\": 1,\n");
    out.push_str("  \"kind\": \"search\",\n");
    out.push_str("  \"results\": [");
    for (position, result) in results.iter().enumerate() {
        if position > 0 {
            out.push(',');
        }
        out.push_str("\n    {\n");
        match &result.entity {
            SearchEntity::Task(task) => {
                out.push_str("      \"type\": \"task\",\n");
                out.push_str("      \"data\": ");
                out.push_str(&indent_json_block(
                    &serde_json::to_string_pretty(&summary_with_index(
                        task,
                        &readiness_index,
                        config,
                    ))
                    .unwrap_or_else(|_| "{}".to_string()),
                    6,
                ));
            }
            SearchEntity::Document(document) => {
                out.push_str("      \"type\": \"document\",\n");
                out.push_str("      \"data\": ");
                out.push_str(&indent_json_block(
                    &document_summary_json(document, project),
                    6,
                ));
            }
            SearchEntity::Decision(decision) => {
                out.push_str("      \"type\": \"decision\",\n");
                out.push_str("      \"data\": ");
                out.push_str(&indent_json_block(&decision_summary_json(decision), 6));
            }
        }
        out.push_str("\n    }");
    }
    if !results.is_empty() {
        out.push_str("\n  ]");
    } else {
        out.push_str("]");
    }
    if let Some((total, next_skip)) = page {
        out.push_str(&format!(",\n  \"total\": {total}"));
        match next_skip {
            Some(next) => out.push_str(&format!(",\n  \"nextSkip\": {next}")),
            None => out.push_str(",\n  \"nextSkip\": null"),
        }
    }
    out.push_str("\n}\n");
    out
}

/// Renders the summary of one document for the search JSON document.
fn document_summary_json(document: &Document, project: &ProjectContext) -> String {
    let path = project_relative_path(project, &document.path);
    if document.kind == DocumentKind::File {
        return format!(
            "{{\n  \"kind\": \"file\",\n  \"id\": null,\n  \"selector\": {},\n  \"title\": {},\n  \"path\": {}\n}}",
            serde_json::to_string(&document_selector(document)).unwrap_or_else(|_| "\"\"".to_string()),
            serde_json::to_string(&document.title).unwrap_or_else(|_| "\"\"".to_string()),
            serde_json::to_string(&path).unwrap_or_else(|_| "null".to_string()),
        );
    }
    format!(
        "{{\n  \"id\": {},\n  \"title\": {},\n  \"type\": {},\n  \"path\": {},\n  \"tags\": {},\n  \"createdAt\": {},\n  \"updatedAt\": {}\n}}",
        serde_json::to_string(&document.id).unwrap_or_else(|_| "\"\"".to_string()),
        serde_json::to_string(&document.title).unwrap_or_else(|_| "\"\"".to_string()),
        serde_json::to_string(&document.doc_type).unwrap_or_else(|_| "\"\"".to_string()),
        serde_json::to_string(&path).unwrap_or_else(|_| "null".to_string()),
        json_string_array(&document.tags),
        serde_json::to_string(&normalize_public_date(Some(document.created_date.as_str())))
            .unwrap_or_else(|_| "null".to_string()),
        serde_json::to_string(&normalize_public_date(document.updated_date.as_deref()))
            .unwrap_or_else(|_| "null".to_string()),
    )
}

/// Renders a list of strings as a pretty JSON array.
fn json_string_array(values: &[String]) -> String {
    if values.is_empty() {
        return "[]".to_string();
    }
    let mut out = String::from("[\n");
    for (index, value) in values.iter().enumerate() {
        if index > 0 {
            out.push_str(",\n");
        }
        out.push_str("    ");
        out.push_str(&serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_string()));
    }
    out.push_str("\n  ]");
    out
}

/// Renders the summary of one decision for the search JSON document.
fn decision_summary_json(decision: &Decision) -> String {
    let mut out = String::new();
    out.push_str("{\n");
    out.push_str(&format!(
        "  \"id\": {},\n",
        serde_json::to_string(&decision.id).unwrap_or_default()
    ));
    out.push_str(&format!(
        "  \"title\": {},\n",
        serde_json::to_string(&decision.title).unwrap_or_default()
    ));
    out.push_str(&format!(
        "  \"status\": {},\n",
        serde_json::to_string(&decision.status).unwrap_or_default()
    ));
    out.push_str(&format!(
        "  \"date\": {},\n",
        serde_json::to_string(&normalize_public_date(Some(decision.date.as_str())))
            .unwrap_or_default()
    ));
    out.push_str(&format!(
        "  \"supersededBy\": {}",
        serde_json::to_string(&decision.superseded_by).unwrap_or_default()
    ));
    if let Some(source_project) = decision
        .source_project
        .as_ref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!(
            ",\n  \"sourceProject\": {}",
            serde_json::to_string(source_project).unwrap_or_default()
        ));
    }
    if let Some(source_id) = decision
        .source_decision_id
        .as_ref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!(
            ",\n  \"sourceDecisionId\": {}",
            serde_json::to_string(source_id).unwrap_or_default()
        ));
    }
    out.push_str("\n}");
    out
}

/// Indents a nested JSON block so it hangs under the key that opens it.
///
/// The first line stays on the key line; the rest of the block moves to the
/// indentation of the members of the nested object.
fn indent_json_block(text: &str, spaces: usize) -> String {
    let pad = " ".repeat(spaces);
    let mut lines = text.lines();
    let mut out = String::new();
    if let Some(first) = lines.next() {
        out.push_str(first);
    }
    for line in lines {
        out.push('\n');
        out.push_str(&pad);
        out.push_str(line);
    }
    out
}

/// Returns the path of a document relative to the project root.
fn project_relative_path(project: &ProjectContext, relative: &str) -> Option<String> {
    let docs_dir = project.backlog_path.join("docs");
    let full = docs_dir.join(relative);
    let root = project.root.clone();
    full.strip_prefix(&root)
        .ok()
        .map(|path| path.to_string_lossy().replace('\\', "/"))
}

/// Normalizes a status name the way the snapshot compares configured statuses.
fn normalized_status_name(value: &str) -> String {
    value
        .to_lowercase()
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect()
}

/// Resolves the configured statuses of a filter value.
fn canonical_status_values(
    config: &BacklogConfig,
    values: &[String],
    label: &str,
) -> Result<Vec<String>, String> {
    let mut canonical: Vec<String> = Vec::new();
    let mut invalid = Vec::new();
    for value in values {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        let wanted = normalized_status_name(trimmed);
        match config
            .statuses
            .iter()
            .find(|status| normalized_status_name(status) == wanted)
        {
            Some(status) => {
                if !canonical.contains(status) {
                    canonical.push(status.clone());
                }
            }
            None => invalid.push(trimmed.to_string()),
        }
    }
    if !invalid.is_empty() {
        return Err(format!(
            "Invalid {label}: {}. Valid statuses are: {}",
            invalid.join(", "),
            config.statuses.join(", ")
        ));
    }
    Ok(canonical)
}

/// Resolves the configured task types of a filter value.
fn canonical_task_type_values(
    config: &BacklogConfig,
    values: &[String],
    label: &str,
) -> Result<Vec<String>, String> {
    let configured = task_type_values(config);
    let mut canonical = Vec::new();
    let mut invalid = Vec::new();
    for value in values {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        match configured
            .iter()
            .find(|task_type| task_type.to_lowercase() == trimmed.to_lowercase())
        {
            Some(task_type) => canonical.push(task_type.clone()),
            None => invalid.push(trimmed.to_string()),
        }
    }
    if !invalid.is_empty() {
        return Err(format!(
            "Invalid {label}: {}. Valid types are: {}",
            invalid.join(", "),
            configured.join(", ")
        ));
    }
    Ok(canonical)
}

/// Resolves the configured projects of a filter value.
fn canonical_project_values(
    config: &BacklogConfig,
    values: &[String],
    config_path: &Path,
) -> Result<Vec<String>, String> {
    let configured = project_values(config);
    if configured.is_empty() {
        return Err(format!(
            "No projects are configured. Add a 'projects:' list to {}.",
            config_path.display()
        ));
    }
    let mut canonical = Vec::new();
    let mut invalid = Vec::new();
    for value in values {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        match configured
            .iter()
            .find(|project| project.to_lowercase() == trimmed.to_lowercase())
        {
            Some(project) => canonical.push(project.clone()),
            None => invalid.push(trimmed.to_string()),
        }
    }
    if !invalid.is_empty() {
        return Err(format!(
            "Invalid project: {}. Valid projects are: {}",
            invalid.join(", "),
            configured.join(", ")
        ));
    }
    Ok(canonical)
}

/// Resolves the configured priority of a filter value.
fn canonical_priority_value(
    config: &BacklogConfig,
    value: Option<&str>,
) -> Result<Option<String>, String> {
    let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    let configured = priority_options(config);
    match configured
        .iter()
        .find(|(_, option)| option.eq_ignore_ascii_case(value))
    {
        Some((_, option)) => Ok(Some(option.clone())),
        None => Err(format!(
            "Invalid priority: {value}. Valid values are: {}",
            configured
                .iter()
                .map(|(label, _)| label.clone())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// Extracts `--idempotency-key <key>` (or `=<key>`) from one CLI
/// invocation, returning the cleaned arguments the handlers see.
/// The first key wins; later occurrences are dropped with it.
fn extract_cli_idempotency(rest: &[String]) -> Result<Option<(String, Vec<String>)>, ExitCode> {
    let mut key: Option<String> = None;
    let mut cleaned: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < rest.len() {
        let arg = &rest[index];
        if arg == "--idempotency-key" {
            match rest.get(index + 1) {
                Some(value) if !value.starts_with('-') => {
                    if key.is_none() {
                        key = Some(value.clone());
                    }
                    index += 2;
                }
                _ => {
                    return Err(fail(
                        "error: option '--idempotency-key' argument missing\nNext: pass --idempotency-key <key> with a non-empty value, or omit the option.",
                    ));
                }
            }
        } else if let Some(value) = arg.strip_prefix("--idempotency-key=") {
            if key.is_none() {
                key = Some(value.to_string());
            }
            index += 1;
        } else {
            cleaned.push(arg.clone());
            index += 1;
        }
    }
    Ok(key.map(|key| (key, cleaned)))
}

/// First subcommand token of one invocation, skipping the output
/// format flags the area dispatchers accept before it.
fn cli_subcommand(args: &[String]) -> Option<(usize, String)> {
    args.iter().enumerate().find_map(|(index, arg)| {
        if arg == "--plain" || arg == "--json" {
            None
        } else {
            Some((index, arg.clone()))
        }
    })
}

/// Whether one CLI invocation mutates tasks, decisions, documents,
/// reservations or evidence in the sense of the retry contract.
fn cli_mutation(area: &str, args: &[String]) -> bool {
    let Some((index, subcommand)) = cli_subcommand(args) else {
        return false;
    };
    let nested = cli_subcommand(&args[index + 1..]).map(|(_, token)| token);
    match area {
        "task" => match subcommand.as_str() {
            "create" | "edit" | "archive" | "delete" | "restore" | "demote" | "ask"
            | "answer" | "promote-answer" | "claim" | "renew" | "release" | "run" => true,
            "next" => args.iter().any(|arg| arg == "--claim"),
            "evidence" => matches!(
                nested.as_deref(),
                Some("add" | "accept" | "claim" | "evaluate" | "import")
            ),
            "change" => matches!(nested.as_deref(), Some("apply" | "draft" | "redo")),
            _ => false,
        },
        "doc" | "decision" => matches!(
            subcommand.as_str(),
            "create" | "update" | "edit" | "archive" | "restore" | "delete"
        ),
        _ => false,
    }
}

/// Stable operation identity of one CLI invocation, including the
/// nested token of the two-level task commands.
fn cli_operation(area: &str, args: &[String]) -> String {
    let Some((index, subcommand)) = cli_subcommand(args) else {
        return format!("cli:{area}");
    };
    if matches!(subcommand.as_str(), "evidence" | "change") {
        if let Some((_, nested)) = cli_subcommand(&args[index + 1..]) {
            return format!("cli:{area}:{subcommand}:{nested}");
        }
    }
    format!("cli:{area}:{subcommand}")
}

/// Scope actor of one CLI invocation, from its actor option.
/// Both spellings count: the separate-token form
/// (`--actor alice`, `--producer probe`) and the inline form
/// (`--actor=alice`). Without the inline form (or `--producer`)
/// the same logical actor would scope differently per spelling
/// and a retry could slip past the ledger lookup as a new
/// identity instead of replaying or conflicting.
fn cli_actor_scope(args: &[String]) -> String {
    const ACTOR_OPTIONS: [&str; 4] = ["--actor", "--accept-by", "--author", "--producer"];
    let mut index = 0usize;
    while index < args.len() {
        let arg = args[index].as_str();
        for option in ACTOR_OPTIONS {
            if arg == option {
                if let Some(value) = args.get(index + 1) {
                    return crate::idempotency::normalize_actor(value);
                }
            } else if let Some(value) = arg.strip_prefix(&format!("{option}=")) {
                return crate::idempotency::normalize_actor(value);
            }
        }
        index += 1;
    }
    String::new()
}

/// Whether an invocation carries a personal-project selection in
/// either spelling the personal handler accepts: the separate
/// token `--personal <selector>` or the inline `--personal=<slug>`.
/// Missing the inline form would let the idempotency wrapper
/// extract the retry key and lock the checkout ledger for a
/// command that actually runs against the personal project.
fn cli_has_personal_selection(rest: &[String]) -> bool {
    rest.iter()
        .any(|arg| arg == "--personal" || arg.starts_with("--personal="))
}

/// Dispatches one task, doc or decision invocation by area.
fn dispatch_cli_area(area: &str, args: &[String]) -> ExitCode {
    match area {
        "task" => run_task(args),
        "doc" => run_doc(args),
        _ => run_decision(args),
    }
}

/// Dispatches one invocation and returns its exit code plus the
/// first line of its stdout, so the idempotency receipt can carry
/// the original result and a replay can hand it back (a caller
/// that lost the first response still learns which record the
/// first call created). Stdout is redirected to a scratch file
/// for the duration of the dispatch and streamed back afterwards;
/// stderr stays live throughout. Any redirection failure falls
/// back to a plain dispatch with no captured line.
#[cfg(unix)]
fn dispatch_cli_area_captured(area: &str, args: &[String]) -> (ExitCode, Option<String>) {
    use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
    use std::os::unix::io::AsFd;

    let mut stdout = std::io::stdout();
    let _ = stdout.flush();
    let Ok(saved) = nix::unistd::dup(stdout.as_fd()) else {
        return (dispatch_cli_area(area, args), None);
    };
    let scratch = std::env::temp_dir().join(format!(
        "hodei-boards-idem-{}-{}.out",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or_default()
    ));
    let Ok(scratch_file) = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&scratch)
    else {
        return (dispatch_cli_area(area, args), None);
    };
    if nix::unistd::dup2_stdout(scratch_file.as_fd()).is_err() {
        let _ = std::fs::remove_file(&scratch);
        return (dispatch_cli_area(area, args), None);
    }
    let code = dispatch_cli_area(area, args);
    let _ = stdout.flush();
    drop(scratch_file);
    let restored = nix::unistd::dup2_stdout(saved.as_fd()).is_ok();
    let first_line = {
        let Ok(file) = std::fs::File::open(&scratch) else {
            let _ = std::fs::remove_file(&scratch);
            return (code, None);
        };
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        let _ = reader.by_ref().take(8192).read_line(&mut line);
        let line = line.trim_end_matches(['\r', '\n']).to_string();
        let _ = reader.seek(SeekFrom::Start(0));
        if restored {
            let mut lock = stdout.lock();
            let _ = std::io::copy(&mut reader, &mut lock);
            let _ = lock.flush();
        } else if let Ok(owned) = saved.as_fd().try_clone_to_owned() {
            let mut file = std::fs::File::from(owned);
            let _ = std::io::copy(&mut reader, &mut file);
            let _ = file.flush();
        }
        if line.is_empty() || line == "{" || line == "[" {
            None
        } else {
            Some(line)
        }
    };
    let _ = std::fs::remove_file(&scratch);
    (code, first_line)
}

/// Non-unix fallback: dispatch without stdout capture.
#[cfg(not(unix))]
fn dispatch_cli_area_captured(area: &str, args: &[String]) -> (ExitCode, Option<String>) {
    (dispatch_cli_area(area, args), None)
}

/// Runs one task, doc or decision command, honoring its
/// `--idempotency-key` when it carries one: a matching retry
/// replays without dispatching again, a key reused with different
/// content fails as a typed conflict before anything is applied,
/// and a first success records its receipt. Output format flags
/// are not content and never change the fingerprint.
fn run_with_cli_idempotency(area: &str, rest: &[String]) -> ExitCode {
    // Personal managed projects resolve a different project than
    // the checkout the ledger lookup would open here, so their
    // commands keep the untouched dispatch (and option errors).
    // Both spellings bypass, so with `--personal=<slug>` the key
    // stays an unknown option for the personal handler exactly as
    // it does after the separate-token form: no ledger, no effect.
    if cli_has_personal_selection(rest) {
        return dispatch_cli_area(area, rest);
    }
    let (key, cleaned) = match extract_cli_idempotency(rest) {
        Ok(Some(pair)) => pair,
        Ok(None) => return dispatch_cli_area(area, rest),
        Err(code) => return code,
    };
    if key.trim().is_empty() {
        return fail(
            "error: option '--idempotency-key' requires a non-empty value\nNext: pass --idempotency-key <key> with a non-empty value, or omit the option.",
        );
    }
    // A caller that supplies a key believes the call is protected
    // against duplicate effects; a verb outside the ledger
    // coverage must therefore refuse before dispatching instead
    // of silently running unprotected (for example `task
    // execution` or `task fabric`). Accepted means protected.
    if !cli_mutation(area, &cleaned) {
        let operation = cli_operation(area, &cleaned);
        return fail(&format!(
            "error: --idempotency-key is not supported for '{operation}' because that command is not covered by the idempotency ledger; nothing was executed.\nNext: omit --idempotency-key for this command, or use a covered mutating command (see `capabilities describe`)."
        ));
    }
    // `task run` has its own native key (`--key`, of which
    // `--idempotency-key` is an alias in its parser): reinject
    // the caller's key as `--key` so the run receipt and evidence
    // carry the key the user asked for, and its typed native
    // conflict stays intact beneath the ledger.
    let dispatch_args: Vec<String> = if area == "task"
        && cli_subcommand(&cleaned).map(|(_, token)| token).as_deref() == Some("run")
    {
        let mut args = cleaned.clone();
        args.push("--key".to_string());
        args.push(key.clone());
        args
    } else {
        cleaned.clone()
    };
    let Ok(project) = project_context() else {
        return dispatch_cli_area(area, &dispatch_args);
    };
    let ledger = crate::idempotency::Ledger::for_backlog(&project.backlog_path);
    let operation = cli_operation(area, &cleaned);
    let scope_actor = cli_actor_scope(&cleaned);
    let content: Vec<String> = cleaned
        .iter()
        .filter(|arg| arg.as_str() != "--json" && arg.as_str() != "--plain")
        .cloned()
        .collect();
    let fingerprint = crate::idempotency::fingerprint(&serde_json::json!(content));
    // Serialize lookup+dispatch+store under the ledger lock: two
    // concurrent processes with the same scoped key must not both
    // observe a miss and apply their effects twice. The second
    // waits, then replays (or conflicts) on the first receipt.
    let hold = match ledger.acquire_hold() {
        Ok(hold) => hold,
        Err(error) => return fail(&format!("error: idempotency ledger: {error}")),
    };
    match ledger.lookup(&operation, &scope_actor, &key) {
        Ok(Some(found)) if found.fingerprint == fingerprint => {
            if cleaned.iter().any(|arg| arg == "--json") {
                println!(
                    "{}",
                    serde_json::json!({
                        "schemaVersion": 1,
                        "kind": "idempotency-replay",
                        "operation": operation,
                        "scopeActor": scope_actor,
                        "key": key,
                        "replayed": true,
                        "result": found.result,
                    })
                );
            } else if let Some(first_line) = found
                .result
                .get("stdoutFirstLine")
                .and_then(serde_json::Value::as_str)
            {
                println!(
                    "Idempotent replay: {operation} for key '{key}' was already applied with the same content; no effects were applied again. Original result: {first_line}"
                );
            } else {
                println!(
                    "Idempotent replay: {operation} for key '{key}' was already applied with the same content; no effects were applied again."
                );
            }
            return ExitCode::SUCCESS;
        }
        Ok(Some(_)) => {
            return fail(&format!(
                "error: {}: key '{key}' for {operation} (scope actor '{scope_actor}') was already used with different content. Next: {}",
                crate::idempotency::CONFLICT_CODE,
                crate::idempotency::CONFLICT_NEXT_ACTION
            ));
        }
        Ok(None) => {}
        Err(error) => return fail(&format!("error: idempotency ledger: {error}")),
    }
    let (code, first_line) = dispatch_cli_area_captured(area, &dispatch_args);
    if code == ExitCode::SUCCESS {
        let mut result = serde_json::json!({"summary": "completed"});
        if let Some(first_line) = first_line {
            result["stdoutFirstLine"] = serde_json::json!(first_line);
        }
        let record = crate::idempotency::Record {
            operation,
            scope_actor,
            key,
            fingerprint,
            result,
        };
        if let Err(error) = ledger.store_locked(&record, &hold) {
            eprintln!(
                "warning: the command completed but its idempotency receipt could not be recorded ({error}); do not retry blindly with the same key"
            );
        }
    }
    code
}

fn run_task(args: &[String]) -> ExitCode {
    if args.is_empty() {
        return print_help(TASK_HELP);
    }
    let mut plain = false;
    let mut json = false;
    let mut cursor = 0usize;
    while cursor < args.len() {
        match args[cursor].as_str() {
            "-h" | "--help" => return print_help(TASK_HELP),
            "--plain" => {
                plain = true;
                cursor += 1;
            }
            "--json" => {
                json = true;
                cursor += 1;
            }
            _ => break,
        }
    }
    if cursor < args.len()
        && matches!(
            args[cursor].as_str(),
            "list"
                | "board-cards"
                | "history-tasks"
                | "view"
                | "create"
                | "edit"
                | "archive"
                | "delete"
                | "restore"
                | "demote"
                | "complete"
                | "ask"
                | "answer"
                | "promote-answer"
                | "explain"
                | "semantic-explain"
                | "claim"
                | "renew"
                | "release"
                | "next"
                | "why"
                | "evidence"
                | "run"
                | "change"
                | "execution"
                | "fabric"
        )
    {
        let subcommand = args[cursor].as_str();
        if subcommand == "complete" {
            if json {
                return task_usage_error("error: unknown option '--json'");
            }
            let mut after_separator = false;
            for arg in &args[cursor + 1..] {
                if arg == "--" {
                    after_separator = true;
                    continue;
                }
                if !after_separator && arg == "--json" {
                    return task_usage_error("error: unknown option '--json'");
                }
            }
            eprintln!("backlog task complete was removed. Use backlog task archive <id>.");
            return ExitCode::from(1);
        }
        let mut rest: Vec<String> = Vec::new();
        if plain
            && matches!(
                subcommand,
                "list"
                    | "board-cards"
                    | "history-tasks"
                    | "view"
                    | "create"
                    | "edit"
                    | "ask"
                    | "answer"
                    | "promote-answer"
                    | "explain"
                    | "semantic-explain"
                    | "claim"
                    | "renew"
                    | "release"
                    | "next"
                    | "why"
                    | "evidence"
                    | "run"
                    | "change"
                    | "execution"
                    | "fabric"
            )
        {
            rest.push("--plain".to_string());
        }
        if json {
            match subcommand {
                "list" | "board-cards" | "history-tasks" | "view" | "explain"
                | "semantic-explain" | "claim" | "renew" | "release" | "next" | "why"
                | "evidence" | "run" | "change" | "execution" | "fabric" => {
                    rest.push("--json".to_string())
                }
                "create" => return create_usage_error("error: unknown option '--json'"),
                "edit" => return edit_usage_error("error: unknown option '--json'"),
                _ => return task_usage_error("error: unknown option '--json'"),
            }
        }
        rest.extend(args[cursor + 1..].iter().cloned());
        if let Some(personal) = extract_personal_selection(&rest) {
            return match personal {
                Ok((selector, cleaned)) => {
                    crate::personal_project::task_command(subcommand, &selector, &cleaned)
                }
                Err(message) => fail(&message),
            };
        }
        let mut command_args: Vec<String> = vec!["task".to_string()];
        command_args.extend(args.iter().cloned());
        return match subcommand {
            "list" => task_list(&rest, &command_args),
            "board-cards" => task_board_cards_cmd(&rest),
            "history-tasks" => task_history_tasks_cmd(&rest),
            "view" => task_view(&rest),
            "create" => task_create(&rest),
            "edit" => task_edit(&rest),
            "archive" => task_lifecycle_simple(&rest, "archive"),
            "delete" => task_lifecycle_simple(&rest, "delete"),
            "restore" => task_lifecycle_simple(&rest, "restore"),
            "ask" => task_ask(&rest),
            "answer" => task_answer(&rest),
            "promote-answer" => task_promote_answer(&rest),
            "explain" => task_explain(&rest),
            "semantic-explain" => task_semantic_explain(&rest),
            "claim" => task_claim_cmd(&rest, "claim"),
            "renew" => task_claim_cmd(&rest, "renew"),
            "release" => task_claim_cmd(&rest, "release"),
            "next" => task_next_cmd(&rest),
            "why" => task_why_cmd(&rest),
            "evidence" => task_evidence_cmd(&rest),
            "run" => task_run_cmd(&rest),
            "change" => task_change_cmd(&rest),
            "execution" => task_execution_cmd(&rest),
            "fabric" => task_fabric_cmd(&rest),
            _ => task_lifecycle_simple(&rest, "demote"),
        };
    }
    let mut positionals: Vec<String> = Vec::new();
    for arg in &args[cursor..] {
        match arg.as_str() {
            "-h" | "--help" => return print_help(TASK_HELP),
            "--plain" => plain = true,
            "--json" => json = true,
            other if other.starts_with('-') => {
                return task_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
    }
    if positionals.len() > 1 {
        return task_usage_error(&format!(
            "error: too many arguments for 'task'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    if json && plain {
        return fail("--json cannot be combined with --plain.");
    }
    let Some(id) = positionals.first() else {
        return print_help(TASK_HELP);
    };
    let mut view_args = vec![id.clone()];
    if json {
        view_args.push("--json".to_string());
    }
    task_view(&view_args)
}

fn task_next_command(command_args: &[String], next_skip: usize) -> String {
    let value_flags = [
        "-s",
        "--status",
        "--exclude-status",
        "-a",
        "--assignee",
        "-m",
        "--milestone",
        "-p",
        "--parent",
        "--priority",
        "--type",
        "--project",
        "-l",
        "--labels",
        "--search",
        "--limit",
        "--sort",
        "--max-count",
    ];
    let mut kept: Vec<String> = Vec::new();
    let mut after_separator: Vec<String> = Vec::new();
    let mut cursor = 0usize;
    while cursor < command_args.len() {
        let current = command_args[cursor].clone();
        if current == "--" {
            after_separator = command_args[cursor..].to_vec();
            break;
        }
        if current == "--skip" {
            cursor += 2;
            continue;
        }
        if current.starts_with("--skip=") {
            cursor += 1;
            continue;
        }
        kept.push(current.clone());
        if value_flags.contains(&current.as_str()) && cursor + 1 < command_args.len() {
            cursor += 1;
            kept.push(command_args[cursor].clone());
        }
        cursor += 1;
    }
    kept.push("--skip".to_string());
    kept.push(next_skip.to_string());
    kept.extend(after_separator);
    let mut parts: Vec<String> = vec!["backlog".to_string()];
    parts.extend(kept);
    parts
        .iter()
        .map(|arg| quote_shell_argument(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn task_list(args: &[String], command_args: &[String]) -> ExitCode {
    let mut options = ListOptions::default();
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let take_value = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            *index += 1;
            match args.get(*index) {
                Some(value) if !value.starts_with("--") => Ok(value.clone()),
                _ => Err(format!(
                    "error: option '{label}' argument missing\nRun with --help to see accepted fields and examples."
                )),
            }
        };
        match name {
            "-h" | "--help" => return print_help(TASK_LIST_HELP),
            "--plain" => options.plain = true,
            "--json" => options.json = true,
            "--watch" => options.watch = true,
            "--unassigned" => options.unassigned = true,
            "--needs-feedback" => options.needs_feedback = true,
            "--ready" => options.ready = true,
            "--count" => options.count = true,
            "-s" | "--status" => match take_value("-s, --status <status>", &mut index) {
                Ok(value) => options.status.push(value),
                Err(message) => return fail(&message),
            },
            "--exclude-status" => match take_value("--exclude-status <status>", &mut index) {
                Ok(value) => options.exclude_status.extend(split_values(&value)),
                Err(message) => return fail(&message),
            },
            "-a" | "--assignee" => match take_value("-a, --assignee <assignee>", &mut index) {
                Ok(value) => options.assignee = Some(value),
                Err(message) => return fail(&message),
            },
            "-m" | "--milestone" => match take_value("-m, --milestone <milestone>", &mut index) {
                Ok(value) => options.milestone = Some(value),
                Err(message) => return fail(&message),
            },
            "-p" | "--parent" => match take_value("-p, --parent <taskId>", &mut index) {
                Ok(value) => options.parent = Some(value),
                Err(message) => return fail(&message),
            },
            "--priority" => match take_value("--priority <priority>", &mut index) {
                Ok(value) => options.priority = Some(value),
                Err(message) => return fail(&message),
            },
            "--type" => match take_value("--type <type>", &mut index) {
                Ok(value) => options.task_type.extend(split_values(&value)),
                Err(message) => return fail(&message),
            },
            "--project" => match take_value("--project <project>", &mut index) {
                Ok(value) => options.project.extend(split_values(&value)),
                Err(message) => return fail(&message),
            },
            "-l" | "--labels" => match take_value("-l, --labels <labels>", &mut index) {
                Ok(value) => options.labels.extend(split_values(&value)),
                Err(message) => return fail(&message),
            },
            "--search" => match take_value("--search <query>", &mut index) {
                Ok(value) => options.search = Some(value),
                Err(message) => return fail(&message),
            },
            "--limit" => match take_value("--limit <number>", &mut index)
                .and_then(|value| parse_list_positive(&value, "--limit", "backlog task list"))
            {
                Ok(value) => options.limit = Some(value),
                Err(message) => return fail(&message),
            },
            "--sort" => match take_value("--sort <field>", &mut index) {
                Ok(value) => {
                    let lower = value.to_lowercase();
                    if !matches!(lower.as_str(), "priority" | "id" | "ordinal") {
                        return fail(&format!(
                            "Invalid sort field: {value}. Valid values are: priority, id, ordinal"
                        ));
                    }
                    options.sort = Some(lower);
                }
                Err(message) => return fail(&message),
            },
            "--max-count" => match take_value("--max-count <n>", &mut index)
                .and_then(|value| parse_list_positive(&value, "--max-count", "backlog task list"))
            {
                Ok(value) => options.max_count = Some(value),
                Err(message) => return fail(&message),
            },
            "--skip" => match take_value("--skip <n>", &mut index)
                .and_then(|value| parse_list_skip(&value, "backlog task list"))
            {
                Ok(value) => options.skip = Some(value),
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return task_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if !positionals.is_empty() {
        return task_usage_error(&format!(
            "error: too many arguments for 'list'. Expected 0 arguments but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let mut flag_errors: Vec<&str> = Vec::new();
    if options.json && options.plain {
        flag_errors.push("--json cannot be combined with --plain.");
    }
    if options.watch && (!options.json || options.plain) {
        flag_errors.push("--watch requires --json and cannot be combined with --plain.");
    }
    if !flag_errors.is_empty() {
        for message in flag_errors {
            eprintln!("{message}");
        }
        return ExitCode::from(1);
    }
    if options.assignee.is_some() && options.unassigned {
        return fail("--unassigned cannot be combined with --assignee.");
    }
    if options.json && options.count {
        return fail(
            "--count cannot be combined with --json. Try 'backlog task list --help' for options.",
        );
    }
    if options.watch {
        return run_task_list_watch(&options);
    }
    let selection = match task_list_select(&options) {
        Ok(selection) => selection,
        Err(code) => return code,
    };
    let TaskListSelection {
        windowed,
        total,
        next_skip,
        cut,
        skip_count,
        all_tasks,
        resolved_parent,
        config,
    } = selection;
    let config = &config;
    if !options.json && !options.plain && !options.count && crate::tui::interactive_terminal() {
        let initial = windowed.first().map(|task| task.id.clone());
        return match project_context() {
            Ok(project) => match crate::tui::run_list(project, initial) {
                Ok(()) => ExitCode::SUCCESS,
                Err(message) => fail(&format!("error: {message}")),
            },
            Err(code) => code,
        };
    }
    if options.count {
        println!("{}", windowed.len());
        return ExitCode::SUCCESS;
    }
    if options.json {
        let page = if cut { Some((total, next_skip)) } else { None };
        let render_start = Instant::now();
        let rendered = render_task_list_json(&windowed, &all_tasks, config, page);
        perf_phase("task_list.render_json", render_start, perf_load_split_ms());
        print!("{rendered}");
    } else {
        if !windowed.is_empty() || total == 0 {
            if windowed.is_empty() {
                if let Some((display, _)) = &resolved_parent {
                    println!("No child tasks found for parent task {display}.");
                } else {
                    print!("No tasks found.\n");
                }
            } else {
                let render_start = Instant::now();
                let rendered = render_task_list_plain(&windowed, options.sort.as_deref(), config);
                perf_phase("task_list.render_plain", render_start, perf_load_split_ms());
                print!("{rendered}");
            }
        }
        if cut {
            let shown = windowed.len();
            let range = if shown > 0 {
                format!("{}-{}", skip_count + 1, skip_count + shown)
            } else {
                "0".to_string()
            };
            let mut footer = format!("Showing {range} of {total} items.");
            if let Some(next) = next_skip {
                footer.push_str(&format!(" Next: {}", task_next_command(command_args, next)));
            }
            println!("{footer}");
        }
    }
    let _ = options.plain;
    ExitCode::SUCCESS
}

/// Selection of one task list snapshot.
struct TaskListSelection {
    windowed: Vec<Task>,
    total: usize,
    next_skip: Option<usize>,
    cut: bool,
    skip_count: usize,
    all_tasks: Vec<Task>,
    resolved_parent: Option<(String, String)>,
    config: BacklogConfig,
}

/// Reads and filters the tasks of one task list snapshot.
///
/// The watch reuses this selection on every pass, so the emitted documents
/// apply the same filters, sorting and limits as the one-shot listing.
const TASK_BOARD_CARDS_HELP: &str = "Usage: hodei-boards task board-cards [--status-id <status>] [--limit <n>] [--after <cursor>] [--plain | --json]\n\nRead one cursor page of board cards through the shared query core (HDB-362): manual board order, or completion recency for the terminal column, with the same nextCursor the GUI HTTP route issues for the same query and snapshot. Each card carries the live claim summary (claimState, claimHolderSubject, claimGeneration, leaseExpiresAtUnix) from the local claim store, exactly like the GUI HTTP board (HDB-378); history rows carry none.\n\nOptions:\n  --status-id <status>  Only this column; omit for every column in manual order\n  --limit <n>           Page size, 1 to 100 (default 20)\n  --after <cursor>      Opaque cursor from a previous page of the same query\n  --plain               Plain text output (default)\n  --json                Machine-readable page document\n  -h, --help            Display this help\n";
const TASK_HISTORY_TASKS_HELP: &str = "Usage: hodei-boards task history-tasks [--scope all|completed|archived] [--from <date>] [--until <date>] [--q <text>] [--assignee <name>] [--tag <label>] [--milestone <name>] [--unknown-date] [--tz-offset-minutes <n>] [--limit <n>] [--after <cursor>] [--plain | --json]\n\nRead one cursor page of finished work through the shared query core (HDB-362): newest event first, combined filters, unknown dates selectable and never combinable with a date range. Same sequence and nextCursor as GET /api/history/tasks for the same query and snapshot.\n\nOptions:\n  --scope <scope>              all (default), completed or archived\n  --from <date>                Inclusive bound: ISO date or instant\n  --until <date>               Date expands to the whole natural day; instant is inclusive\n  --q <text>                   Case-insensitive substring over id and title\n  --assignee <name>            Exact assignee (leading @ ignored)\n  --tag <label>                Exact label match\n  --milestone <name>           Exact milestone match\n  --unknown-date               Only rows without a lifecycle stamp\n  --tz-offset-minutes <n>      Fixed zone offset for date-only bounds, -840 to 840 (default 0)\n  --limit <n>                  Page size, 1 to 100 (default 20)\n  --after <cursor>             Opaque cursor from a previous page of the same query\n  --plain                      Plain text output (default)\n  --json                       Machine-readable page document\n  -h, --help                   Display this help\n";

/// Shared identity of the local CLI surface for cursor binding:
/// canonical root and the local principal, exactly like the local
/// HTTP route, so local cursors port between GUI, CLI and MCP.
/// The project slot is the workspace manifest key when this
/// project is listed in an enclosing workspace (the key the GUI
/// workspace mode marks), empty otherwise.
fn local_query_identity(project: &ProjectContext) -> crate::query_core::QueryIdentity {
    let root = std::fs::canonicalize(&project.root)
        .unwrap_or_else(|_| project.root.clone())
        .to_string_lossy()
        .into_owned();
    crate::query_core::QueryIdentity {
        project_id: crate::query_core::workspace_project_id_for_root(&project.root),
        root,
        source: "local".to_string(),
        principal: "local".to_string(),
    }
}

/// Renders one core page as the shared JSON page document
/// (`query_core::page_json`, the same shape MCP returns). Board
/// pages arrive claim-enriched by the caller (HDB-378); history
/// pages keep `claimSummary: null`. IDs, order and cursor match
/// the GUI. Delegating keeps a single implementation of the
/// page shape.
fn render_core_page_json(page: &crate::query_core::CorePage, project_name: &str) -> String {
    crate::query_core::page_json(page, project_name).to_string()
}

fn task_board_cards_cmd(args: &[String]) -> ExitCode {
    let mut status_id: Option<String> = None;
    let mut limit_raw: Option<String> = None;
    let mut after: Option<String> = None;
    let mut json = false;
    let mut plain = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut take_value = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            *index += 1;
            match args.get(*index) {
                Some(value) if !value.starts_with("--") => Ok(value.clone()),
                _ => Err(format!(
                    "error: option '{label}' argument missing\nRun with --help to see accepted fields and examples."
                )),
            }
        };
        match name {
            "-h" | "--help" => return print_help(TASK_BOARD_CARDS_HELP),
            "--json" => json = true,
            "--plain" => plain = true,
            "--status-id" => match take_value("--status-id <status>", &mut index) {
                Ok(value) => status_id = Some(value),
                Err(message) => return fail(&message),
            },
            "--limit" => match take_value("--limit <number>", &mut index) {
                Ok(value) => limit_raw = Some(value),
                Err(message) => return fail(&message),
            },
            "--after" => match take_value("--after <cursor>", &mut index) {
                Ok(value) => after = Some(value),
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return task_usage_error(&format!("error: unknown option '{other}'"));
            }
            other => {
                return task_usage_error(&format!(
                    "error: too many arguments for 'board-cards'. Unexpected argument: {other}."
                ));
            }
        }
        index += 1;
    }
    if json && plain {
        return fail("--json cannot be combined with --plain.");
    }
    if status_id.as_deref().is_some_and(|v| v.trim().is_empty()) {
        return fail("invalid statusId");
    }
    let limit = match crate::query_core::parse_limit_value(limit_raw.as_deref()) {
        Ok(value) => value,
        Err(error) => return fail(error.message()),
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let configured = crate::query_core::configured_statuses(&project.config);
    let identity = local_query_identity(&project);
    let loaded = match hodei_boards_backlog::task::load_tasks_card_light(&project) {
        Ok((tasks, _)) => tasks,
        Err(error) => return fail(&error.to_string()),
    };
    let request = crate::query_core::BoardCardsRequest {
        status_id: status_id.filter(|v| !v.trim().is_empty()),
        limit,
        after,
    };
    let mut page = match crate::query_core::board_cards_page(
        loaded,
        &configured,
        &project.config,
        &identity,
        &request,
    ) {
        Ok(page) => page,
        Err(error) => return fail(error.message()),
    };
    // Live claim dimension (HDB-378): the same enrichment the
    // local HTTP board applies, from the same file claim store.
    // Only page rows are read; task bodies are never opened here.
    crate::query_core::enrich_board_claims_file_store(&project, &mut page);
    if json {
        println!("{}", render_core_page_json(&page, &identity.root));
    } else {
        for card in &page.items {
            match &card.claim {
                Some(claim) => println!(
                    "{}\t{}\t{}\tholder={}\tgeneration={}\tleaseExpiresAtUnix={}",
                    card.task.id,
                    card.task.title,
                    claim.claim_state,
                    claim.holder_subject.as_deref().unwrap_or("-"),
                    claim
                        .generation
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    claim
                        .lease_expires_at_unix
                        .map(|value| value.to_string())
                        .unwrap_or_else(|| "-".to_string())
                ),
                None => println!("{}\t{}", card.task.id, card.task.title),
            }
        }
    }
    ExitCode::SUCCESS
}

fn task_history_tasks_cmd(args: &[String]) -> ExitCode {
    let mut scope_raw: Option<String> = None;
    let mut from: Option<String> = None;
    let mut until: Option<String> = None;
    let mut q: Option<String> = None;
    let mut assignee: Option<String> = None;
    let mut tag: Option<String> = None;
    let mut milestone: Option<String> = None;
    let mut unknown_date = false;
    let mut tz_raw: Option<String> = None;
    let mut limit_raw: Option<String> = None;
    let mut after: Option<String> = None;
    let mut json = false;
    let mut plain = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut take_value = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            *index += 1;
            match args.get(*index) {
                Some(value) if !value.starts_with("--") => Ok(value.clone()),
                _ => Err(format!(
                    "error: option '{label}' argument missing\nRun with --help to see accepted fields and examples."
                )),
            }
        };
        match name {
            "-h" | "--help" => return print_help(TASK_HISTORY_TASKS_HELP),
            "--json" => json = true,
            "--plain" => plain = true,
            "--unknown-date" => unknown_date = true,
            "--scope" => match take_value("--scope <scope>", &mut index) {
                Ok(value) => scope_raw = Some(value),
                Err(message) => return fail(&message),
            },
            "--from" => match take_value("--from <date>", &mut index) {
                Ok(value) => from = Some(value),
                Err(message) => return fail(&message),
            },
            "--until" => match take_value("--until <date>", &mut index) {
                Ok(value) => until = Some(value),
                Err(message) => return fail(&message),
            },
            "--q" => match take_value("--q <text>", &mut index) {
                Ok(value) => q = Some(value),
                Err(message) => return fail(&message),
            },
            "--assignee" => match take_value("--assignee <name>", &mut index) {
                Ok(value) => assignee = Some(value),
                Err(message) => return fail(&message),
            },
            "--tag" => match take_value("--tag <label>", &mut index) {
                Ok(value) => tag = Some(value),
                Err(message) => return fail(&message),
            },
            "--milestone" => match take_value("--milestone <name>", &mut index) {
                Ok(value) => milestone = Some(value),
                Err(message) => return fail(&message),
            },
            "--tz-offset-minutes" => match take_value("--tz-offset-minutes <n>", &mut index) {
                Ok(value) => tz_raw = Some(value),
                Err(message) => return fail(&message),
            },
            "--limit" => match take_value("--limit <number>", &mut index) {
                Ok(value) => limit_raw = Some(value),
                Err(message) => return fail(&message),
            },
            "--after" => match take_value("--after <cursor>", &mut index) {
                Ok(value) => after = Some(value),
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return task_usage_error(&format!("error: unknown option '{other}'"));
            }
            other => {
                return task_usage_error(&format!(
                    "error: too many arguments for 'history-tasks'. Unexpected argument: {other}."
                ));
            }
        }
        index += 1;
    }
    if json && plain {
        return fail("--json cannot be combined with --plain.");
    }
    let scope = match crate::query_core::parse_history_scope(scope_raw.as_deref()) {
        Ok(value) => value,
        Err(error) => return fail(error.message()),
    };
    let tz_offset_minutes = match crate::query_core::parse_tz_offset_minutes(tz_raw.as_deref()) {
        Ok(value) => value,
        Err(error) => return fail(error.message()),
    };
    let limit = match crate::query_core::parse_limit_value(limit_raw.as_deref()) {
        Ok(value) => value,
        Err(error) => return fail(error.message()),
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let configured = crate::query_core::configured_statuses(&project.config);
    let identity = local_query_identity(&project);
    let mut active_visible: Vec<Task> = Vec::new();
    if matches!(
        scope,
        crate::query_core::HistoryScope::Completed | crate::query_core::HistoryScope::All
    ) {
        match hodei_boards_backlog::task::load_tasks_card_light(&project) {
            Ok((tasks, _)) => active_visible = tasks,
            Err(error) => return fail(&error.to_string()),
        }
    }
    let mut archived_visible: Vec<Task> = Vec::new();
    if matches!(
        scope,
        crate::query_core::HistoryScope::Archived | crate::query_core::HistoryScope::All
    ) {
        match hodei_boards_backlog::task::load_archived_tasks_card_light(&project) {
            Ok((tasks, _)) => archived_visible = tasks,
            Err(error) => return fail(&error.to_string()),
        }
    }
    let request = crate::query_core::HistoryTasksRequest {
        scope,
        from: from.filter(|v| !v.trim().is_empty()),
        until: until.filter(|v| !v.trim().is_empty()),
        q: q.filter(|v| !v.trim().is_empty()),
        assignee: assignee.filter(|v| !v.trim().is_empty()),
        tag: tag.filter(|v| !v.trim().is_empty()),
        milestone: milestone.filter(|v| !v.trim().is_empty()),
        unknown_date,
        tz_offset_minutes,
        limit,
        after,
    };
    let page = match crate::query_core::history_tasks_page(
        active_visible,
        archived_visible,
        &configured,
        &project.config,
        &identity,
        &request,
    ) {
        Ok(page) => page,
        Err(error) => return fail(error.message()),
    };
    if json {
        println!("{}", render_core_page_json(&page, &identity.root));
    } else {
        for card in &page.items {
            println!("{}\t{}", card.task.id, card.task.title);
        }
    }
    ExitCode::SUCCESS
}

fn task_list_select(options: &ListOptions) -> Result<TaskListSelection, ExitCode> {
    let perf_start = Instant::now();
    let perf_load_before = perf_load_split_ms();
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return Err(code),
    };
    let all_tasks = match load_all_tasks(&project) {
        Ok(tasks) => tasks,
        Err(error) => return Err(fail(&error.to_string())),
    };
    perf_phase("task_list.load", perf_start, perf_load_before);
    let active_tasks: Vec<Task> = all_tasks
        .iter()
        .filter(|task| !task.archived)
        .cloned()
        .collect();
    let config = &project.config;
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let mut resolved_parent: Option<(String, String)> = None;
    if let Some(parent) = &options.parent {
        let raw = parent.trim();
        if raw.is_empty() {
            return Err(fail(
                "Cannot use an empty value with --parent. Omit the flag to list every task.",
            ));
        }
        let display = canonical_task_id(raw, &prefix);
        match resolve_task_strict(&all_tasks, raw, &prefix) {
            TaskResolution::Found(task) => {
                resolved_parent = Some((display, task.id.clone()));
            }
            TaskResolution::Ambiguous(candidates) => {
                let error = MutationError::Ambiguous {
                    id: display,
                    candidates: candidates
                        .iter()
                        .filter_map(|task| task.file_path.as_ref())
                        .map(|path| path.display().to_string())
                        .collect(),
                };
                return Err(fail(&error.to_string()));
            }
            TaskResolution::Invalid | TaskResolution::NotFound => {
                return Err(fail(&format!(
                    "Parent task {display} not found. {LOCAL_TASK_LOOKUP_HINT}"
                )));
            }
        }
    }
    let resolved_statuses = parse_status_filter(&options.status);
    let parsed_excluded_statuses = split_values(&options.exclude_status.join(","));
    let canonical_excluded = if parsed_excluded_statuses.is_empty() {
        Vec::new()
    } else {
        match canonical_status_values(config, &parsed_excluded_statuses, "exclude-status") {
            Ok(values) => values,
            Err(message) => return Err(fail(&message)),
        }
    };
    let canonical_priority = match canonical_priority_value(config, options.priority.as_deref()) {
        Ok(value) => value,
        Err(message) => return Err(fail(&message)),
    };
    let canonical_task_types = if options.task_type.is_empty() {
        Vec::new()
    } else {
        match canonical_task_type_values(config, &options.task_type, "type") {
            Ok(values) => values,
            Err(message) => return Err(fail(&message)),
        }
    };
    let canonical_projects = if options.project.is_empty() {
        Vec::new()
    } else {
        match canonical_project_values(config, &options.project, &project.config_path) {
            Ok(values) => values,
            Err(message) => return Err(fail(&message)),
        }
    };
    // The shared filters run through the domain matcher of the backlog crate,
    // so task list and search apply the same predicates.
    let filters = TaskFilterOptions {
        status: resolved_statuses,
        exclude_status: canonical_excluded,
        task_type: canonical_task_types,
        project: canonical_projects,
        priority: canonical_priority.into_iter().collect(),
        assignee: options.assignee.iter().cloned().collect(),
        unassigned: options.unassigned,
        labels: options.labels.clone(),
        label_match: LabelMatchMode::All,
        needs_feedback: options.needs_feedback,
        ..TaskFilterOptions::default()
    };
    let mut filtered: Vec<Task> = active_tasks
        .into_iter()
        .filter(|task| matches_task_filters(task, &filters))
        .collect();
    if let Some(milestone) = &options.milestone {
        let active_milestones = list_active_milestones(&project);
        let archived_milestones = list_archived_milestones(&project);
        let mut all_milestones = active_milestones;
        all_milestones.extend(archived_milestones);
        let resolver = MilestoneFilterResolver::new(&all_milestones);
        let corpus_values: Vec<String> = filtered
            .iter()
            .filter_map(|task| task.milestone.clone())
            .collect();
        let matcher = MilestoneFilterMatcher::new(milestone, &corpus_values, &resolver);
        filtered.retain(|task| matcher.matches(task.milestone.as_deref().unwrap_or(""), &resolver));
    }
    if let Some((_, parent_id)) = &resolved_parent {
        filtered.retain(|task| {
            task.parent_task_id.as_ref().is_some_and(|existing| {
                hodei_boards_backlog::task_ids_equal(parent_id, existing, &prefix)
            })
        });
    }
    if let Some(search) = &options.search {
        let query = search.trim();
        if !query.is_empty() {
            let matched: Vec<String> =
                search_tasks(&filtered, query, &TaskFilterOptions::default())
                    .iter()
                    .map(|task| task.id.clone())
                    .collect();
            filtered.retain(|task| matched.contains(&task.id));
        }
    }
    if options.ready {
        let readiness_index = ReadinessIndex::new(&all_tasks, config);
        filtered.retain(|task| readiness_index.readiness(task, config).is_ready);
    }
    let sorted = sort_for_list(&filtered, options.sort.as_deref(), config);
    let mut narrowed = sorted;
    if let Some(limit) = options.limit {
        narrowed.truncate(limit);
    }
    let total = narrowed.len();
    let skip_count = options.skip.unwrap_or(0);
    let end = match options.max_count {
        Some(limit) => total.min(skip_count.saturating_add(limit)),
        None => total,
    };
    let windowed: Vec<Task> = narrowed
        .into_iter()
        .enumerate()
        .filter(|(position, _)| *position >= skip_count && *position < end)
        .map(|(_, task)| task)
        .collect();
    let cut = windowed.len() < total;
    let next_skip = if end < total { Some(end) } else { None };
    perf_phase("task_list.select_total", perf_start, perf_load_before);
    Ok(TaskListSelection {
        windowed,
        total,
        next_skip,
        cut,
        skip_count,
        all_tasks,
        resolved_parent,
        config: project.config.clone(),
    })
}

/// Renders the JSON document of one task list snapshot.
fn task_list_json_snapshot(options: &ListOptions) -> Result<String, ExitCode> {
    let selection = task_list_select(options)?;
    let TaskListSelection {
        windowed,
        total,
        next_skip,
        cut,
        all_tasks,
        config,
        ..
    } = selection;
    let page = if cut { Some((total, next_skip)) } else { None };
    Ok(render_task_list_json(&windowed, &all_tasks, &config, page))
}

/// Paths whose changes require a new task list snapshot.
fn task_list_watch_inputs(project: &ProjectContext) -> Vec<PathBuf> {
    vec![
        project.backlog_path.join("tasks"),
        project.backlog_path.join("drafts"),
        project.backlog_path.join("archive/tasks"),
        project.backlog_path.join("archive/drafts"),
        project.backlog_path.join("milestones"),
        project.backlog_path.join("archive/milestones"),
        project.config_path.clone(),
    ]
}

/// Keeps emitting changed task list documents until the watch ends.
fn run_task_list_watch(options: &ListOptions) -> ExitCode {
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let inputs = task_list_watch_inputs(&project);
    let mut driver = WatchDriver::new();
    let mut read = || -> Result<Option<String>, WatchError> {
        match task_list_json_snapshot(options) {
            Ok(document) => Ok(Some(document)),
            Err(_) => Err(WatchError::Read(
                "the task list could not be read".to_string(),
            )),
        }
    };
    match driver.run(&mut read, &inputs) {
        Ok(outcome) => ExitCode::from(outcome.exit_code()),
        Err(WatchError::Read(_)) => ExitCode::from(1),
        Err(error) => fail(&error.to_string()),
    }
}

const WATCH_HELP: &str = "Usage: hodei-boards watch --actor <name> --json [--cursor <n>] [--follow]\n\nEmit the wake feed (HDB-369 / R12-WAKE) as NDJSON: one typed JSON\nwake event per line with sequence (cursor), operationId, kind,\ntaskId, reason and suggestionDoesNotReserve (always true:\nreceiving a wake never reserves the task). Kinds:\ndependency-resolved, question-pending, review-pending and\nreservation-changed. The feed is filtered by actor identity\nbefore delivery: in the local profile an actor sees only tasks\nassigned to them or reserved by them. Works without the daemon\nand never writes tasks, drafts or claims; only the feed state\nunder <backlog>/.work/wake-feed.json is persisted, so a later\nrun resumes by cursor without duplicating events.\n\nOptions:\n  --actor <name>    Declaring actor receiving the feed (required)\n  --json            NDJSON output (required)\n  --cursor <n>      Resume after this last consumed sequence (default 0)\n  --follow          Keep emitting new wakes as the corpus changes\n  -h, --help        Display this help\n\nWithout --follow the command prints the wakes after the cursor\nonce and exits (nothing when up to date). With --follow it keeps\nprinting each new wake until interrupted or the pipe closes. A\nlagging cursor prints one coverage-gap document\n({\"kind\":\"coverage-gap\",\"expectedNext\":N,\"earliestAvailable\":M,\n\"coverageComplete\":false}) instead of payload. Exit 1 on a\nmissing actor, missing --json, an invalid cursor, an unreadable\ncorpus or an unwritable feed state.\n";

/// Renders one wake poll as NDJSON lines plus the cursor the
/// consumer resumes from next: the latest retained sequence,
/// except after a coverage gap, where resuming at the retained
/// window start re-offers what is still available.
fn wake_poll_lines(poll: &WakePoll, latest_sequence: u64, cursor: u64) -> (String, u64) {
    match poll {
        WakePoll::Ready(events) => {
            let mut text = String::new();
            for event in events {
                text.push_str(&event.to_json().to_string());
                text.push('\n');
            }
            (text, latest_sequence.max(cursor))
        }
        WakePoll::UpToDate { .. } => (String::new(), latest_sequence.max(cursor)),
        WakePoll::Gap {
            expected_next,
            earliest_available,
        } => (
            format!(
                "{}\n",
                serde_json::json!({
                    "kind": "coverage-gap",
                    "expectedNext": expected_next,
                    "earliestAvailable": earliest_available,
                    "coverageComplete": false,
                })
            ),
            earliest_available.saturating_sub(1),
        ),
        WakePoll::Revoked { actor } => (
            format!(
                "{}\n",
                serde_json::json!({"kind": "access-revoked", "actor": actor})
            ),
            cursor,
        ),
    }
}

/// Runs the wake feed over the local project (HDB-369): one
/// fetch after `--cursor`, or a following NDJSON stream driven
/// by the same snapshot driver as `task list --watch`.
fn run_watch(args: &[String]) -> ExitCode {
    let mut actor: Option<String> = None;
    let mut json = false;
    let mut follow = false;
    let mut cursor: u64 = 0;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "-h" | "--help" => return print_help(WATCH_HELP),
            "--actor" => {
                index += 1;
                match args.get(index) {
                    Some(value) => actor = Some(value.clone()),
                    None => {
                        return fail("error: option '--actor' argument missing\nRun with --help to see accepted fields and examples.")
                    }
                }
            }
            "--json" => json = true,
            "--follow" => follow = true,
            "--cursor" => {
                index += 1;
                match args.get(index).and_then(|value| value.parse::<u64>().ok()) {
                    Some(value) => cursor = value,
                    None => {
                        return fail("error: option '--cursor' requires a non-negative integer\nRun with --help to see accepted fields and examples.")
                    }
                }
            }
            other => {
                return fail(&format!(
                    "error: unknown option '{other}'\nRun with --help to see accepted fields and examples."
                ))
            }
        }
        index += 1;
    }
    let Some(actor) = actor else {
        return fail(
            "error: watch requires --actor <name>. Try 'hodei-boards watch --help' for options.",
        );
    };
    if !json {
        return fail("error: watch requires --json (the wake feed is NDJSON). Try 'hodei-boards watch --help' for options.");
    }
    if actor.is_empty()
        || actor.len() > crate::watch::MAX_WAKE_ACTOR_LEN
        || actor.chars().any(char::is_control)
    {
        return fail("error: invalid --actor identity for the wake feed.");
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    if !follow {
        return match crate::watch::poll_project(&project, &actor, cursor) {
            Ok(outcome) => {
                let (text, _) = wake_poll_lines(&outcome.poll, outcome.latest_sequence, cursor);
                print!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => fail(&format!("error: {error}")),
        };
    }
    let mut inputs = task_list_watch_inputs(&project);
    inputs.push(project.backlog_path.join(".locks"));
    let state = std::cell::Cell::new(cursor);
    let mut driver = WatchDriver::new();
    let mut read = || -> Result<Option<String>, WatchError> {
        match crate::watch::poll_project(&project, &actor, state.get()) {
            Ok(outcome) => {
                let (text, next) =
                    wake_poll_lines(&outcome.poll, outcome.latest_sequence, state.get());
                state.set(next);
                Ok(Some(text))
            }
            Err(error) => Err(WatchError::Read(error.to_string())),
        }
    };
    match driver.run(&mut read, &inputs) {
        Ok(outcome) => ExitCode::from(outcome.exit_code()),
        Err(WatchError::Read(_)) => ExitCode::from(1),
        Err(error) => fail(&error.to_string()),
    }
}

const BRANCH_HELP: &str = "Usage: hodei-boards branch list [options]\n\nList the branches that carry backlog content and the tasks each of them holds.\n\nOptions:\n  --json                       Versioned JSON output (schemaVersion 1)\n  -h, --help                   Display this help\n\nRead-only: this command never writes task files. Sources other than the working copy are readonly.\n";

/// Runs the read-only branch view.
fn run_branch(args: &[String]) -> ExitCode {
    let mut json = false;
    let mut listed = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return print_help(BRANCH_HELP),
            "--json" => json = true,
            "list" => listed = true,
            other => return fail(&format!("error: unknown argument '{other}'")),
        }
    }
    if !listed {
        return fail("error: missing required argument 'list'");
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let document = match branch_view_document(&project) {
        Ok(document) => document,
        Err(message) => return fail(&message),
    };
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&document).unwrap_or_else(|_| "{}".to_string())
        );
    } else {
        for source in &document["sources"].as_array().cloned().unwrap_or_default() {
            let name = source["name"].as_str().unwrap_or_default();
            let kind = source["kind"].as_str().unwrap_or_default();
            let readonly = source["readonly"].as_bool().unwrap_or_default();
            println!(
                "{} {}{}",
                kind,
                name,
                if readonly { " (readonly)" } else { "" }
            );
        }
        for task in &document["tasks"].as_array().cloned().unwrap_or_default() {
            let id = task["id"].as_str().unwrap_or_default();
            let title = task["title"].as_str().unwrap_or_default();
            let source = task["source"].as_str().unwrap_or_default();
            let kind = task["type"].as_str().unwrap_or_default();
            println!("{id} - {title} [{kind} from {source}]");
        }
    }
    ExitCode::SUCCESS
}

/// Builds the JSON view of the branches that carry backlog content.
fn branch_view_document(project: &ProjectContext) -> Result<serde_json::Value, String> {
    use hodei_boards_backlog::branch_view::{
        build_branch_index, merge_working_copy, relative_backlog_dir, repository_root,
        BranchReadOptions, BranchSource, BranchSourceKind, BranchTask, BranchTaskKind,
    };
    let config = &project.config;
    let task_prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let options = BranchReadOptions {
        active_branch_days: config
            .active_branch_days
            .unwrap_or(hodei_boards_backlog::ConfigNumber::Int(30)),
        include_remote: config.remote_operations != Some(false),
        filesystem_only: config.filesystem_only == Some(true),
        check_active_branches: config.check_active_branches != Some(false),
        task_prefix: task_prefix.clone(),
    };
    let index_root = repository_root(&project.root).unwrap_or_else(|| project.root.clone());
    let backlog_dir = relative_backlog_dir(&index_root, &project.backlog_path);
    let mut index = build_branch_index(&index_root, &backlog_dir, &options, &config.statuses);
    let tasks = load_all_tasks(project).map_err(|error| error.to_string())?;
    let working_tasks: Vec<BranchTask> = tasks
        .iter()
        .map(|task| {
            let kind = if task.archived {
                BranchTaskKind::Archived
            } else {
                BranchTaskKind::Task
            };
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
            BranchTask {
                id: task.id.clone(),
                title: task.title.clone(),
                status: task.status.clone(),
                kind,
                path,
                source: BranchSource {
                    kind: BranchSourceKind::WorkingCopy,
                    name: "working-copy".to_string(),
                    commit: String::new(),
                    committed_at: 0,
                },
                last_modified,
                created_date: task.created_date.clone(),
            }
        })
        .collect();
    merge_working_copy(&mut index, "", working_tasks, &config.statuses);
    let sources: Vec<serde_json::Value> = index
        .sources
        .iter()
        .map(|source| {
            serde_json::json!({
                "kind": source.kind.as_str(),
                "name": source.name,
                "commit": source.commit,
                "committedAt": source.committed_at,
                "readonly": source.is_readonly(),
            })
        })
        .collect();
    let tasks: Vec<serde_json::Value> = index
        .tasks
        .iter()
        .map(|task| {
            serde_json::json!({
                "id": task.id,
                "title": task.title,
                "status": task.status,
                "type": task.kind.as_str(),
                "path": task.path,
                "source": task.source.name,
                "sourceKind": task.source.kind.as_str(),
                "readonly": task.source.is_readonly(),
            })
        })
        .collect();
    Ok(serde_json::json!({
        "schemaVersion": 1,
        "kind": "branch-view",
        "revision": index.revision,
        "sources": sources,
        "tasks": tasks,
    }))
}

fn task_view(args: &[String]) -> ExitCode {
    let perf_start = Instant::now();
    let perf_load_before = perf_load_split_ms();
    let mut plain = false;
    let mut json = false;
    let mut positionals: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return print_help(TASK_VIEW_HELP),
            "--plain" => plain = true,
            "--json" => json = true,
            other if other.starts_with('-') => {
                return task_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
    }
    if positionals.is_empty() {
        return task_usage_error("error: missing required argument 'taskId'");
    }
    if positionals.len() > 1 {
        return task_usage_error(&format!(
            "error: too many arguments for 'view'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    if json && plain {
        return fail("--json cannot be combined with --plain.");
    }
    let id = positionals.remove(0);
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    // View renders other tasks only through their identity, title, status,
    // dependencies and parent links, so load them stripped and re-parse
    // the viewed task in full below.
    let all_tasks = match load_all_tasks_light(&project) {
        Ok(tasks) => tasks,
        Err(error) => return fail(&error.to_string()),
    };
    perf_phase("task_view.load", perf_start, perf_load_before);
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let mut task = match resolve_task_strict(&all_tasks, &id, &prefix) {
        TaskResolution::Found(task) => task.clone(),
        TaskResolution::Ambiguous(candidates) => {
            let error = MutationError::Ambiguous {
                id: canonical_task_id(&id, &prefix),
                candidates: candidates
                    .iter()
                    .filter_map(|task| task.file_path.as_ref())
                    .map(|path| path.display().to_string())
                    .collect(),
            };
            return fail(&error.to_string());
        }
        TaskResolution::Invalid | TaskResolution::NotFound => {
            match resolve_task_for_view(&project, &all_tasks, &id) {
                Err(error) => return fail(&error.to_string()),
                Ok(Some(found)) => found,
                Ok(None) => {
                    return fail(&format!(
                        "Task {id} not found. Task lookups read only the local working copy; use 'backlog browser' to see tasks from other branches."
                    ));
                }
            }
        }
    };
    // Re-parse the viewed task in full (the light load stripped it). If the
    // file changed underneath and no longer parses, keep the light record
    // rather than failing a view that just resolved.
    if let Some(path) = task.file_path.clone() {
        if let Ok(Some(full)) = parse_task_file(&path) {
            task = Task {
                archived: task.archived,
                ..full
            };
        }
    }
    let decision_store = DecisionStore::from_project(&project);
    let mut decisions = decision_store.list_decisions().unwrap_or_default();
    if let Ok(mut archived) = decision_store.list_archived_decisions() {
        decisions.append(&mut archived);
    }
    task.question_decision_links
        .extend(validated_question_decision_links(
            &task.id,
            &task.questions,
            &decisions,
        ));
    if !json && !plain && crate::tui::interactive_terminal() {
        return match crate::tui::run_detail(project, task.id.clone()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(message) => fail(&format!("error: {message}")),
        };
    }
    if json {
        let render_start = Instant::now();
        let rendered = render_task_view_json(&task, &all_tasks, &project.config, &project.root);
        perf_phase("task_view.render_json", render_start, perf_load_split_ms());
        print!("{rendered}");
    } else {
        let render_start = Instant::now();
        let rendered =
            render_task_view_plain(&task, &all_tasks, &project.config, &project.root, true);
        perf_phase("task_view.render_plain", render_start, perf_load_split_ms());
        println!("{rendered}");
    }
    // Short-lived CLI process: the OS reclaims the whole task graph at
    // exit, so skip freeing hundreds of thousands of small allocations on
    // the way out. Output above is already flushed by line-buffered stdout
    // (both renders end with a newline).
    std::mem::forget(task);
    std::mem::forget(all_tasks);
    ExitCode::SUCCESS
}

const TASK_EXPLAIN_HELP: &str = "Usage: hodei-boards task explain <id> [options]\n\nExplain eligibility deterministically: status, dependencies, authorization,\nconfirmed claim, freshness and resume condition. Baseline readiness (isReady)\nonly means dependencies resolved; it never means free. A graph suggestion\nnever reserves or authorizes. This is the same explanation the MCP and API\nsurfaces return.\n\nOptions:\n  --actor <name>  Asking local actor (matched against the claim holder)\n  --plain         Plain text output (default)\n  --json          Versioned JSON output\n  -h, --help      Display this help\n\nExit 1 when the task does not exist or the claim record cannot be read.\n";

const TASK_CLAIM_HELP: &str = "Usage: hodei-boards task claim <id> --actor <name> [options]\n       hodei-boards task renew <id> --actor <name> --generation <n> [options]\n       hodei-boards task release <id> --actor <name> --generation <n> [options]\n\nReserve a task with a native claim under the compatible file provider\n(holder, generation, lease, scope). Competing actors never hold valid\nproperty at the same time, and an old generation never confirms after\nsuccession. The assignee, an execution session and claim references do\nnot substitute for --actor, and a claim grants no read/write permission\nby itself. Verified delegation is not offered by this provider.\n\nOptions:\n  --actor <name>      Declared local actor holding the claim (required)\n  --generation <n>    Claim generation (required for renew/release)\n  --ttl <seconds>     Lease time-to-live (default 3600; claim/renew only)\n  --plain             Plain text output (default)\n  --json              Versioned JSON output\n  -h, --help          Display this help\n\nExit 1 on contention, quarantine, stale generation, expiry or lookup\nfailures. No task file is mutated by these commands.\n";

struct TaskClaimArgs {
    id: String,
    actor: Option<String>,
    generation: Option<u64>,
    ttl_secs: i64,
    plain: bool,
    json: bool,
}

fn parse_task_claim_args(
    args: &[String],
    help: &str,
    needs_generation: bool,
) -> Result<TaskClaimArgs, ExitCode> {
    let mut parsed = TaskClaimArgs {
        id: String::new(),
        actor: None,
        generation: None,
        ttl_secs: crate::task_claims::DEFAULT_CLAIM_TTL_SECS,
        plain: false,
        json: false,
    };
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "-h" | "--help" => return Err(print_help(help)),
            "--plain" => parsed.plain = true,
            "--json" => parsed.json = true,
            "--actor" => parsed.actor = Some(next_value(args, &mut index, "--actor")?),
            "--generation" => {
                let value = next_value(args, &mut index, "--generation")?;
                parsed.generation = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| fail("--generation must be a non-negative integer"))?,
                );
            }
            "--ttl" => {
                let value = next_value(args, &mut index, "--ttl")?;
                parsed.ttl_secs = value
                    .parse::<i64>()
                    .map_err(|_| fail("--ttl must be a positive integer (seconds)"))?;
            }
            other if other.starts_with('-') => {
                return Err(task_usage_error(&format!(
                    "error: unknown option '{other}'"
                )));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.is_empty() {
        return Err(task_usage_error(
            "error: missing required argument 'taskId'",
        ));
    }
    if positionals.len() > 1 {
        return Err(task_usage_error(&format!(
            "error: too many arguments. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        )));
    }
    if parsed.json && parsed.plain {
        return Err(fail("--json cannot be combined with --plain."));
    }
    if needs_generation && parsed.generation.is_none() {
        return Err(fail(
            "error: --generation is required; renew/release must present the held generation",
        ));
    }
    parsed.id = positionals.remove(0);
    Ok(parsed)
}

fn resolve_task_for_claim(project: &ProjectContext, id: &str) -> Result<Task, ExitCode> {
    let all_tasks = load_all_tasks(project).map_err(|error| fail(&error.to_string()))?;
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    match resolve_task_strict(&all_tasks, id, &prefix) {
        TaskResolution::Found(task) => Ok(task.clone()),
        _ => Err(fail(&format!(
            "Task {id} not found. Task lookups read only the local working copy."
        ))),
    }
}

fn task_explain(args: &[String]) -> ExitCode {
    let parsed = match parse_task_claim_args(args, TASK_EXPLAIN_HELP, false) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let all_tasks = match load_all_tasks(&project) {
        Ok(tasks) => tasks,
        Err(error) => return fail(&error.to_string()),
    };
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let task = match resolve_task_strict(&all_tasks, &parsed.id, &prefix) {
        TaskResolution::Found(task) => task.clone(),
        _ => {
            return fail(&format!(
                "Task {} not found. Task lookups read only the local working copy.",
                parsed.id
            ))
        }
    };
    let report = match crate::task_claims::explain_task(
        &project,
        &task,
        &all_tasks,
        parsed.actor.as_deref(),
        crate::task_claims::claim_now(),
    ) {
        Ok(report) => report,
        Err(error) => return fail(&error.to_string()),
    };
    if parsed.json {
        let value = hodei_boards_backlog::claims::eligibility_json(&report);
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
        );
    } else {
        print!(
            "{}",
            hodei_boards_backlog::claims::render_eligibility_plain(&report)
        );
    }
    ExitCode::SUCCESS
}

const TASK_SEMANTIC_EXPLAIN_HELP: &str = "Usage: hodei-boards task semantic-explain <id> [options]\n\nExplain, under an observable bounded budget, why work cannot continue\n(eligibility) and what evidence is missing or stopped applying per\ncriterion. Every cause carries a concrete reference and, when\ndeterminable, a concrete next check. Partial or unknown sections\nare explicit; querying never writes tasks, claims or evidence and\nnever launches executions. This is the same DTO the MCP and API\nsurfaces return.\n\nOptions:\n  --actor <name>      Asking local actor (matched against the claim holder)\n  --max-depth <n>     Dependency-walk depth budget (default 2, cap 5)\n  --max-nodes <n>     Visited task-node budget (default 50, cap 200)\n  --max-time-ms <n>   Walk time budget in milliseconds (default 1000, cap 5000)\n  --page-size <n>     Criteria page size (default 20, cap 50)\n  --page-offset <n>   Criteria page offset (default 0)\n  --plain             Plain text output (default)\n  --json              Versioned JSON output\n  -h, --help          Display this help\n\nExit 1 when the task does not exist.\n";

fn task_semantic_explain(args: &[String]) -> ExitCode {
    let mut id: Option<String> = None;
    let mut actor: Option<String> = None;
    let mut plain = false;
    let mut json = false;
    let mut budget_values: [Option<i64>; 5] = [None; 5];
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "-h" | "--help" => return print_help(TASK_SEMANTIC_EXPLAIN_HELP),
            "--plain" => plain = true,
            "--json" => json = true,
            "--actor" => match next_value(args, &mut index, "--actor") {
                Ok(value) => actor = Some(value),
                Err(code) => return code,
            },
            flag @ ("--max-depth" | "--max-nodes" | "--max-time-ms" | "--page-size"
            | "--page-offset") => {
                let value = match next_value(args, &mut index, flag) {
                    Ok(value) => value,
                    Err(code) => return code,
                };
                let parsed: i64 = match value.parse() {
                    Ok(parsed) if parsed >= 0 => parsed,
                    _ => return fail(&format!("{flag} must be a non-negative integer")),
                };
                let slot = match flag {
                    "--max-depth" => 0,
                    "--max-nodes" => 1,
                    "--max-time-ms" => 2,
                    "--page-size" => 3,
                    _ => 4,
                };
                budget_values[slot] = Some(parsed);
            }
            other if other.starts_with('-') => {
                return task_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => {
                if id.is_some() {
                    return task_usage_error("error: too many arguments. Expected 1 argument");
                }
                id = Some(positional.to_string());
            }
        }
        index += 1;
    }
    if json && plain {
        return fail("--json cannot be combined with --plain.");
    }
    let Some(id) = id else {
        return task_usage_error("error: missing required argument 'taskId'");
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let all_tasks = match load_all_tasks(&project) {
        Ok(tasks) => tasks,
        Err(error) => return fail(&error.to_string()),
    };
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let task = match resolve_task_strict(&all_tasks, &id, &prefix) {
        TaskResolution::Found(task) => task.clone(),
        _ => {
            return fail(&format!(
                "Task {id} not found. Task lookups read only the local working copy."
            ))
        }
    };
    let budget = crate::semantic_query::SemanticBudgetRequest::from_i64s(
        budget_values[0],
        budget_values[1],
        budget_values[2],
        budget_values[3],
        budget_values[4],
    );
    let explanation = crate::semantic_query::explain_task_semantic(
        &project,
        &task,
        &all_tasks,
        actor.as_deref(),
        budget,
    );
    if json {
        let value = serde_json::to_value(&explanation).unwrap_or(serde_json::Value::Null);
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
        );
    } else {
        print!(
            "{}",
            crate::semantic_query::render_semantic_plain(&explanation)
        );
    }
    ExitCode::SUCCESS
}

fn task_claim_cmd(args: &[String], operation: &str) -> ExitCode {
    let needs_generation = operation != "claim";
    let parsed = match parse_task_claim_args(args, TASK_CLAIM_HELP, needs_generation) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let Some(actor) = parsed
        .actor
        .as_deref()
        .filter(|actor| !actor.trim().is_empty())
    else {
        return fail(
            "error: --actor is required; assignee, session and claim references do not substitute the acting principal",
        );
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let now = crate::task_claims::claim_now();
    let result = match operation {
        "claim" => {
            let task = match resolve_task_for_claim(&project, &parsed.id) {
                Ok(task) => task,
                Err(code) => return code,
            };
            crate::task_claims::claim_task(&project, &task, actor, parsed.ttl_secs, now)
        }
        _ => {
            // Renew/release present the held generation as a typed
            // reservation bound to this project and the canonical
            // corpus task (HDB-122), never as loose id/actor/number
            // parts a caller could recombine across sources.
            let task = match resolve_task_for_claim(&project, &parsed.id) {
                Ok(task) => task,
                Err(code) => return code,
            };
            let generation = match crate::task_claims::ClaimGeneration::new(
                parsed.generation.expect("required generation"),
            ) {
                Some(generation) => generation,
                None => {
                    return fail(
                        "error: --generation must be a held generation (a positive integer)",
                    )
                }
            };
            let reservation =
                match crate::task_claims::present_reservation(&project, &task, actor, generation) {
                    Ok(reservation) => reservation,
                    Err(error) => return fail(&error.to_string()),
                };
            if operation == "renew" {
                crate::task_claims::renew_task(&project, &reservation, parsed.ttl_secs, now)
            } else {
                crate::task_claims::release_task(&project, &reservation)
            }
        }
    };
    let record = match result {
        Ok(record) => record,
        Err(error) => return fail(&error.to_string()),
    };
    let claim_scope_visibility =
        hodei_boards_backlog::claims::claim_scope_visibility_for_project(&project);
    if parsed.json {
        let value =
            hodei_boards_backlog::claims::claim_record_json(&record, claim_scope_visibility);
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
        );
    } else {
        let verb = match operation {
            "claim" => "Claimed",
            "renew" => "Renewed",
            _ => "Released",
        };
        println!(
            "{verb} {} generation {} holder {} provider {} claim-scope {} lease expires at {}",
            record.scope,
            record.generation,
            record.holder_subject.as_deref().unwrap_or("-"),
            record.provider,
            claim_scope_visibility,
            record.lease_expires_at_unix
        );
    }
    ExitCode::SUCCESS
}

const TASK_NEXT_HELP: &str = "Usage: hodei-boards task next [options]\n       hodei-boards task next --claim --actor <name> [options]\n\nChoose the next work in one coordinated operation (HDB-85 / DIST-AG1):\neligibility against the authoritative corpus and the live claim\nstore first, then configured priority, dependents impact, ordinal\nand task id as a reproducible tie-break. Baseline readiness alone\nnever delivers work, and no readiness index is consulted. Without\n--claim this only previews: it reserves nothing and writes no claim.\nWith --claim it reserves exactly one task through the native claim\nprimitives, skipping contended or quarantined candidates with their\nreasons; two racing actors receive distinct tasks or an explained\nno-work answer. After reserving, a bounded context capsule is\nbuilt; if that delivery fails the confirmed reservation stands and\nre-running the same command for the same actor recovers the same\ntask and generation instead of reserving another. When no work is\navailable the command still exits 0 and explains every task.\n\nOptions:\n  --claim           Reserve the selected task (requires --actor)\n  --actor <name>    Declared local actor (required with --claim)\n  --ttl <seconds>   Lease time-to-live with --claim (default 3600)\n  --budget <bytes>  Context capsule budget with --claim (default 16384)\n  --plain           Plain text output (default)\n  --json            Versioned JSON output\n  -h, --help        Display this help\n\nExit 1 on malformed options, a missing actor with --claim, claim\nstore failures, or a reserved task whose capsule delivery failed\n(the JSON/plain output then names the recoverable reservation).\n";

const TASK_WHY_HELP: &str = "Usage: hodei-boards task why <id> [options]\n\nExplain why one task is or is not the next eligible work (HDB-85):\nits shared eligibility report, rank among eligible tasks, the\nselected next task, and the reproducible tie-break keys (priority\nrank, dependents impact, ordinal, task id). Visible blocking\ndependencies are named; hidden or missing ones stay counted. This\ncommand reads the authoritative corpus and the live claim store\nand writes nothing.\n\nOptions:\n  --actor <name>  Asking local actor (matched against the claim holder)\n  --plain         Plain text output (default)\n  --json          Versioned JSON output\n  -h, --help      Display this help\n\nExit 1 when the task does not exist or the claim record cannot be read.\n";

fn task_next_cmd(args: &[String]) -> ExitCode {
    let mut claim = false;
    let mut actor: Option<String> = None;
    let mut ttl_secs = crate::task_claims::DEFAULT_CLAIM_TTL_SECS;
    let mut budget: u32 = hodei_boards_core::DEFAULT_BUDGET_BYTES;
    let mut plain = false;
    let mut json = false;
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "-h" | "--help" => return print_help(TASK_NEXT_HELP),
            "--plain" => plain = true,
            "--json" => json = true,
            "--claim" => claim = true,
            "--actor" => match next_value(args, &mut index, "--actor") {
                Ok(value) => actor = Some(value),
                Err(code) => return code,
            },
            "--ttl" => {
                let value = match next_value(args, &mut index, "--ttl") {
                    Ok(value) => value,
                    Err(code) => return code,
                };
                match value.parse::<i64>() {
                    Ok(parsed) if parsed > 0 => ttl_secs = parsed,
                    _ => return fail("--ttl must be a positive integer (seconds)"),
                }
            }
            "--budget" => {
                let value = match next_value(args, &mut index, "--budget") {
                    Ok(value) => value,
                    Err(code) => return code,
                };
                match value.parse::<u32>() {
                    Ok(parsed) => budget = parsed,
                    _ => return fail("--budget must be a non-negative integer (bytes)"),
                }
            }
            other if other.starts_with('-') => {
                return task_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => {
                return task_usage_error(&format!(
                    "error: unexpected argument '{positional}' for 'task next'"
                ));
            }
        }
        index += 1;
    }
    if json && plain {
        return fail("--json cannot be combined with --plain.");
    }
    if claim {
        let Some(actor_name) = actor.as_deref().filter(|name| !name.trim().is_empty()) else {
            return fail(
                "error: --actor is required with --claim; assignee, session and claim references do not substitute the acting principal",
            );
        };
        let project = match project_context() {
            Ok(project) => project,
            Err(code) => return code,
        };
        let all_tasks = match load_all_tasks(&project) {
            Ok(tasks) => tasks,
            Err(error) => return fail(&error.to_string()),
        };
        let outcome = match crate::task_claims::claim_next(
            &project,
            &all_tasks,
            actor_name,
            ttl_secs,
            crate::task_claims::claim_now(),
            budget,
        ) {
            Ok(outcome) => outcome,
            Err(error) => return fail(&error.to_string()),
        };
        let capsule_failed = matches!(
            outcome,
            crate::task_claims::NextClaimOutcome::Claimed {
                capsule: crate::task_claims::CapsuleDelivery::Failed { .. },
                ..
            }
        );
        if json {
            let value = crate::task_claims::next_claim_outcome_json(&outcome);
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
            );
        } else {
            print!("{}", crate::task_claims::render_next_claim_plain(&outcome));
        }
        if capsule_failed {
            return ExitCode::from(1);
        }
        return ExitCode::SUCCESS;
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let all_tasks = match load_all_tasks(&project) {
        Ok(tasks) => tasks,
        Err(error) => return fail(&error.to_string()),
    };
    let selection = match crate::task_claims::preview_next(
        &project,
        &all_tasks,
        actor.as_deref(),
        crate::task_claims::claim_now(),
    ) {
        Ok(selection) => selection,
        Err(error) => return fail(&error.to_string()),
    };
    if json {
        let value = crate::task_claims::next_selection_json(&selection);
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
        );
    } else {
        match &selection.selected {
            Some(candidate) => {
                println!(
                    "Next {} ({}) priority rank {} dependents {}\nTie-break: {}",
                    candidate.task_id,
                    candidate.title,
                    candidate.priority_rank,
                    candidate.dependents_count,
                    candidate.tie_break_keys().join(", ")
                );
            }
            None => {
                println!("No work available.");
                for explanation in &selection.explanations {
                    print!("{}", crate::task_claims::render_why_plain(explanation));
                    println!();
                }
            }
        }
    }
    ExitCode::SUCCESS
}

fn task_why_cmd(args: &[String]) -> ExitCode {
    let parsed = match parse_task_claim_args(args, TASK_WHY_HELP, false) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let all_tasks = match load_all_tasks(&project) {
        Ok(tasks) => tasks,
        Err(error) => return fail(&error.to_string()),
    };
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let task = match resolve_task_strict(&all_tasks, &parsed.id, &prefix) {
        TaskResolution::Found(task) => task.clone(),
        _ => {
            return fail(&format!(
                "Task {} not found. Task lookups read only the local working copy.",
                parsed.id
            ))
        }
    };
    let report = match crate::task_claims::why_task(
        &project,
        &task,
        &all_tasks,
        parsed.actor.as_deref(),
        crate::task_claims::claim_now(),
    ) {
        Ok(report) => report,
        Err(error) => return fail(&error.to_string()),
    };
    if parsed.json {
        let value = crate::task_claims::why_report_json(&report);
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
        );
    } else {
        print!("{}", crate::task_claims::render_why_plain(&report));
    }
    ExitCode::SUCCESS
}

const TASK_CHANGE_HELP: &str = "Usage: hodei-boards task change <operation> [options]\n\nReview and apply proposed task changes with recoverable conflicts (Hodei change-proposal capability). Preview and apply share the same validation and scope; preview reserves nothing. Batch effects are reported per item as confirmed, rejected, failed or indeterminate local receipts; a confirmed local receipt means applied_local and still pending remote confirmation, never confirmed_by_receipt (HDB-108); there is no distributed transaction and a diff never grants permissions.\n\nOperations:\n  preview --actor <a> --input <file>\n  apply --actor <a> --token <t> [--batch <id>]\n  view --actor <a> --token <t>\n  redo --actor <a> --token <t>\n  draft --actor <a> --token <t> --task <id> [--content <file>] [--reason <text>]\n  withdraw --actor <a> --token <t>\n\nWithdraw discards a previewed proposal without applying anything, with the same semantics as POST /api/tasks/changes/withdraw: the presenter must be the recorded binding actor, repeating it is idempotent, a fully applied proposal cannot be withdrawn, and withdrawing never releases a task claim.\n\nOptions:\n  --plain | --json    Output format\n  -h, --help          Display this help\n";

fn task_change_flag_value(
    args: &[String],
    cursor: &mut usize,
    label: &str,
) -> Result<String, ExitCode> {
    *cursor += 1;
    args.get(*cursor)
        .cloned()
        .ok_or_else(|| fail(&format!("error: {label} requires a value")))
}

fn task_change_cmd(args: &[String]) -> ExitCode {
    let mut operation: Option<String> = None;
    let mut actor: Option<String> = None;
    let mut token: Option<String> = None;
    let mut input: Option<String> = None;
    let mut task: Option<String> = None;
    let mut content_file: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut batch: Option<String> = None;
    let mut json = false;
    let mut cursor = 0;
    while cursor < args.len() {
        match args[cursor].as_str() {
            "-h" | "--help" => return print_help(TASK_CHANGE_HELP),
            "--json" => json = true,
            "--plain" => json = false,
            "--actor" => match task_change_flag_value(args, &mut cursor, "--actor") {
                Ok(value) => actor = Some(value),
                Err(code) => return code,
            },
            "--token" => match task_change_flag_value(args, &mut cursor, "--token") {
                Ok(value) => token = Some(value),
                Err(code) => return code,
            },
            "--input" => match task_change_flag_value(args, &mut cursor, "--input") {
                Ok(value) => input = Some(value),
                Err(code) => return code,
            },
            "--task" => match task_change_flag_value(args, &mut cursor, "--task") {
                Ok(value) => task = Some(value),
                Err(code) => return code,
            },
            "--content" => match task_change_flag_value(args, &mut cursor, "--content") {
                Ok(value) => content_file = Some(value),
                Err(code) => return code,
            },
            "--reason" => match task_change_flag_value(args, &mut cursor, "--reason") {
                Ok(value) => reason = Some(value),
                Err(code) => return code,
            },
            "--batch" => match task_change_flag_value(args, &mut cursor, "--batch") {
                Ok(value) => batch = Some(value),
                Err(code) => return code,
            },
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => {
                if operation.is_some() {
                    return fail(&format!("error: unexpected argument '{positional}'"));
                }
                operation = Some(positional.to_string());
            }
        }
        cursor += 1;
    }
    let Some(operation) = operation else {
        return fail(
            "error: task change requires an operation: preview, apply, view, redo, draft or withdraw",
        );
    };
    let Some(actor) = actor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
    else {
        return fail(
            "error: --actor is required; assignee, session and claim references do not substitute the acting principal",
        );
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let binding = crate::task_changes::local_binding(&project, &actor);
    let claims = crate::task_changes::FileClaimSource::for_project(&project);
    let now = crate::task_claims::claim_now();
    let result: Result<(String, serde_json::Value), crate::task_changes::ChangeError> =
        match operation.as_str() {
            "preview" => {
                let Some(path) = input else {
                    return fail("error: --input <file> is required for preview");
                };
                let raw = match std::fs::read_to_string(&path) {
                    Ok(raw) => raw,
                    Err(error) => return fail(&format!("error: cannot read {path}: {error}")),
                };
                let value: serde_json::Value = match serde_json::from_str(&raw) {
                    Ok(value) => value,
                    Err(error) => return fail(&format!("error: invalid JSON in {path}: {error}")),
                };
                let items_value = if value.is_array() {
                    value
                } else {
                    value
                        .get("items")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null)
                };
                let items: Vec<crate::task_changes::PreviewItemRequest> =
                    match serde_json::from_value(items_value) {
                        Ok(items) => items,
                        Err(error) => return fail(&format!("error: items: {error}")),
                    };
                crate::task_changes::preview_changes(&project, &binding, &items, &claims, now, None)
                    .map(|value| {
                        let token = value
                            .get("token")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        (
                            format!("Preview {token} ready; state=prepared, no effects applied, remote confirmation pending"),
                            crate::sync_presentation::enrich_apply_value(&value),
                        )
                    })
            }
            "apply" => {
                let Some(token) = token else {
                    return fail("error: --token <token> is required for apply");
                };
                crate::task_changes::apply_change(
                    &project,
                    &token,
                    &binding,
                    batch.as_deref(),
                    &claims,
                    now,
                    None,
                )
                .map(|value| {
                    let receipt = value
                        .get("receipt")
                        .cloned()
                        .unwrap_or(serde_json::Value::Null);
                    let summary = format!(
                        "Batch applied locally (local receipt only; remote confirmation pending, not confirmed_by_receipt): confirmed {} rejected {} failed {} indeterminate {}",
                        receipt
                            .get("confirmed")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0),
                        receipt
                            .get("rejected")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0),
                        receipt
                            .get("failed")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0),
                        receipt
                            .get("indeterminate")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0)
                    );
                    (summary, crate::sync_presentation::enrich_apply_value(&value))
                })
            }
            "view" => {
                let Some(token) = token else {
                    return fail("error: --token <token> is required for view");
                };
                crate::task_changes::view_change(&project, &token, &binding, &claims, now, None)
                    .map(|value| ("Preview re-read".to_string(), value))
            }
            "redo" => {
                let Some(token) = token else {
                    return fail("error: --token <token> is required for redo");
                };
                crate::task_changes::redo_change(&project, &token, &binding, &claims, now, None)
                    .map(|value| {
                        let new_token = value
                            .get("token")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        (format!("Proposal rebuilt: {new_token}"), value)
                    })
            }
            "draft" => {
                let Some(token) = token else {
                    return fail("error: --token <token> is required for draft");
                };
                let Some(task) = task else {
                    return fail("error: --task <id> is required for draft");
                };
                let content = match content_file {
                    Some(path) => match std::fs::read_to_string(&path) {
                        Ok(content) => Some(content),
                        Err(error) => return fail(&format!("error: cannot read {path}: {error}")),
                    },
                    None => None,
                };
                crate::task_changes::preserve_draft(
                    &project,
                    &token,
                    &binding,
                    &task,
                    content.as_deref(),
                    reason.as_deref(),
                    now,
                    None,
                )
                .map(|value| ("Candidate draft preserved".to_string(), value))
            }
            "withdraw" => {
                let Some(token) = token else {
                    return fail("error: --token <token> is required for withdraw");
                };
                crate::task_changes::withdraw_change(&project, &token, &binding, now, None)
                    .map(|value| {
                        let withdrawn_token = value
                            .get("token")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        (
                            format!(
                                "Proposal withdrawn: {withdrawn_token}; nothing applied and no claim released"
                            ),
                            value,
                        )
                    })
            }
            other => return fail(&format!("error: unknown task change operation '{other}'")),
        };
    match result {
        Ok((summary, value)) => {
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
                );
            } else {
                println!("{summary}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => fail(&format!("error: {}: {error}", error.code())),
    }
}

const TASK_EVIDENCE_HELP: &str = "Usage: hodei-boards task evidence <operation> <id> [options]\n\nLink evidence to acceptance criteria without touching the task file or\nits status. A criterion is bound by the hash of its observed text, not\nby its presentation number: renumbering keeps the link, editing the\ntext moves old evidence to history and never accredits the new text.\nDerived states stay distinct: verified (really executed here),\ndeclared (asserted), available (artifact resolves), not-available,\nstale, not-run, blocked, failed, needs-revalidation (a captured amend/rebase rewrite superseded its code revision; history stays, re-run to renew). Only verified fulfills a criterion.\nRecording evidence never changes the task status and never closes it.\n\nOperations:\n  list <id>                  Show current and historical evidence\n  add <id> [options]         Add support evidence (--run executes for real)\n  claim <id> [options]       Record an affirmation over support records\n  evaluate <id> [options]    Record a relevance evaluation\n  accept <id> [options]      Record an acceptance decision\n  export <id> [--out <file>] Export portable evidence references\n  import <id> <file>         Import and revalidate exported references\n\nCommon options:\n  --criterion <n|hash:<sha256>>  Criterion by current number or text hash\n  --producer <name>          Who/what produced the record\n  --method <text>            How it was produced\n  --knowledge <class>        declared|observed|derived|proposed\n  --support <record-id>      Referenced support record (repeatable)\n  --note <text>              Producer note\n  --plain | --json           Output format\n  -h, --help                 Display this help\n\nAdd options:\n  --run <command>            Execute for real; result comes from the exit code\n  --result <pass|fail|not-run|blocked>  Declared result (without --run)\n  --code-revision <rev>      Code revision the evidence speaks about\n  --artifact <locator>       Artifact path or URL (repeatable; never copied)\n\nList freshness options (HDB-53):\n  --current-code-revision <rev>  Code revision observed now; exposed as\n                               currentCodeRevision and compared with each\n                               support's recorded codeRevision\n  --require-freshness        Demand recorded task/code provenance match the\n                               observed current revisions to accredit; a\n                               differing support derives stale-revision\n                               instead of verified. Without it, states are\n                               unchanged and freshness is only reported\n\nEvaluate options:\n  --verdict <relevant|not-relevant|indeterminate>  Relevance verdict\n\nAccept options:\n  --accept-by <actor>        Declared acceptor (required; assignee never substitutes)\n  --scope <text>             Acceptance scope\n  --policy <text>            Policy applied\n  --target-status <status>   Native status the decision targets\n  --receipt <id>             Canonical mutation receipt, when one exists\n\nExit 1 on validation errors, unknown criterion/record references,\nmissing task or store failures. Task files are never modified.\n";

#[derive(Default)]
struct TaskEvidenceArgs {
    operation: String,
    id: String,
    file: Option<String>,
    criterion: Option<String>,
    producer: Option<String>,
    method: Option<String>,
    knowledge: Option<String>,
    result: Option<String>,
    run: Option<String>,
    verdict: Option<String>,
    code_revision: Option<String>,
    current_code_revision: Option<String>,
    require_freshness: bool,
    artifacts: Vec<String>,
    supports: Vec<String>,
    accept_by: Option<String>,
    scope: Option<String>,
    policy: Option<String>,
    target_status: Option<String>,
    receipt: Option<String>,
    note: Option<String>,
    out: Option<String>,
    plain: bool,
    json: bool,
}

fn parse_task_evidence_args(args: &[String]) -> Result<TaskEvidenceArgs, ExitCode> {
    let mut parsed = TaskEvidenceArgs::default();
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "-h" | "--help" => return Err(print_help(TASK_EVIDENCE_HELP)),
            "--plain" => parsed.plain = true,
            "--json" => parsed.json = true,
            "--criterion" => parsed.criterion = Some(next_value(args, &mut index, "--criterion")?),
            "--producer" => parsed.producer = Some(next_value(args, &mut index, "--producer")?),
            "--method" => parsed.method = Some(next_value(args, &mut index, "--method")?),
            "--knowledge" => parsed.knowledge = Some(next_value(args, &mut index, "--knowledge")?),
            "--result" => parsed.result = Some(next_value(args, &mut index, "--result")?),
            "--run" => parsed.run = Some(next_value(args, &mut index, "--run")?),
            "--verdict" => parsed.verdict = Some(next_value(args, &mut index, "--verdict")?),
            "--code-revision" => {
                parsed.code_revision = Some(next_value(args, &mut index, "--code-revision")?)
            }
            "--current-code-revision" => {
                parsed.current_code_revision =
                    Some(next_value(args, &mut index, "--current-code-revision")?)
            }
            "--require-freshness" => parsed.require_freshness = true,
            "--artifact" => parsed
                .artifacts
                .push(next_value(args, &mut index, "--artifact")?),
            "--support" => parsed
                .supports
                .push(next_value(args, &mut index, "--support")?),
            "--accept-by" => parsed.accept_by = Some(next_value(args, &mut index, "--accept-by")?),
            "--scope" => parsed.scope = Some(next_value(args, &mut index, "--scope")?),
            "--policy" => parsed.policy = Some(next_value(args, &mut index, "--policy")?),
            "--target-status" => {
                parsed.target_status = Some(next_value(args, &mut index, "--target-status")?)
            }
            "--receipt" => parsed.receipt = Some(next_value(args, &mut index, "--receipt")?),
            "--note" => parsed.note = Some(next_value(args, &mut index, "--note")?),
            "--out" => parsed.out = Some(next_value(args, &mut index, "--out")?),
            other if other.starts_with('-') => {
                return Err(task_usage_error(&format!(
                    "error: unknown option '{other}'"
                )));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if parsed.json && parsed.plain {
        return Err(fail("--json cannot be combined with --plain."));
    }
    if positionals.is_empty() {
        return Err(task_usage_error(
            "error: missing required argument 'operation'",
        ));
    }
    parsed.operation = positionals.remove(0);
    if positionals.is_empty() {
        return Err(task_usage_error(
            "error: missing required argument 'taskId'",
        ));
    }
    parsed.id = positionals.remove(0);
    if parsed.operation == "import" {
        if positionals.is_empty() {
            return Err(task_usage_error("error: missing required argument 'file'"));
        }
        parsed.file = Some(positionals.remove(0));
    }
    if !positionals.is_empty() {
        return Err(task_usage_error(&format!(
            "error: too many arguments: {}",
            positionals.join(", ")
        )));
    }
    Ok(parsed)
}

fn parse_criterion_selector(
    raw: Option<&str>,
) -> Result<crate::task_evidence::CriterionSelector, ExitCode> {
    let Some(raw) = raw else {
        return Err(fail(
            "error: --criterion is required (current number or hash:<sha256>)",
        ));
    };
    if let Some(hash) = raw.strip_prefix("hash:") {
        if !hodei_boards_core::is_sha256_hex(hash) {
            return Err(fail(
                "error: --criterion hash must be 64 lowercase hex chars",
            ));
        }
        return Ok(crate::task_evidence::CriterionSelector::Hash(
            hash.to_string(),
        ));
    }
    raw.parse::<u32>()
        .map(crate::task_evidence::CriterionSelector::Index)
        .map_err(|_| fail("error: --criterion must be a 1-based number or hash:<sha256>"))
}

fn print_evidence_record(record: &hodei_boards_core::EvidenceRecord, json: bool) {
    if json {
        let value = serde_json::to_value(record).unwrap_or(serde_json::Value::Null);
        println!(
            "{}",
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
        );
    } else {
        println!(
            "Recorded {} {} for criterion #{} [{}] task {} (status unchanged)",
            record.kind.as_str(),
            record.id,
            record.criterion_index.unwrap_or(0),
            record.criterion_hash,
            record.task_id
        );
    }
}

fn task_evidence_cmd(args: &[String]) -> ExitCode {
    use hodei_boards_core::{EvaluationVerdict, EvidenceExport, ExecutionResult, KnowledgeClass};
    let parsed = match parse_task_evidence_args(args) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let known_operations = [
        "list", "add", "claim", "evaluate", "accept", "export", "import",
    ];
    if !known_operations.contains(&parsed.operation.as_str()) {
        return task_usage_error(&format!(
            "error: unknown evidence operation '{}'",
            parsed.operation
        ));
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let task = match resolve_task_for_claim(&project, &parsed.id) {
        Ok(task) => task,
        Err(code) => return code,
    };
    let now = crate::task_claims::claim_now();
    let evidence_fail = |error: &hodei_boards_backlog::evidence::EvidenceStoreError| {
        fail(&format!("error: {error}"))
    };
    match parsed.operation.as_str() {
        "list" => match crate::task_evidence::view_with_freshness(
            &project,
            &task,
            parsed.current_code_revision.clone(),
            parsed.require_freshness,
        ) {
            Ok(report) => {
                if parsed.json {
                    let value = serde_json::to_value(&report).unwrap_or(serde_json::Value::Null);
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
                    );
                } else {
                    println!(
                        "{}",
                        hodei_boards_backlog::evidence::render_report_plain(&report)
                    );
                }
                ExitCode::SUCCESS
            }
            Err(error) => evidence_fail(&error),
        },
        "export" => match crate::task_evidence::export(&project, &task) {
            Ok(export) => {
                let text = match serde_json::to_string_pretty(&export) {
                    Ok(text) => text,
                    Err(error) => return fail(&error.to_string()),
                };
                match &parsed.out {
                    Some(path) => match std::fs::write(path, format!("{text}\n")) {
                        Ok(()) => {
                            println!(
                                "Exported {} evidence records to {path}",
                                export.records.len()
                            );
                            ExitCode::SUCCESS
                        }
                        Err(error) => fail(&format!("error: cannot write {path}: {error}")),
                    },
                    None => {
                        println!("{text}");
                        ExitCode::SUCCESS
                    }
                }
            }
            Err(error) => evidence_fail(&error),
        },
        "import" => {
            let file = parsed.file.as_deref().unwrap_or_default();
            let content = match std::fs::read_to_string(file) {
                Ok(content) => content,
                Err(error) => return fail(&format!("error: cannot read {file}: {error}")),
            };
            let export: EvidenceExport = match serde_json::from_str(&content) {
                Ok(export) => export,
                Err(error) => return fail(&format!("error: invalid evidence export: {error}")),
            };
            match crate::task_evidence::import(&project, &parsed.id, &export) {
                Ok(records) => {
                    if parsed.json {
                        let value =
                            serde_json::to_value(&records).unwrap_or(serde_json::Value::Null);
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&value)
                                .unwrap_or_else(|_| value.to_string())
                        );
                    } else {
                        println!(
                            "Imported {} evidence records for {} as declared/imported (none verified by the import; task status unchanged)",
                            records.len(),
                            parsed.id
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => evidence_fail(&error),
            }
        }
        operation => {
            let selector = match parse_criterion_selector(parsed.criterion.as_deref()) {
                Ok(selector) => selector,
                Err(code) => return code,
            };
            let knowledge = |fallback: KnowledgeClass| -> Result<KnowledgeClass, ExitCode> {
                match &parsed.knowledge {
                    None => Ok(fallback),
                    Some(raw) => KnowledgeClass::parse(raw).ok_or_else(|| {
                        fail("error: --knowledge must be declared|observed|derived|proposed")
                    }),
                }
            };
            let result = match operation {
                "add" => {
                    let Some(producer) =
                        parsed.producer.as_deref().filter(|v| !v.trim().is_empty())
                    else {
                        return fail("error: --producer is required");
                    };
                    let Some(method) = parsed.method.as_deref().filter(|v| !v.trim().is_empty())
                    else {
                        return fail("error: --method is required");
                    };
                    let declared_result = match (&parsed.run, &parsed.result) {
                        (Some(_), _) => None,
                        (None, Some(raw)) => match ExecutionResult::parse(raw) {
                            Some(parsed_result) => Some(parsed_result),
                            None => {
                                return fail("error: --result must be pass|fail|not-run|blocked")
                            }
                        },
                        (None, None) => return fail("error: --result is required without --run"),
                    };
                    let class = match knowledge(KnowledgeClass::Declared) {
                        Ok(class) => class,
                        Err(code) => return code,
                    };
                    crate::task_evidence::add_support(
                        &project,
                        &task,
                        crate::task_evidence::AddSupportInput {
                            criterion: selector,
                            producer: producer.to_string(),
                            method: method.to_string(),
                            knowledge_class: class,
                            result: declared_result,
                            run_command: parsed.run.clone(),
                            code_revision: parsed.code_revision.clone(),
                            artifacts: parsed.artifacts.clone(),
                            note: parsed.note.clone(),
                            recorded_at: now,
                        },
                    )
                }
                "claim" => {
                    let Some(producer) =
                        parsed.producer.as_deref().filter(|v| !v.trim().is_empty())
                    else {
                        return fail("error: --producer is required");
                    };
                    let Some(method) = parsed.method.as_deref().filter(|v| !v.trim().is_empty())
                    else {
                        return fail("error: --method is required");
                    };
                    let class = match knowledge(KnowledgeClass::Declared) {
                        Ok(class) => class,
                        Err(code) => return code,
                    };
                    crate::task_evidence::add_claim(
                        &project,
                        &task,
                        &selector,
                        producer,
                        method,
                        class,
                        parsed.supports.clone(),
                        parsed.note.clone(),
                        now,
                    )
                }
                "evaluate" => {
                    let Some(producer) =
                        parsed.producer.as_deref().filter(|v| !v.trim().is_empty())
                    else {
                        return fail("error: --producer is required");
                    };
                    let Some(method) = parsed.method.as_deref().filter(|v| !v.trim().is_empty())
                    else {
                        return fail("error: --method is required");
                    };
                    let Some(raw_verdict) = parsed.verdict.as_deref() else {
                        return fail("error: --verdict is required");
                    };
                    let Some(verdict) = EvaluationVerdict::parse(raw_verdict) else {
                        return fail(
                            "error: --verdict must be relevant|not-relevant|indeterminate",
                        );
                    };
                    let class = match knowledge(KnowledgeClass::Derived) {
                        Ok(class) => class,
                        Err(code) => return code,
                    };
                    crate::task_evidence::add_evaluation(
                        &project,
                        &task,
                        &selector,
                        producer,
                        method,
                        class,
                        verdict,
                        parsed.supports.clone(),
                        parsed.note.clone(),
                        now,
                    )
                }
                _ => {
                    let Some(actor) = parsed.accept_by.as_deref().filter(|v| !v.trim().is_empty())
                    else {
                        return fail(
                            "error: --accept-by is required; assignee, session and claim references do not substitute the acceptor",
                        );
                    };
                    let method = parsed.method.as_deref().unwrap_or("acceptance");
                    crate::task_evidence::accept(
                        &project,
                        &task,
                        &selector,
                        actor,
                        method,
                        parsed.scope.clone(),
                        parsed.policy.clone(),
                        parsed.target_status.clone(),
                        parsed.supports.clone(),
                        parsed.receipt.clone(),
                        parsed.note.clone(),
                        now,
                    )
                }
            };
            match result {
                Ok(record) => {
                    print_evidence_record(&record, parsed.json);
                    ExitCode::SUCCESS
                }
                Err(error) => evidence_fail(&error),
            }
        }
    }
}

const TASK_RUN_HELP: &str = r#"Usage: hodei-boards task run <id> --criterion <n|hash:<sha256>> --command <command> --authorize-local [options]

Execute one verification command in the project root, record a durable run
receipt and attach observed evidence to the selected acceptance criterion.
The criterion selector is the same as `task evidence`: a 1-based current
number or hash:<sha256>. The command runs only with explicit local
authorization (`--authorize-local`); commands may come from synced task
data and are treated as untrusted. Recording never changes the task status
and never closes the task; acceptance remains explicit (`task evidence
accept --accept-by <actor>`). No network is opened and no remote executor
is created. The receipt lives in the durable outbox journal; the evidence
record carries the same receipt fields and is readable through
`task evidence list`, the dossier, the local API and MCP.

Options:
  --criterion <n|hash:<sha256>>  Criterion by current number or text hash (required)
  --command <command>            Command to execute in the project root (required)
  --authorize-local              Explicit local authorization to execute (required)
  --key <key>                    Idempotency key; the same key replays the stored
                                 receipt and evidence without executing again
                                 (default: derived from task, criterion, code
                                 revision and command)
  --code-revision <rev>          Code revision the run speaks about (default: the
                                 project git HEAD, or `unknown` without one)
  --producer <name>              Producer recorded with receipt and evidence
                                 (default: local-run)
  --method <text>                Method recorded with receipt and evidence
                                 (default: command)
  --artifact <locator>           Artifact path or URL (repeatable; never copied)
  --note <text>                  Optional producer note
  --timeout-ms <n>               Time limit in milliseconds (default 30000, max 300000)
  --max-output-bytes <n>         Output byte limit (default and max 65536)
  --plain | --json               Output format
  -h, --help                     Display this help

Declared limits fail closed: a timeout exits 124 and excessive output exits
125 (both kill the process group and record a failed receipt); a spawn
failure exits 126. Otherwise the exit code is the command exit code.
Refusals and validation errors exit 1 without executing.
"#;

#[derive(Default)]
struct TaskRunArgs {
    id: String,
    criterion: Option<String>,
    command: Option<String>,
    key: Option<String>,
    code_revision: Option<String>,
    producer: Option<String>,
    method: Option<String>,
    timeout_ms: Option<String>,
    max_output_bytes: Option<String>,
    artifacts: Vec<String>,
    note: Option<String>,
    authorize_local: bool,
    plain: bool,
    json: bool,
}

fn parse_task_run_args(args: &[String]) -> Result<TaskRunArgs, ExitCode> {
    let mut parsed = TaskRunArgs::default();
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let raw = args[index].clone();
        let (name, inline) = match raw.split_once('=') {
            Some((name, value)) if name.starts_with("--") => {
                (name.to_string(), Some(value.to_string()))
            }
            _ => (raw.clone(), None),
        };
        let mut take_value = |label: &str| -> Result<String, ExitCode> {
            if let Some(value) = inline.clone() {
                return Ok(value);
            }
            index += 1;
            args.get(index).cloned().ok_or_else(|| {
                task_usage_error(&format!("error: option '{label}' argument missing"))
            })
        };
        // Boolean flags take no value: an inline value such as
        // `--authorize-local=false` fails closed instead of being
        // silently ignored and authorizing execution.
        let reject_inline_value = |name: &str| -> Result<(), ExitCode> {
            if inline.is_some() {
                return Err(task_usage_error(&format!(
                    "error: option '{name}' does not take a value"
                )));
            }
            Ok(())
        };
        match name.as_str() {
            "-h" | "--help" => {
                reject_inline_value(&name)?;
                return Err(print_help(TASK_RUN_HELP));
            }
            "--plain" => {
                reject_inline_value(&name)?;
                parsed.plain = true;
            }
            "--json" => {
                reject_inline_value(&name)?;
                parsed.json = true;
            }
            "--authorize-local" => {
                reject_inline_value(&name)?;
                parsed.authorize_local = true;
            }
            "--criterion" => parsed.criterion = Some(take_value("--criterion <n|hash:<sha256>>")?),
            "--command" | "--run" => parsed.command = Some(take_value("--command <command>")?),
            "--key" | "--idempotency-key" => parsed.key = Some(take_value("--key <key>")?),
            "--code-revision" => parsed.code_revision = Some(take_value("--code-revision <rev>")?),
            "--producer" => parsed.producer = Some(take_value("--producer <name>")?),
            "--method" => parsed.method = Some(take_value("--method <text>")?),
            "--timeout-ms" => parsed.timeout_ms = Some(take_value("--timeout-ms <n>")?),
            "--max-output-bytes" => {
                parsed.max_output_bytes = Some(take_value("--max-output-bytes <n>")?)
            }
            "--artifact" => parsed.artifacts.push(take_value("--artifact <locator>")?),
            "--note" => parsed.note = Some(take_value("--note <text>")?),
            other if other.starts_with('-') => {
                return Err(task_usage_error(&format!(
                    "error: unknown option '{other}'"
                )));
            }
            _ => positionals.push(raw),
        }
        index += 1;
    }
    if parsed.json && parsed.plain {
        return Err(fail("--json cannot be combined with --plain."));
    }
    if positionals.is_empty() {
        return Err(task_usage_error(
            "error: missing required argument 'taskId'",
        ));
    }
    if positionals.len() > 1 {
        return Err(task_usage_error(&format!(
            "error: too many arguments: {}",
            positionals.join(", ")
        )));
    }
    parsed.id = positionals.remove(0);
    Ok(parsed)
}

fn parse_run_limit(
    raw: Option<&str>,
    default_value: u64,
    max_value: u64,
    option: &str,
) -> Result<u64, ExitCode> {
    let Some(raw) = raw else {
        return Ok(default_value);
    };
    match raw.trim().parse::<u64>() {
        Ok(value) if (1..=max_value).contains(&value) => Ok(value),
        _ => Err(fail(&format!(
            "error: {option} must be between 1 and {max_value}"
        ))),
    }
}

fn task_run_cmd(args: &[String]) -> ExitCode {
    let parsed = match parse_task_run_args(args) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    if !parsed.authorize_local {
        return fail(
            "error: local execution is not authorized: pass --authorize-local to run the command",
        );
    }
    let Some(command) = parsed
        .command
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return fail("error: --command is required");
    };
    let selector = match parse_criterion_selector(parsed.criterion.as_deref()) {
        Ok(selector) => selector,
        Err(code) => return code,
    };
    let timeout_ms = match parse_run_limit(
        parsed.timeout_ms.as_deref(),
        crate::task_run::RUN_DEFAULT_TIMEOUT_MS,
        crate::task_run::RUN_TIMEOUT_LIMIT_MS,
        "--timeout-ms",
    ) {
        Ok(value) => value,
        Err(code) => return code,
    };
    let max_output_bytes = match parse_run_limit(
        parsed.max_output_bytes.as_deref(),
        crate::task_run::RUN_OUTPUT_LIMIT_BYTES as u64,
        crate::task_run::RUN_OUTPUT_LIMIT_BYTES as u64,
        "--max-output-bytes",
    ) {
        Ok(value) => value as usize,
        Err(code) => return code,
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let task = match resolve_task_for_claim(&project, &parsed.id) {
        Ok(task) => task,
        Err(code) => return code,
    };
    let input = crate::task_run::RunInput {
        key: parsed.key.clone(),
        criterion: selector,
        command: command.to_string(),
        code_revision: parsed.code_revision.clone(),
        producer: parsed
            .producer
            .clone()
            .unwrap_or_else(|| crate::task_run::RUN_DEFAULT_PRODUCER.to_string()),
        method: parsed
            .method
            .clone()
            .unwrap_or_else(|| crate::task_run::RUN_DEFAULT_METHOD.to_string()),
        timeout_ms,
        max_output_bytes,
        artifacts: parsed.artifacts.clone(),
        note: parsed.note.clone(),
        authorize_local: parsed.authorize_local,
        recorded_at: crate::task_claims::claim_now(),
    };
    match crate::task_run::run_verification(&project, &task, input) {
        Ok(outcome) => {
            if parsed.json {
                let value = serde_json::to_value(&outcome).unwrap_or(serde_json::Value::Null);
                println!(
                    "{}",
                    serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string())
                );
            } else {
                let receipt = &outcome.receipt;
                println!(
                    "Run receipt {} key={} command={} exit={} result={} termination={} durationMs={} codeRevision={} outputDigest={} evidence={} criterion=[{}] replayed={} (task status unchanged)",
                    receipt.receipt_id,
                    receipt.idempotency_key,
                    receipt.command,
                    receipt.exit_code,
                    receipt.result.as_str(),
                    receipt.termination.as_str(),
                    receipt.duration_ms,
                    receipt.code_revision,
                    receipt.output_digest,
                    outcome.evidence.id,
                    receipt.criterion_hash,
                    outcome.replayed
                );
            }
            ExitCode::from(crate::task_run::run_cli_exit_code(
                outcome.receipt.exit_code,
                outcome.receipt.result,
            ))
        }
        Err(error) => fail(&format!("error: {error}")),
    }
}

const CREATE_HELP: &str = "Usage: hodei-boards task create <title> [options]\n\nCreate one task in the local working copy. The ID is allocated under the\nproject create lock and the file is written atomically.\n\nOptions:\n  -d, --description <text>      Task description\n  -a, --assignee <names>        Assignees (comma-separated or repeatable; \"\" clears)\n  -s, --status <status>         Project status (case-insensitive)\n  -l, --labels <labels>         Labels (comma-separated or repeatable)\n  --priority <priority>         Configured priority\n  --type <type>                 Configured task type\n  --project <project>           Configured project\n  --due-date <date>             Due date (YYYY-MM-DD)\n  --ac <criteria>               Acceptance criterion (repeatable, single-line)\n  --dod <item>                  Definition of Done item (repeatable)\n  --no-dod-defaults             Disable configured Definition of Done defaults\n  --plan <text>                 Implementation plan body\n  --notes <text>                Implementation notes body\n  --final-summary <text>        Final summary body\n  --ordinal <number>            Non-negative ordering ordinal\n  --intent-key <key>            Idempotency key for this one attempt (HDB-346); reuse only to retry the same attempt; a damaged incomplete record blocks the key without creating and is reported as incomplete\n  -m, --milestone <value>       Milestone ID or title\n  -p, --parent <taskId>         Existing parent task for subtasks\n  --depends-on, --dep <ids>     Existing dependency IDs\n  --ref <reference>             Reference URL or path (repeatable)\n  --doc <documentation>         Documentation link (repeatable)\n  --modified-file <path>        Modified file path (repeatable)\n  --plain                       Plain text output after creating\n  --personal <selector>         Personal managed project by catalog HRN, alias or slug (HDB-386)\n  -h, --help                    Display this help\n\nExit 1 on validation errors, missing title, unknown options or contention.\n";

const EDIT_HELP: &str = "Usage: hodei-boards task edit <id>... [options]\n\nEdit one or more tasks with preserving, locked writes. Unknown frontmatter is\nkept as raw source and untouched body sections keep their bytes. Several IDs\napply the same shared-field change to every task and report per-task results;\nper-task flags are rejected for more than one ID.\n\nOptions:\n  -t, --title <title>           New title (renames the file)\n  -d, --description <text>      Replacement description\n  --desc <text>                 Alias for --description\n  -s, --status <status>         Project status (case-insensitive)\n  --priority <priority>         Configured priority\n  --type <type>                 Configured task type (\"\" clears)\n  --project <project>           Configured project (\"\" clears)\n  -a, --assignee <names>        Replace assignees (comma-separated or repeatable; \"\" clears)\n  -l, --label <labels>          Replace labels (\"\" clears)\n  --add-label <labels>          Add labels\n  --remove-label <labels>       Remove labels\n  --clear-labels                Remove all labels\n  --due-date <date>             Set due date (YYYY-MM-DD)\n  --clear-due-date              Clear due date\n  --ordinal <number>            Non-negative ordering ordinal\n  -m, --milestone <value>       Milestone ID or title\n  --clear-milestone             Clear milestone\n  --depends-on, --dep <ids>     Replace dependencies\n  --clear-deps                  Clear dependencies\n  --ref <reference>             Replace references\n  --add-ref <reference>         Add references\n  --remove-ref <reference>      Remove references\n  --clear-refs                  Clear references\n  --doc <documentation>         Replace documentation\n  --add-doc <documentation>     Add documentation\n  --remove-doc <documentation>  Remove documentation\n  --clear-docs                  Clear documentation\n  --modified-file <path>        Replace modified files\n  --ac <criteria>               Add single-line acceptance criteria\n  --acceptance-criteria <crit>  Replace acceptance criteria (matching text keeps checks)\n  --clear-ac                    Clear acceptance criteria\n  --remove-ac <index>           Remove acceptance criterion by 1-based index (repeatable)\n  --check-ac <index>            Check acceptance criterion by 1-based index (repeatable)\n  --uncheck-ac <index>          Uncheck acceptance criterion by 1-based index (repeatable)\n  --dod <item>                  Add Definition of Done items\n  --remove-dod <index>          Remove Definition of Done item by 1-based index (repeatable)\n  --check-dod <index>           Check Definition of Done item by 1-based index (repeatable)\n  --uncheck-dod <index>         Uncheck Definition of Done item by 1-based index (repeatable)\n  --plan <text>                 Replacement implementation plan\n  --append-plan <text>          Append to implementation plan\n  --notes <text>                Replacement implementation notes\n  --append-notes <text>         Append to implementation notes\n  --comment <text>              Append a task comment (repeatable)\n  --comment-author <author>     Author recorded for appended comments\n  --final-summary <text>        Replacement final summary\n  --append-final-summary <text> Append to final summary\n  --clear-final-summary         Clear final summary\n  --expected-revision <sha256>  Reject when the reread file bytes differ\n  --plain                       Plain text output after editing one task\n  --personal <selector>         Personal managed project by catalog HRN, alias or slug (HDB-386)\n  -h, --help                    Display this help\n\nExit 1 on validation errors, lookup failures, lock contention or a stale\nexpected revision; failed edits leave the tree unchanged.\n";

/// Help text for the shared task/draft edit command path.
pub(crate) fn task_edit_help(draft_mode: bool) -> &'static str {
    if draft_mode {
        DRAFT_EDIT_HELP
    } else {
        EDIT_HELP
    }
}

fn create_usage_error(message: &str) -> ExitCode {
    eprintln!("{message}");
    eprintln!("Run with --help to see accepted fields and examples.");
    ExitCode::from(1)
}

pub(crate) fn edit_usage_error(message: &str) -> ExitCode {
    eprintln!("{message}");
    eprintln!("No changes were applied.");
    eprintln!("Run with --help to see accepted fields and examples.");
    ExitCode::from(1)
}

fn edit_fail_output(message: &str) -> ExitCode {
    eprintln!("{message}");
    eprintln!("No changes were applied.");
    ExitCode::from(1)
}

pub(crate) fn parse_positive_index_list(values: &[String]) -> Result<Vec<usize>, String> {
    let mut indexes = Vec::new();
    for raw in values {
        let trimmed = raw.trim_start();
        let mut chars = trimmed.chars().peekable();
        let mut negative = false;
        if let Some(&ch) = chars.peek() {
            if ch == '-' {
                negative = true;
                chars.next();
            } else if ch == '+' {
                chars.next();
            }
        }
        let mut digits = String::new();
        while let Some(&ch) = chars.peek() {
            if ch.is_ascii_digit() {
                digits.push(ch);
                chars.next();
            } else {
                break;
            }
        }
        let parsed: i64 = if digits.is_empty() {
            0
        } else {
            digits.parse::<i64>().unwrap_or(i64::MAX)
        };
        let value = if negative { -parsed } else { parsed };
        if digits.is_empty() || value < 1 {
            return Err(format!(
                "Invalid index: {raw}. Index must be a positive number (1-based)."
            ));
        }
        indexes.push(value as usize);
    }
    Ok(indexes)
}

fn format_task_edit_error(message: &str, task_id: &str) -> String {
    if message.starts_with("Malformed Acceptance Criteria markers:")
        || message.starts_with("Malformed Definition of Done markers:")
    {
        return format!(
            "{message}\nRun 'backlog task view {task_id} --plain' to locate the task file, repair or remove the malformed marker block in that Markdown file, then rerun the edit."
        );
    }
    if message.starts_with("Invalid index:") {
        return format!("{message} Try 'backlog task edit {task_id} --help' for index options.");
    }
    if message.contains(" not found")
        && (message.starts_with("Acceptance criterion ")
            || message.starts_with("Definition of Done item "))
    {
        return format!(
            "{message}\nRun 'backlog task view {task_id} --plain' to inspect indexes, or 'backlog task edit {task_id} --help' for edit options."
        );
    }
    message.to_string()
}

fn resolve_edit_target(
    project: &ProjectContext,
    all_tasks: &[Task],
    requested: &str,
) -> Result<Task, String> {
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    match resolve_task_strict(all_tasks, requested, &prefix) {
        TaskResolution::Found(task) => Ok(task.clone()),
        TaskResolution::Ambiguous(candidates) => {
            let error = MutationError::Ambiguous {
                id: canonical_task_id(requested, &prefix),
                candidates: candidates
                    .iter()
                    .filter_map(|task| task.file_path.as_ref())
                    .map(|path| path.display().to_string())
                    .collect(),
            };
            Err(error.to_string())
        }
        TaskResolution::Invalid | TaskResolution::NotFound => {
            match resolve_task_for_view(project, all_tasks, requested) {
                Err(error) => Err(error.to_string()),
                Ok(Some(found)) => Ok(found),
                Ok(None) => Err(format!(
                    "Task {requested} not found. {LOCAL_TASK_LOOKUP_HINT}"
                )),
            }
        }
    }
}

pub(crate) fn take_option_value(
    args: &[String],
    index: &mut usize,
    inline: Option<&str>,
    label: &str,
) -> Result<String, String> {
    if let Some(value) = inline {
        return Ok(value.to_string());
    }
    *index += 1;
    match args.get(*index) {
        Some(value) if !value.starts_with("--") => Ok(value.clone()),
        _ => Err(format!("error: option '{label}' argument missing")),
    }
}

pub(crate) fn split_cli_list(values: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for value in values {
        for part in value.split(',') {
            let trimmed = part.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

fn task_create(args: &[String]) -> ExitCode {
    let mut description: Option<String> = None;
    let mut status: Option<String> = None;
    let mut assignee_values: Vec<String> = Vec::new();
    let mut assignee_seen = false;
    let mut label_values: Vec<String> = Vec::new();
    let mut priority: Option<String> = None;
    let mut task_type: Option<String> = None;
    let mut project_value: Option<String> = None;
    let mut due_date: Option<String> = None;
    let mut milestone: Option<String> = None;
    let mut parent: Option<String> = None;
    let mut dependencies: Vec<String> = Vec::new();
    let mut references: Vec<String> = Vec::new();
    let mut documentation: Vec<String> = Vec::new();
    let mut modified_files: Vec<String> = Vec::new();
    let mut ordinal_raw: Option<String> = None;
    let mut intent_key: Option<String> = None;
    let mut acceptance: Vec<String> = Vec::new();
    let mut dod: Vec<String> = Vec::new();
    let mut no_dod_defaults = false;
    let mut plan: Option<String> = None;
    let mut notes: Option<String> = None;
    let mut final_summary: Option<String> = None;
    let mut draft = false;
    let mut plain = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            positionals.extend(args[index + 1..].iter().cloned());
            break;
        }
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let inline = inline_value.as_deref();
        macro_rules! value {
            ($label:expr) => {
                match take_option_value(args, &mut index, inline, $label) {
                    Ok(value) => value,
                    Err(message) => return create_usage_error(&message),
                }
            };
        }
        match name {
            "-h" | "--help" => return print_help(CREATE_HELP),
            "--plain" => plain = true,
            "--draft" => draft = true,
            "--no-dod-defaults" => no_dod_defaults = true,
            "-d" | "--description" | "--desc" => description = Some(value!("--description <text>")),
            "-s" | "--status" => status = Some(value!("--status <status>")),
            "-a" | "--assignee" => {
                assignee_seen = true;
                assignee_values.push(value!("--assignee <names>"));
            }
            "-l" | "--labels" => label_values.push(value!("--labels <labels>")),
            "--priority" => priority = Some(value!("--priority <priority>")),
            "--type" => task_type = Some(value!("--type <type>")),
            "--project" => project_value = Some(value!("--project <project>")),
            "--due-date" => due_date = Some(value!("--due-date <date>")),
            "--ac" | "--acceptance-criteria" => acceptance.push(value!("--ac <criteria>")),
            "--dod" => dod.push(value!("--dod <item>")),
            "--plan" => plan = Some(value!("--plan <text>")),
            "--notes" => notes = Some(value!("--notes <text>")),
            "--final-summary" => final_summary = Some(value!("--final-summary <text>")),
            "--ordinal" => ordinal_raw = Some(value!("--ordinal <number>")),
            "--intent-key" => intent_key = Some(value!("--intent-key <key>")),
            "-m" | "--milestone" => milestone = Some(value!("--milestone <value>")),
            "-p" | "--parent" => parent = Some(value!("--parent <taskId>")),
            "--depends-on" | "--dep" => dependencies.push(value!("--depends-on <taskIds>")),
            "--ref" => references.push(value!("--ref <reference>")),
            "--doc" => documentation.push(value!("--doc <documentation>")),
            "--modified-file" => modified_files.push(value!("--modified-file <path>")),
            other if other.starts_with('-') => {
                return create_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.len() > 1 {
        return task_usage_error(&format!(
            "error: too many arguments for 'create'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let Some(raw_title) = positionals.first() else {
        eprintln!("error: missing required argument 'title'");
        return ExitCode::from(1);
    };
    let title = raw_title.trim().to_string();
    if title.is_empty() {
        eprintln!("error: missing required argument 'title'");
        return ExitCode::from(1);
    }
    let ordinal = match ordinal_raw.as_deref() {
        Some(raw) => match raw.trim().parse::<i64>() {
            Ok(value) if value >= 0 => Some(value),
            _ => {
                return fail(&format!(
                    "Invalid ordinal: {raw}. Must be a non-negative number."
                ));
            }
        },
        None => None,
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let input = CreateTaskInput {
        title,
        description,
        status: if draft {
            Some("Draft".to_string())
        } else {
            status
        },
        assignee: if assignee_seen {
            Some(split_cli_list(&assignee_values))
        } else {
            None
        },
        labels: split_cli_list(&label_values),
        priority,
        task_type,
        project: project_value,
        due_date,
        milestone,
        parent,
        dependencies: split_cli_list(&dependencies),
        references: split_cli_list(&references),
        documentation: split_cli_list(&documentation),
        modified_files: split_cli_list(&modified_files),
        ordinal,
        acceptance_criteria: acceptance,
        acceptance_criteria_items: Vec::new(),
        definition_of_done_add: dod,
        disable_definition_of_done_defaults: no_dod_defaults,
        implementation_plan: plan,
        implementation_notes: notes,
        final_summary,
    };
    let intent = intent_key.map(|key| {
        CreateTaskIntent::new(key, "local-single-user", TASK_CREATE_INTENT_OPERATION)
    });
    let result = match create_task_with_intent(&project, input, None, &[], intent.as_ref()) {
        Ok(result) => result,
        Err(error) => return fail(&error.to_string()),
    };
    let create_message = if draft {
        format!("{} - Create draft {}", result.task.id, result.task.id)
    } else {
        format!("Create task {}", result.task.id)
    };
    if let Err(code) = auto_commit_created(
        &project,
        &create_message,
        &result.file_path,
        !draft,
        &result.task.id,
    ) {
        return code;
    }
    if plain {
        let all_tasks = load_all_tasks(&project).unwrap_or_else(|_| vec![result.task.clone()]);
        let rendered = render_task_view_plain(
            &result.task,
            &all_tasks,
            &project.config,
            &project.root,
            false,
        );
        println!("{rendered}");
    } else if draft {
        println!("Created draft {}", result.task.id);
        println!("File: {}", result.file_path.display());
    } else {
        println!("Created task {}", result.task.id);
        println!("File: {}", result.file_path.display());
    }
    ExitCode::SUCCESS
}

fn task_lifecycle_simple(args: &[String], operation: &str) -> ExitCode {
    let help = match operation {
        "archive" => TASK_ARCHIVE_HELP,
        "delete" => TASK_DELETE_HELP,
        "restore" => TASK_RESTORE_HELP,
        _ => TASK_DEMOTE_HELP,
    };
    let mut positionals: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return print_help(help),
            other if other.starts_with('-') => {
                return task_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
    }
    if positionals.is_empty() {
        return task_usage_error("error: missing required argument 'taskId'");
    }
    if positionals.len() > 1 {
        return task_usage_error(&format!(
            "error: too many arguments for '{}'. Expected 1 argument but got {}: {}.",
            operation,
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let id = positionals.remove(0);
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let snapshot = find_task(&project, &id).ok();
    let source_paths = |task: Option<&Task>| -> Vec<PathBuf> {
        task.and_then(|task| task.file_path.clone())
            .into_iter()
            .collect()
    };
    match operation {
        "archive" => match archive_task(&project, &id) {
            Ok(task) => {
                let change = format!("Task {} was archived", task.id);
                let message = format!("backlog: Archive task {}", task.id);
                let committed = match (
                    snapshot.as_ref().and_then(|task| task.file_path.as_deref()),
                    task.file_path.as_deref(),
                ) {
                    (Some(previous), Some(target)) => {
                        auto_commit_move(&project, Some(&change), &message, previous, target, &[])
                    }
                    _ => auto_commit_paths(
                        &project,
                        Some(&change),
                        &message,
                        &source_paths(Some(&task)),
                    ),
                };
                if let Err(code) = committed {
                    return code;
                }
                println!("Archived task {}", task.id);
                ExitCode::SUCCESS
            }
            Err(error) => fail(&error.to_string()),
        },
        "restore" => match restore_task(&project, &id) {
            Ok(task) => {
                let change = format!("Task {} was restored", task.id);
                let message = format!("backlog: Restore task {}", task.id);
                let committed = match (
                    snapshot.as_ref().and_then(|task| task.file_path.as_deref()),
                    task.file_path.as_deref(),
                ) {
                    (Some(previous), Some(target)) => {
                        auto_commit_move(&project, Some(&change), &message, previous, target, &[])
                    }
                    _ => auto_commit_paths(
                        &project,
                        Some(&change),
                        &message,
                        &source_paths(Some(&task)),
                    ),
                };
                if let Err(code) = committed {
                    return code;
                }
                println!("Restored task {}", task.id);
                ExitCode::SUCCESS
            }
            Err(error) => fail(&error.to_string()),
        },
        "delete" => match delete_task(&project, &id) {
            Ok(outcome) => {
                let mut paths = Vec::new();
                if let Some(previous) = snapshot.as_ref().and_then(|task| task.file_path.clone()) {
                    paths.push(previous.clone());
                    if let Some(name) = previous.file_name() {
                        paths.push(project.tasks_dir().join(name));
                    }
                }
                paths.extend(record_paths_for_ids(&project, &outcome.cleaned_task_ids));
                let change = format!("Task {} was deleted", outcome.task_id);
                let message = format!("backlog: Delete task {}", outcome.task_id);
                if let Err(code) = auto_commit_paths(&project, Some(&change), &message, &paths) {
                    return code;
                }
                println!("Deleted task {}", outcome.task_id);
                if !outcome.cleaned_task_ids.is_empty() {
                    println!(
                        "Removed references to {} from {}",
                        outcome.task_id,
                        outcome.cleaned_task_ids.join(", ")
                    );
                }
                ExitCode::SUCCESS
            }
            Err(error) => fail(&error.to_string()),
        },
        _ => {
            let drafts_before = markdown_files(&project.drafts_dir());
            match demote_task(&project, &id) {
                Ok(outcome) => {
                    let previous = snapshot.as_ref().and_then(|task| task.file_path.clone());
                    let new_draft = markdown_files(&project.drafts_dir())
                        .into_iter()
                        .find(|draft| !drafts_before.contains(draft));
                    let cleaned = record_paths_for_ids(&project, &outcome.cleaned_task_ids);
                    let message = format!("backlog: Demote task {}", outcome.task_id);
                    let committed = match (previous.as_deref(), new_draft.as_deref()) {
                        (Some(previous), Some(new_draft)) => auto_commit_move(
                            &project, None, &message, previous, new_draft, &cleaned,
                        ),
                        _ => {
                            let mut paths: Vec<PathBuf> = previous.into_iter().collect();
                            paths.extend(new_draft);
                            paths.extend(cleaned);
                            auto_commit_paths(&project, None, &message, &paths)
                        }
                    };
                    if let Err(code) = committed {
                        return code;
                    }
                    println!("Demoted task {}", outcome.task_id);
                    if !outcome.cleaned_task_ids.is_empty() {
                        println!(
                            "Removed references to {} from {}",
                            outcome.task_id,
                            outcome.cleaned_task_ids.join(", ")
                        );
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => fail(&error.to_string()),
            }
        }
    }
}

fn task_edit(args: &[String]) -> ExitCode {
    task_edit_with_mode(args, false)
}

fn task_edit_with_mode(args: &[String], draft_mode: bool) -> ExitCode {
    // HDB-117: argument parsing and the single validation pass live in
    // `task_edit_command`. This adapter keeps target resolution,
    // index-error context and execution/presentation, delegating the
    // mutation itself to the existing `edit_task` / `edit_draft`.
    let mode = TaskEditMode::from_draft_mode(draft_mode);
    let parsed = match parse_task_edit_args(args, mode) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let intent = match validate_task_edit(parsed) {
        Ok(intent) => intent,
        Err(message) => return edit_fail_output(&message),
    };
    let task_ids = &intent.task_ids;
    let plain = intent.plain;

    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let (existing_task, resolved_tasks, mut edit_failures): (
        Task,
        Vec<Task>,
        Vec<(String, String)>,
    ) = if draft_mode {
        match view_draft(&project, &task_ids[0]) {
            Ok(task) => (task.clone(), vec![task], Vec::new()),
            Err(error) => {
                eprintln!("{error}");
                eprintln!("No changes were applied.");
                return ExitCode::from(1);
            }
        }
    } else {
        // This scan runs before the edit lock is taken. A concurrent
        // commit replaces the task file by rename, and some filesystems
        // transiently expose neither entry during that rename, so an
        // existing task can briefly look missing. Re-load and
        // re-resolve a bounded number of times when every requested id
        // missed with a not-found error; a genuinely missing task still
        // fails below with the same messages once the budget expires.
        let mut resolution_attempt = 0usize;
        loop {
            let all_tasks = match load_all_tasks(&project) {
                Ok(tasks) => tasks,
                Err(error) => return edit_fail_output(&error.to_string()),
            };
            let mut resolved_tasks: Vec<Task> = Vec::new();
            let mut edit_failures: Vec<(String, String)> = Vec::new();
            for requested in task_ids.iter() {
                match resolve_edit_target(&project, &all_tasks, requested) {
                    Ok(task) => {
                        if resolved_tasks.iter().any(|seen| seen.id == task.id) {
                            continue;
                        }
                        resolved_tasks.push(task);
                    }
                    Err(message) => edit_failures.push((requested.clone(), message)),
                }
            }
            let exhausted = resolution_attempt + 1 >= 25;
            let all_transiently_missing = !edit_failures.is_empty()
                && edit_failures
                    .iter()
                    .all(|(_, message)| message.contains(" not found"));
            if !resolved_tasks.is_empty() || exhausted || !all_transiently_missing {
                let Some(existing_task) = resolved_tasks.first().cloned() else {
                    for (_, message) in &edit_failures {
                        eprintln!("{message}");
                    }
                    eprintln!("No changes were applied.");
                    return ExitCode::from(1);
                };
                break (existing_task, resolved_tasks, edit_failures);
            }
            resolution_attempt += 1;
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    let indexes = match parse_task_edit_indexes(&intent) {
        Ok(indexes) => indexes,
        Err(message) => {
            return edit_fail_output(&format_task_edit_error(&message, &existing_task.id));
        }
    };
    let input = intent.build_input(&indexes);

    let previous_path: Option<PathBuf> = if draft_mode {
        resolve_draft_path(&project, &existing_task.id)
            .ok()
            .flatten()
            .map(|(path, _)| path)
            .or_else(|| existing_task.file_path.clone())
    } else {
        existing_task.file_path.clone()
    };

    if draft_mode || task_ids.len() == 1 {
        let result = if draft_mode {
            match edit_draft(&project, &existing_task.id, input) {
                Ok(result) => result,
                Err(error) => return edit_fail_output(&error.to_string()),
            }
        } else {
            match edit_task(&project, &existing_task.id, input) {
                Ok(result) => result,
                Err(error) => {
                    let message = format_task_edit_error(&error.to_string(), &existing_task.id);
                    return edit_fail_output(&message);
                }
            }
        };
        if let Err(message) =
            commit_task_edit_result(&project, previous_path.as_deref(), &result, draft_mode)
        {
            return fail(&message);
        }
        if !draft_mode {
            run_status_change_callback(
                &project,
                &result.task,
                &existing_task.status,
                &result.task.status,
            );
        }
        if plain {
            let all_tasks = load_all_tasks(&project).unwrap_or_else(|_| vec![result.task.clone()]);
            let rendered = render_task_view_plain(
                &result.task,
                &all_tasks,
                &project.config,
                &project.root,
                false,
            );
            println!("{rendered}");
        } else if draft_mode {
            println!("Updated draft {}", result.task.id);
        } else {
            println!("Updated task {}", result.task.id);
        }
        return ExitCode::SUCCESS;
    }

    let mut applied = false;
    for task in &resolved_tasks {
        let before = task
            .file_path
            .as_deref()
            .and_then(|path| fs::read(path).ok());
        let previous_path = task.file_path.clone();
        let result = match edit_task(&project, &task.id, input.clone()) {
            Ok(result) => result,
            Err(error) => {
                if let Some(path) = task.file_path.as_deref() {
                    let after = fs::read(path).ok();
                    if before.is_none() || after.is_none() || before != after {
                        applied = true;
                    }
                } else {
                    applied = true;
                }
                edit_failures.push((
                    task.id.clone(),
                    format_task_edit_error(&error.to_string(), &task.id),
                ));
                continue;
            }
        };
        applied = true;
        if let Err(message) =
            commit_task_edit_result(&project, previous_path.as_deref(), &result, false)
        {
            edit_failures.push((task.id.clone(), format_task_edit_error(&message, &task.id)));
            continue;
        }
        run_status_change_callback(&project, &result.task, &task.status, &result.task.status);
        println!("Updated task {}", result.task.id);
    }
    for (failed_id, message) in &edit_failures {
        eprintln!("Failed to update {failed_id}: {message}");
    }
    if edit_failures.is_empty() {
        ExitCode::SUCCESS
    } else {
        if !applied {
            eprintln!("No changes were applied.");
        }
        ExitCode::from(1)
    }
}

const DRAFT_HELP: &str = "Usage: hodei-boards draft <command> [options]\n\nManage local drafts by ID.\n\nOptions:\n  --plain                   Use plain text output\n  -h, --help                Display this help\n\nCommands:\n  list [options]            List all drafts\n  create <title> [options]  Create a draft\n  edit <draftId> [options]  Edit an existing draft\n  archive <draftId>         Archive a draft\n  promote <draftId>         Promote a draft to a task\n  view <draftId>            Display draft details\n";
const DRAFT_LIST_HELP: &str = "Usage: hodei-boards draft list [options]\n\nList all drafts.\n\nOptions:\n  --sort <field>   Sort drafts by field (priority, id, ordinal)\n  --max-count <n>  Print at most n items after filtering and sorting\n  --skip <n>       Leave out the first n items after filtering and sorting\n  --count          Print only the number of matching drafts\n  --plain          Use plain text output\n  --json           Print versioned machine-readable JSON output\n  -h, --help       Display this help\n";
const DRAFT_CREATE_HELP: &str = "Usage: hodei-boards draft create [options] <title>\n\nCreate a draft in the drafts folder.\n\nOptions:\n  -d, --description <text>    Draft description\n  --desc <text>               Alias for --description\n  -a, --assignee <names>      Assignees (comma-separated or repeatable; \"\" clears)\n  -s, --status <status>       Accepted for parity; drafts are always Draft\n  -l, --labels <labels>       Labels (comma-separated or repeatable)\n  --intent-key <key>          Idempotency key for this one attempt (HDB-346); reuse only to retry the same attempt; a damaged incomplete record blocks the key without creating and is reported as incomplete\n  -h, --help                  Display this help\n";
const DRAFT_VIEW_HELP: &str = "Usage: hodei-boards draft view <draftId>\n\nDisplay draft details.\n\nOptions:\n  --plain     Use plain text output\n  -h, --help  Display this help\n";
const DRAFT_ARCHIVE_HELP: &str = "Usage: hodei-boards draft archive <draftId>\n\nArchive a draft, moving its file to archive/drafts.\n\nOptions:\n  -h, --help  Display this help\n";
const DRAFT_PROMOTE_HELP: &str = "Usage: hodei-boards draft promote <draftId>\n\nPromote a draft to a task with the next task ID.\n\nOptions:\n  -h, --help  Display this help\n";

const MILESTONE_HELP: &str = "Usage: hodei-boards milestone <command> [options]\n\nCommands:\n  list [--show-completed] [--max-count n] [--skip n] [--count] [--plain]\n  add <name> [--description text] [--due-date date]\n  rename <from> <to> [--no-update-tasks] [--due-date date] [--clear-due-date]\n  remove <name> [--task-handling clear|keep|reassign] [--reassign-to milestone]\n  archive <name>\n\nRead-only list by default; mutations move or rewrite milestone files under\nbacklog/milestones and archive/milestones with the upstream task policy.\n";

const MILESTONE_LIST_HELP: &str = "Usage: hodei-boards milestone list [options]\n\nOptions:\n  --show-completed    Include completed milestones\n  --max-count <n>     Print at most n milestones after filtering\n  --skip <n>          Leave out the first n milestones\n  --count             Print only the number of milestones listed\n  --plain             Plain text output\n  -h, --help          Display this help\n";

const MILESTONE_ADD_HELP: &str = "Usage: hodei-boards milestone add <name> [options]\n\nOptions:\n  -d, --description <text>  Optional milestone description\n  --due-date <date>         Optional milestone due date (YYYY-MM-DD)\n  -h, --help                Display this help\n";

const MILESTONE_RENAME_HELP: &str = "Usage: hodei-boards milestone rename <from> <to> [options]\n\nOptions:\n  --no-update-tasks   Do not update local tasks that reference the milestone\n  --due-date <date>   Set the milestone due date (YYYY-MM-DD)\n  --clear-due-date    Clear the milestone due date\n  -h, --help          Display this help\n";

const MILESTONE_REMOVE_HELP: &str = "Usage: hodei-boards milestone remove <name> [options]\n\nOptions:\n  --task-handling <mode>       clear, keep, or reassign (default clear)\n  --reassign-to <milestone>    Target milestone when --task-handling reassign\n  -h, --help                   Display this help\n";

const MILESTONE_ARCHIVE_HELP: &str =
    "Usage: hodei-boards milestone archive <name>\n\nOptions:\n  -h, --help  Display this help\n";

fn run_milestone(alias: &str, args: &[String]) -> ExitCode {
    if args.is_empty() {
        return print_help(MILESTONE_HELP);
    }
    let subcommand = args[0].as_str();
    match subcommand {
        "-h" | "--help" | "help" => print_help(MILESTONE_HELP),
        "list" => milestone_list(alias, &args[1..]),
        "add" => milestone_add(&args[1..]),
        "rename" => milestone_rename(&args[1..]),
        "remove" => milestone_remove(&args[1..]),
        "archive" => milestone_archive(&args[1..]),
        "restore" => milestone_restore(&args[1..]),
        other => fail(&format!(
            "error: unknown command '{other}'\nRun with --help to see accepted fields and examples."
        )),
    }
}

fn split_long_option(arg: &str) -> (&str, Option<&str>) {
    match arg.split_once('=') {
        Some((name, value)) if name.starts_with("--") => (name, Some(value)),
        _ => (arg, None),
    }
}

fn milestone_option_value(
    args: &[String],
    index: &mut usize,
    inline: Option<&str>,
    label: &str,
) -> Result<String, ExitCode> {
    if let Some(value) = inline {
        return Ok(value.to_string());
    }
    *index += 1;
    match args.get(*index) {
        Some(value) if !value.starts_with("--") => Ok(value.clone()),
        _ => Err(fail(&format!("error: option '{label}' argument missing"))),
    }
}

fn milestone_list_parse_positive(value: &str, option: &str) -> Result<usize, ExitCode> {
    match value.trim().parse::<usize>() {
        Ok(number) if number >= 1 => Ok(number),
        _ => Err(fail(&format!(
            "{option} must be a positive integer (1 or greater). Try 'backlog milestone list --help' for options."
        ))),
    }
}

fn milestone_list_parse_skip(value: &str) -> Result<usize, ExitCode> {
    match value.trim().parse::<usize>() {
        Ok(number) => Ok(number),
        _ => Err(fail(
            "--skip must be a non-negative integer (0 or greater). Try 'backlog milestone list --help' for options.",
        )),
    }
}

fn milestone_next_command(command_args: &[String], next_skip: usize) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut after_separator: Vec<String> = Vec::new();
    let mut cursor = 0usize;
    while cursor < command_args.len() {
        let current = command_args[cursor].clone();
        if current == "--" {
            after_separator = command_args[cursor..].to_vec();
            break;
        }
        if current == "--skip" {
            cursor += 2;
            continue;
        }
        if current.starts_with("--skip=") {
            cursor += 1;
            continue;
        }
        let is_value_flag = current == "--max-count";
        kept.push(current);
        if is_value_flag && cursor + 1 < command_args.len() {
            cursor += 1;
            kept.push(command_args[cursor].clone());
        }
        cursor += 1;
    }
    kept.push("--skip".to_string());
    kept.push(next_skip.to_string());
    kept.extend(after_separator);
    let mut parts: Vec<String> = vec!["backlog".to_string()];
    parts.extend(kept);
    parts
        .iter()
        .map(|arg| quote_shell_argument(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_milestone_bucket(bucket: &MilestoneBucket) -> String {
    let id = bucket.id.clone().unwrap_or_else(|| bucket.label.clone());
    let due = bucket
        .due_date
        .as_ref()
        .map(|date| format!(", due {date}"))
        .unwrap_or_default();
    format!(
        "  {id}: {} ({}/{} done{due})",
        bucket.label, bucket.done_count, bucket.total
    )
}

fn milestone_list(alias: &str, args: &[String]) -> ExitCode {
    let mut show_completed = false;
    let mut max_count: Option<usize> = None;
    let mut skip: Option<usize> = None;
    let mut count = false;
    let mut index = 0usize;
    while index < args.len() {
        let (name, inline) = split_long_option(&args[index]);
        match name {
            "-h" | "--help" => return print_help(MILESTONE_LIST_HELP),
            "--plain" => {}
            "--show-completed" => show_completed = true,
            "--count" => count = true,
            "--max-count" => {
                match milestone_option_value(args, &mut index, inline, "--max-count <n>")
                    .and_then(|value| milestone_list_parse_positive(&value, "--max-count"))
                {
                    Ok(value) => max_count = Some(value),
                    Err(code) => return code,
                }
            }
            "--skip" => match milestone_option_value(args, &mut index, inline, "--skip <n>")
                .and_then(|value| milestone_list_parse_skip(&value))
            {
                Ok(value) => skip = Some(value),
                Err(code) => return code,
            },
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            other => {
                return fail(&format!("error: too many arguments for 'list': {other}"));
            }
        }
        index += 1;
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let buckets = build_milestone_buckets(&project);
    let active: Vec<MilestoneBucket> = buckets
        .iter()
        .filter(|bucket| !bucket.is_no_milestone && !bucket.is_completed)
        .cloned()
        .collect();
    let completed: Vec<MilestoneBucket> = buckets
        .iter()
        .filter(|bucket| !bucket.is_no_milestone && bucket.is_completed)
        .cloned()
        .collect();
    let mut listed: Vec<MilestoneBucket> = active.clone();
    if show_completed {
        listed.extend(completed.iter().cloned());
    }
    let total = listed.len();
    let skip_value = skip.unwrap_or(0);
    let start = skip_value.min(total);
    let end = match max_count {
        Some(limit) => total.min(start.saturating_add(limit)),
        None => total,
    };
    let items = listed[start..end].to_vec();
    let next_skip = if end < total { Some(end) } else { None };
    let cut = items.len() < total;
    if count {
        println!("{}", items.len());
        return ExitCode::SUCCESS;
    }
    if !items.is_empty() || total == 0 {
        let first_window = skip_value == 0 || total == 0;
        let lists_completed = show_completed && !completed.is_empty();
        let prints_active =
            items.iter().any(|bucket| !bucket.is_completed) || (active.is_empty() && first_window);
        let prints_completed = items.iter().any(|bucket| bucket.is_completed)
            || (!lists_completed && next_skip.is_none());
        let mut sections: Vec<String> = Vec::new();
        if prints_active {
            let rows: Vec<String> = if active.is_empty() {
                vec!["  (none)".to_string()]
            } else {
                items
                    .iter()
                    .filter(|bucket| !bucket.is_completed)
                    .map(format_milestone_bucket)
                    .collect()
            };
            sections.push(format!(
                "Active milestones ({}):\n{}",
                active.len(),
                rows.join("\n")
            ));
        }
        if prints_completed {
            let rows: Vec<String> = if completed.is_empty() {
                vec!["  (none)".to_string()]
            } else if show_completed {
                items
                    .iter()
                    .filter(|bucket| bucket.is_completed)
                    .map(format_milestone_bucket)
                    .collect()
            } else {
                vec!["  (collapsed, use --show-completed to list)".to_string()]
            };
            sections.push(format!(
                "Completed milestones ({}):\n{}",
                completed.len(),
                rows.join("\n")
            ));
        }
        if !sections.is_empty() {
            println!("{}", sections.join("\n\n"));
        }
    }
    if cut {
        let shown = items.len();
        let range = if shown > 0 {
            format!("{}-{}", skip_value + 1, skip_value + shown)
        } else {
            "0".to_string()
        };
        let mut footer = format!("Showing {range} of {total} items.");
        if let Some(next) = next_skip {
            let mut command_args = vec![alias.to_string(), "list".to_string()];
            command_args.extend(args.iter().cloned());
            footer.push_str(&format!(
                " Next: {}",
                milestone_next_command(&command_args, next)
            ));
        }
        println!("{footer}");
    }
    ExitCode::SUCCESS
}

fn milestone_add(args: &[String]) -> ExitCode {
    let mut description: Option<String> = None;
    let mut due_date: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let (name, inline) = split_long_option(&args[index]);
        match name {
            "-h" | "--help" => return print_help(MILESTONE_ADD_HELP),
            "-d" | "--description" => {
                match milestone_option_value(args, &mut index, inline, "--description <text>") {
                    Ok(value) => description = Some(value),
                    Err(code) => return code,
                }
            }
            "--due-date" => {
                match milestone_option_value(args, &mut index, inline, "--due-date <date>") {
                    Ok(value) => due_date = Some(value),
                    Err(code) => return code,
                }
            }
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.len() != 1 {
        return fail("error: missing required argument 'name'");
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    match add_milestone(
        &project,
        &positionals[0],
        description.as_deref(),
        due_date.as_deref(),
    ) {
        Ok(milestone) => {
            let mut output = format!(
                "Created milestone \"{}\" ({}).",
                milestone.title, milestone.id
            );
            if let Some(due) = &milestone.due_date {
                output.push_str(&format!("\nDue: {due}"));
            }
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.to_string()),
    }
}

fn milestone_rename(args: &[String]) -> ExitCode {
    let mut update_tasks = true;
    let mut due_date: Option<String> = None;
    let mut clear_due_date = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let (name, inline) = split_long_option(&args[index]);
        match name {
            "-h" | "--help" => return print_help(MILESTONE_RENAME_HELP),
            "--no-update-tasks" => update_tasks = false,
            "--due-date" => {
                match milestone_option_value(args, &mut index, inline, "--due-date <date>") {
                    Ok(value) => due_date = Some(value),
                    Err(code) => return code,
                }
            }
            "--clear-due-date" => clear_due_date = true,
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.len() < 2 {
        return fail("error: missing required arguments 'from' and 'to'");
    }
    if positionals.len() > 2 {
        return fail("error: too many arguments for 'rename'");
    }
    if due_date.is_some() && clear_due_date {
        eprintln!("Cannot use --due-date and --clear-due-date together.");
        return ExitCode::from(1);
    }
    let due_change = if clear_due_date {
        DueDateChange::Clear
    } else if let Some(value) = due_date {
        DueDateChange::Set(value)
    } else {
        DueDateChange::Keep
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let options = RenameMilestoneOptions {
        update_tasks,
        due_date: due_change,
    };
    match rename_milestone(&project, &positionals[0], &positionals[1], &options) {
        Ok(outcome) => {
            let message = present_rename_outcome(
                &outcome,
                outcome.due_date.clone(),
                &format_task_id_summary(&outcome.updated_task_ids),
            );
            println!("{message}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.to_string()),
    }
}

fn milestone_remove(args: &[String]) -> ExitCode {
    let mut task_handling: Option<String> = None;
    let mut reassign_to: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let (name, inline) = split_long_option(&args[index]);
        match name {
            "-h" | "--help" => return print_help(MILESTONE_REMOVE_HELP),
            "--task-handling" => {
                match milestone_option_value(args, &mut index, inline, "--task-handling <mode>") {
                    Ok(value) => task_handling = Some(value),
                    Err(code) => return code,
                }
            }
            "--reassign-to" => {
                match milestone_option_value(args, &mut index, inline, "--reassign-to <milestone>")
                {
                    Ok(value) => reassign_to = Some(value),
                    Err(code) => return code,
                }
            }
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.len() != 1 {
        return fail("error: missing required argument 'name'");
    }
    let raw_handling = task_handling.unwrap_or_else(|| "clear".to_string());
    let handling = match raw_handling.trim().to_lowercase().as_str() {
        "clear" => TaskHandling::Clear,
        "keep" => TaskHandling::Keep,
        "reassign" => TaskHandling::Reassign,
        _ => {
            return fail(&format!(
                "Invalid task handling: {raw_handling}. Valid values are: clear, keep, reassign"
            ));
        }
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    match remove_milestone(&project, &positionals[0], handling, reassign_to.as_deref()) {
        Ok(outcome) => {
            let mut lines = vec![format!(
                "Removed milestone \"{}\" ({}).",
                outcome.title, outcome.id
            )];
            let count = outcome.updated_task_ids.len();
            let plural = if count == 1 { "" } else { "s" };
            match outcome.handling {
                TaskHandling::Keep => {
                    lines.push(
                        "Kept task milestone values unchanged (taskHandling=keep).".to_string(),
                    );
                }
                TaskHandling::Reassign => {
                    lines.push(format!(
                        "Reassigned {count} local task{plural} to \"{}\" ({}): {}",
                        outcome.reassign_title.unwrap_or_default(),
                        outcome.reassign_id.unwrap_or_default(),
                        format_task_id_summary(&outcome.updated_task_ids)
                    ));
                }
                TaskHandling::Clear => {
                    lines.push(format!(
                        "Cleared milestone for {count} local task{plural}: {}",
                        format_task_id_summary(&outcome.updated_task_ids)
                    ));
                }
            }
            println!("{}", lines.join("\n"));
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.to_string()),
    }
}

fn milestone_archive(args: &[String]) -> ExitCode {
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let (name, _) = split_long_option(&args[index]);
        match name {
            "-h" | "--help" => return print_help(MILESTONE_ARCHIVE_HELP),
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.len() != 1 {
        return fail("error: missing required argument 'name'");
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    match archive_milestone(&project, &positionals[0]) {
        Ok(outcome) => {
            println!("Archived milestone \"{}\" ({}).", outcome.title, outcome.id);
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.to_string()),
    }
}

fn milestone_restore(args: &[String]) -> ExitCode {
    let mut positionals = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "-h" | "--help" => return print_help(MILESTONE_HELP),
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            value => positionals.push(value.to_string()),
        }
        index += 1;
    }
    if positionals.len() != 1 {
        return fail("error: missing required argument 'name'");
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    match restore_milestone(&project, &positionals[0]) {
        Ok(outcome) => {
            println!("Restored milestone \"{}\" ({}).", outcome.title, outcome.id);
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.to_string()),
    }
}

fn render_lifecycle_impact_json(impact: &LifecycleImpact) -> serde_json::Value {
    serde_json::json!({
        "kind": impact.kind.as_str(),
        "id": impact.id,
        "title": impact.title,
        "action": impact.action.as_str(),
        "archived": impact.archived,
        "reversible": impact.reversible,
        "scope": impact.scope,
        "sourcePath": impact.source_path,
        "destinationPath": impact.destination_path,
        "idPolicy": impact.id_policy.as_str(),
        "linkPolicy": impact.link_policy.as_str(),
        "affectedLinks": impact.affected_links,
        "subtasks": impact.subtasks,
        "reservation": impact.reservation.as_ref().map(|r| serde_json::json!({
            "scope": r.scope,
            "status": r.status,
            "holder": r.holder,
            "generation": r.generation,
            "leaseExpiresAt": r.lease_expires_at,
        })),
        "blockingReasons": impact.blocking_reasons,
        "restoreVsDeleteNote": impact.restore_vs_delete_note,
        "policySummary": impact.policy_summary,
    })
}

fn print_lifecycle_impact_plain(impact: &LifecycleImpact) {
    println!(
        "{} {} ({}) — action: {}",
        impact.kind, impact.id, impact.title, impact.action
    );
    println!("Scope: {}", impact.scope);
    println!(
        "Reversible: {}",
        if impact.reversible { "yes" } else { "no (irreversible)" }
    );
    println!("ID policy: {}", impact.id_policy.as_str());
    println!("Link policy: {}", impact.link_policy.as_str());
    if !impact.affected_links.is_empty() {
        println!("Affected links: {}", impact.affected_links.join(", "));
    }
    if !impact.subtasks.is_empty() {
        println!("Subtasks: {}", impact.subtasks.join(", "));
    }
    if let Some(reservation) = &impact.reservation {
        println!(
            "Reservation: {} (holder: {}, generation: {})",
            reservation.status,
            reservation.holder.as_deref().unwrap_or("unknown"),
            reservation.generation
        );
    }
    if !impact.blocking_reasons.is_empty() {
        println!("Blocked:");
        for reason in &impact.blocking_reasons {
            println!("  - {reason}");
        }
    }
    println!("Restore vs delete: {}", impact.restore_vs_delete_note);
    println!("Policy: {}", impact.policy_summary);
}

fn run_lifecycle(args: &[String]) -> ExitCode {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help") {
        println!("Usage:\n  hodei-boards lifecycle impact <kind> <id> <action> [--json]\n  hodei-boards lifecycle delete <kind> <id> --confirm-target <id> --confirm-effect [--task-handling clear|keep|reassign] [--reassign-to <name>] [--json]");
        return ExitCode::SUCCESS;
    }
    let subcommand = args[0].as_str();
    match subcommand {
        "impact" => {
            let mut json_mode = false;
            let mut positionals = Vec::new();
            for arg in &args[1..] {
                if arg == "--json" {
                    json_mode = true;
                } else {
                    positionals.push(arg.as_str());
                }
            }
            if positionals.len() < 3 {
                return fail("Usage: hodei-boards lifecycle impact <kind> <id> <action> [--json]");
            }
            let kind: LifecycleKind = match positionals[0].parse() {
                Ok(kind) => kind,
                Err(message) => return fail(&message),
            };
            let action: LifecycleAction = match positionals[2].parse() {
                Ok(action) => action,
                Err(message) => return fail(&message),
            };
            let project = match project_context() {
                Ok(project) => project,
                Err(code) => return code,
            };
            match inspect_lifecycle(&project, kind, positionals[1], action) {
                Ok(impact) => {
                    if json_mode {
                        println!("{}", render_lifecycle_impact_json(&impact));
                    } else {
                        print_lifecycle_impact_plain(&impact);
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => fail(&error.to_string()),
            }
        }
        "delete" => {
            let mut json_mode = false;
            let mut confirm_target = String::new();
            let mut confirm_effect = false;
            let mut handling = TaskHandling::Clear;
            let mut reassign_to: Option<String> = None;
            let mut positionals = Vec::new();
            let mut index = 1usize;
            while index < args.len() {
                match args[index].as_str() {
                    "--json" => json_mode = true,
                    "--confirm-effect" => confirm_effect = true,
                    "--confirm-target" => {
                        index += 1;
                        let Some(val) = args.get(index) else {
                            return fail("error: option '--confirm-target' requires a value");
                        };
                        confirm_target = val.clone();
                    }
                    "--task-handling" => {
                        index += 1;
                        let Some(val) = args.get(index) else {
                            return fail("error: option '--task-handling' requires a value");
                        };
                        handling = match val.as_str() {
                            "clear" => TaskHandling::Clear,
                            "keep" => TaskHandling::Keep,
                            "reassign" => TaskHandling::Reassign,
                            _ => {
                                return fail("error: --task-handling must be clear, keep, or reassign");
                            }
                        };
                    }
                    "--reassign-to" => {
                        index += 1;
                        let Some(val) = args.get(index) else {
                            return fail("error: option '--reassign-to' requires a value");
                        };
                        reassign_to = Some(val.clone());
                    }
                    other if other.starts_with('-') => {
                        return fail(&format!("error: unknown option '{other}'"));
                    }
                    value => positionals.push(value.to_string()),
                }
                index += 1;
            }
            if positionals.len() < 2 {
                return fail(
                    "Usage: hodei-boards lifecycle delete <kind> <id> --confirm-target <id> --confirm-effect [--json]",
                );
            }
            let kind: LifecycleKind = match positionals[0].parse() {
                Ok(kind) => kind,
                Err(message) => return fail(&message),
            };
            let id = &positionals[1];
            let confirmation = DeleteConfirmation {
                target_id: confirm_target,
                confirm_effect,
            };
            let project = match project_context() {
                Ok(project) => project,
                Err(code) => return code,
            };
            let result: Result<serde_json::Value, LifecycleError> = match kind {
                LifecycleKind::Task => delete_task_confirmed(&project, id, &confirmation).map(|o| {
                    serde_json::json!({ "success": true, "kind": "task", "id": o.task_id, "cleanedTaskIds": o.cleaned_task_ids })
                }),
                LifecycleKind::Doc => delete_document_confirmed(&project, id, &confirmation)
                    .and_then(|opt| match opt {
                        Some(c) => Ok(serde_json::json!({ "success": true, "kind": "doc", "id": c.id, "listedAsDocumentingBy": c.listed_as_documenting_by })),
                        None => Err(LifecycleError::Validation(format!("Document {id} not found."))),
                    }),
                LifecycleKind::Decision => delete_decision_confirmed(&project, id, &confirmation)
                    .and_then(|opt| match opt {
                        Some(c) => Ok(serde_json::json!({ "success": true, "kind": "decision", "id": c.id, "listedAsDocumentingBy": c.listed_as_documenting_by })),
                        None => Err(LifecycleError::Validation(format!("Decision {id} not found."))),
                    }),
                LifecycleKind::Milestone => remove_milestone_confirmed(
                    &project,
                    id,
                    handling,
                    reassign_to.as_deref(),
                    &confirmation,
                )
                .map(|o| serde_json::json!({ "success": true, "kind": "milestone", "id": o.id, "updatedTaskIds": o.updated_task_ids })),
                LifecycleKind::Draft => Err(LifecycleError::Validation(
                    "Drafts do not support direct permanent deletion; promote or archive instead."
                        .to_string(),
                )),
            };
            match result {
                Ok(body) => {
                    if json_mode {
                        println!("{body}");
                    } else {
                        println!("Deleted {kind} {}", body["id"].as_str().unwrap_or(id));
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => {
                    if json_mode {
                        let impact = inspect_lifecycle(&project, kind, id, LifecycleAction::Delete).ok();
                        eprintln!(
                            "{}",
                            serde_json::json!({
                                "success": false,
                                "error": error.to_string(),
                                "impact": impact.as_ref().map(render_lifecycle_impact_json),
                            })
                        );
                        ExitCode::FAILURE
                    } else {
                        fail(&error.to_string())
                    }
                }
            }
        }
        other => fail(&format!("error: unknown lifecycle subcommand '{other}'")),
    }
}

fn draft_usage_error(message: &str) -> ExitCode {
    fail(&format!(
        "{message}\nRun with --help to see accepted fields and examples."
    ))
}

fn parse_draft_list_positive(value: &str) -> Result<usize, String> {
    match value.trim().parse::<usize>() {
        Ok(number) if number >= 1 => Ok(number),
        _ => Err(
            "--max-count must be a positive integer (1 or greater). Try 'backlog draft list --help' for options."
                .to_string(),
        ),
    }
}

fn parse_draft_list_skip(value: &str) -> Result<usize, String> {
    match value.trim().parse::<usize>() {
        Ok(number) => Ok(number),
        _ => Err(
            "--skip must be a non-negative integer (0 or greater). Try 'backlog draft list --help' for options."
                .to_string(),
        ),
    }
}

fn draft_next_command(command_args: &[String], next_skip: usize) -> String {
    let mut kept: Vec<String> = Vec::new();
    let mut cursor = 0usize;
    while cursor < command_args.len() {
        let current = &command_args[cursor];
        if current == "--skip" {
            cursor += 2;
            continue;
        }
        if current.starts_with("--skip=") {
            cursor += 1;
            continue;
        }
        kept.push(current.clone());
        if matches!(current.as_str(), "--sort" | "--max-count") && cursor + 1 < command_args.len() {
            cursor += 1;
            kept.push(command_args[cursor].clone());
        }
        cursor += 1;
    }
    kept.push("--skip".to_string());
    kept.push(next_skip.to_string());
    let mut parts: Vec<String> = vec!["backlog".to_string()];
    parts.extend(kept);
    parts
        .iter()
        .map(|arg| quote_shell_argument(arg))
        .collect::<Vec<_>>()
        .join(" ")
}

fn run_draft(args: &[String]) -> ExitCode {
    if args.is_empty() {
        return print_help(DRAFT_HELP);
    }
    let mut plain = false;
    let mut cursor = 0usize;
    while cursor < args.len() {
        match args[cursor].as_str() {
            "-h" | "--help" => return print_help(DRAFT_HELP),
            "--plain" => {
                plain = true;
                cursor += 1;
            }
            _ => break,
        }
    }
    if cursor >= args.len() {
        return print_help(DRAFT_HELP);
    }
    if matches!(
        args[cursor].as_str(),
        "list" | "create" | "edit" | "archive" | "promote" | "view"
    ) {
        let subcommand = args[cursor].as_str();
        let mut rest: Vec<String> = Vec::new();
        if plain && matches!(subcommand, "list" | "edit" | "view") {
            rest.push("--plain".to_string());
        }
        rest.extend(args[cursor + 1..].iter().cloned());
        let mut command_args: Vec<String> = vec!["draft".to_string()];
        command_args.extend(args.iter().cloned());
        return match subcommand {
            "list" => draft_list(&rest, &command_args),
            "create" => draft_create(&rest),
            "edit" => task_edit_with_mode(&rest, true),
            "archive" => draft_archive(&rest),
            "promote" => draft_promote(&rest),
            _ => draft_view(&rest),
        };
    }
    let mut rest: Vec<String> = args[cursor..].to_vec();
    if plain {
        rest.insert(0, "--plain".to_string());
    }
    draft_view(&rest)
}

fn draft_list(args: &[String], command_args: &[String]) -> ExitCode {
    let mut sort: Option<String> = None;
    let mut max_count: Option<usize> = None;
    let mut skip: Option<usize> = None;
    let mut count = false;
    let mut plain = false;
    let mut json = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        match name {
            "-h" | "--help" => return print_help(DRAFT_LIST_HELP),
            "--plain" => plain = true,
            "--json" => json = true,
            "--count" => count = true,
            "--sort" => {
                let value = match take_option_value(
                    args,
                    &mut index,
                    inline.as_deref(),
                    "--sort <field>",
                ) {
                    Ok(value) => value,
                    Err(message) => return draft_usage_error(&message),
                };
                sort = Some(value);
            }
            "--max-count" => {
                let value =
                    match take_option_value(args, &mut index, inline.as_deref(), "--max-count <n>")
                    {
                        Ok(value) => value,
                        Err(message) => return draft_usage_error(&message),
                    };
                match parse_draft_list_positive(&value) {
                    Ok(parsed) => max_count = Some(parsed),
                    Err(message) => return fail(&message),
                }
            }
            "--skip" => {
                let value =
                    match take_option_value(args, &mut index, inline.as_deref(), "--skip <n>") {
                        Ok(value) => value,
                        Err(message) => return draft_usage_error(&message),
                    };
                match parse_draft_list_skip(&value) {
                    Ok(parsed) => skip = Some(parsed),
                    Err(message) => return fail(&message),
                }
            }
            other if other.starts_with('-') => {
                return draft_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => {
                return draft_usage_error(&format!("error: unexpected argument '{positional}'"));
            }
        }
        index += 1;
    }
    if json && plain {
        return fail("--json cannot be combined with --plain.");
    }
    if json && count {
        return fail(
            "--count cannot be combined with --json. Try 'backlog draft list --help' for options.",
        );
    }
    let sort_field = sort.unwrap_or_else(|| "priority".to_string());
    if !matches!(
        sort_field.to_lowercase().as_str(),
        "priority" | "id" | "ordinal"
    ) {
        return fail(&format!(
            "Invalid sort field: {sort_field}. Valid values are: priority, id, ordinal"
        ));
    }
    if args.iter().any(|arg| arg == "--plain") && args.iter().any(|arg| arg == "--json") {
        return fail("--json cannot be combined with --plain.");
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let drafts = list_drafts(&project);
    let sorted = sort_tasks(&drafts, Some(&sort_field), &project.config);
    let total = sorted.len();
    let skip_count = skip.unwrap_or(0);
    let end = match max_count {
        Some(limit) => total.min(skip_count.saturating_add(limit)),
        None => total,
    };
    let windowed: Vec<_> = sorted
        .iter()
        .enumerate()
        .filter(|(position, _)| *position >= skip_count && *position < end)
        .map(|(_, draft)| draft.clone())
        .collect();
    let cut = windowed.len() < total;
    let next_skip = if end < total { Some(end) } else { None };
    if count {
        println!("{}", windowed.len());
        return ExitCode::SUCCESS;
    }
    if json {
        let page = if cut { Some((total, next_skip)) } else { None };
        print!("{}", render_draft_list_json(&windowed, page));
    } else {
        if windowed.is_empty() {
            if total == 0 {
                println!("No drafts found.");
            }
        } else {
            println!("Drafts:");
            for draft in &windowed {
                let priority = draft
                    .priority
                    .as_deref()
                    .map(|value| format!("[{}] ", value.to_uppercase()))
                    .unwrap_or_default();
                println!("  {priority}{} - {}", draft.id, draft.title);
            }
        }
        if cut {
            let shown = windowed.len();
            let range = if shown > 0 {
                format!("{}-{}", skip_count + 1, skip_count + shown)
            } else {
                "0".to_string()
            };
            let mut footer = format!("Showing {range} of {total} items.");
            if let Some(next) = next_skip {
                footer.push_str(&format!(
                    " Next: {}",
                    draft_next_command(command_args, next)
                ));
            }
            println!("{footer}");
        }
    }
    let _ = plain;
    ExitCode::SUCCESS
}

fn draft_create(args: &[String]) -> ExitCode {
    let mut intent_key: Option<String> = None;
    let mut description: Option<String> = None;
    let mut assignee_values: Vec<String> = Vec::new();
    let mut assignee_seen = false;
    let mut label_values: Vec<String> = Vec::new();
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            positionals.extend(args[index + 1..].iter().cloned());
            break;
        }
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        match name {
            "-h" | "--help" => return print_help(DRAFT_CREATE_HELP),
            "-d" | "--description" | "--desc" => {
                match take_option_value(args, &mut index, inline.as_deref(), "--description <text>")
                {
                    Ok(value) => description = Some(value),
                    Err(message) => return draft_usage_error(&message),
                }
            }
            "-a" | "--assignee" => {
                assignee_seen = true;
                match take_option_value(args, &mut index, inline.as_deref(), "--assignee <names>") {
                    Ok(value) => assignee_values.push(value),
                    Err(message) => return draft_usage_error(&message),
                }
            }
            "-s" | "--status" => {
                if let Err(message) =
                    take_option_value(args, &mut index, inline.as_deref(), "--status <status>")
                {
                    return draft_usage_error(&message);
                }
            }
            "-l" | "--labels" => {
                match take_option_value(args, &mut index, inline.as_deref(), "--labels <labels>") {
                    Ok(value) => label_values.push(value),
                    Err(message) => return draft_usage_error(&message),
                }
            }
            "--intent-key" => {
                match take_option_value(args, &mut index, inline.as_deref(), "--intent-key <key>")
                {
                    Ok(value) => intent_key = Some(value),
                    Err(message) => return draft_usage_error(&message),
                }
            }
            other if other.starts_with('-') => {
                return draft_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.len() > 1 {
        return draft_usage_error(&format!(
            "error: too many arguments for 'create'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let Some(raw_title) = positionals.first() else {
        return draft_usage_error("error: missing required argument 'title'");
    };
    let title = raw_title.trim().to_string();
    if title.is_empty() {
        return draft_usage_error("error: missing required argument 'title'");
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let input = CreateTaskInput {
        title,
        description,
        status: Some("Draft".to_string()),
        assignee: if assignee_seen {
            Some(split_cli_list(&assignee_values))
        } else {
            None
        },
        labels: split_cli_list(&label_values),
        ..CreateTaskInput::default()
    };
    let intent = intent_key.map(|key| {
        CreateTaskIntent::new(key, "local-single-user", TASK_CREATE_INTENT_OPERATION)
    });
    let result = match create_task_with_intent(&project, input, None, &[], intent.as_ref()) {
        Ok(result) => result,
        Err(error) => return fail(&error.to_string()),
    };
    let message = format!("{} - Create draft {}", result.task.id, result.task.id);
    if let Err(code) = auto_commit_created(
        &project,
        &message,
        &result.file_path,
        false,
        &result.task.id,
    ) {
        return code;
    }
    println!("Created draft {}", result.task.id);
    println!("File: {}", result.file_path.display());
    ExitCode::SUCCESS
}

fn draft_view(args: &[String]) -> ExitCode {
    let mut plain = false;
    let mut positionals: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return print_help(DRAFT_VIEW_HELP),
            "--plain" => plain = true,
            other if other.starts_with('-') => {
                return draft_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
    }
    if positionals.is_empty() {
        return draft_usage_error("error: missing required argument 'taskId'");
    }
    if positionals.len() > 1 {
        return draft_usage_error(&format!(
            "error: too many arguments for 'view'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let id = positionals.remove(0);
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    match view_draft(&project, &id) {
        Ok(task) => {
            let all_tasks = load_all_tasks(&project).unwrap_or_default();
            let rendered =
                render_task_view_plain(&task, &all_tasks, &project.config, &project.root, false);
            println!("{rendered}");
            let _ = plain;
            ExitCode::SUCCESS
        }
        Err(error @ LifecycleError::DraftNotFound { .. }) => {
            eprintln!("{error}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.to_string()),
    }
}

fn draft_archive(args: &[String]) -> ExitCode {
    let mut positionals: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return print_help(DRAFT_ARCHIVE_HELP),
            other if other.starts_with('-') => {
                return draft_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
    }
    if positionals.is_empty() {
        return draft_usage_error("error: missing required argument 'taskId'");
    }
    if positionals.len() > 1 {
        return draft_usage_error(&format!(
            "error: too many arguments for 'archive'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let id = positionals.remove(0);
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let previous = resolve_draft_path(&project, &id)
        .ok()
        .flatten()
        .map(|(path, _)| path);
    match archive_draft(&project, &id) {
        Ok(canonical) => {
            let change = format!("Draft {canonical} was archived");
            let message = format!("backlog: Archive draft {canonical}");
            let target = previous
                .as_ref()
                .and_then(|previous| previous.file_name())
                .map(|name| project.archived_drafts_dir().join(name));
            let committed = match (previous.as_deref(), target.as_deref()) {
                (Some(previous), Some(target)) => {
                    auto_commit_move(&project, Some(&change), &message, previous, target, &[])
                }
                _ => auto_commit_paths(&project, Some(&change), &message, &[]),
            };
            if let Err(code) = committed {
                return code;
            }
            println!("Archived draft {canonical}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.to_string()),
    }
}

fn draft_promote(args: &[String]) -> ExitCode {
    let mut positionals: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return print_help(DRAFT_PROMOTE_HELP),
            other if other.starts_with('-') => {
                return draft_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
    }
    if positionals.is_empty() {
        return draft_usage_error("error: missing required argument 'taskId'");
    }
    if positionals.len() > 1 {
        return draft_usage_error(&format!(
            "error: too many arguments for 'promote'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let id = positionals.remove(0);
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let (source, canonical) = match resolve_draft_path(&project, &id) {
        Ok(Some((path, canonical))) => (path, canonical),
        Ok(None) => return fail(&format!("Draft {id} not found.")),
        Err(error) => return fail(&error.to_string()),
    };
    match promote_draft(&project, &id) {
        Ok(task) => {
            let message = format!("backlog: Promote draft {canonical}");
            let committed = match task.file_path.as_deref() {
                Some(target) => auto_commit_move(&project, None, &message, &source, target, &[]),
                None => auto_commit_paths(&project, None, &message, &[source.clone()]),
            };
            if let Err(code) = committed {
                return code;
            }
            println!("Promoted draft {canonical}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.to_string()),
    }
}

const DOC_HELP: &str = "Usage: hodei-boards doc <command> [options]\n\nManage local Markdown documents by ID or docs-relative path.\n\nCommands:\n  create <title> [options]   Create a managed document\n  update <docId> [options]   Update or move a managed document or Markdown file\n  view <docId> [options]     View a document as stored\n  list [options]             List documents ordered by title\n  search <query> [options]   Search documents with the shared fuzzy index\n  archive <docId>            Move a document into archive/docs\n  restore <docId>            Move an archived document back to docs\n  delete <docId>             Delete an archived document, releasing its ID\n\nUse --plain for text output. Mutating commands accept --idempotency-key\n<key> for safe retries (see `capabilities describe`).\n";

/// The largest number of documents a document search can return.
const DOCUMENT_SEARCH_LIMIT_MAX: usize = 100;

/// The longest query a document search accepts.
const DOCUMENT_SEARCH_QUERY_MAX_LENGTH: usize = 200;

/// The message the snapshot shows when a document search has no query.
const DOCUMENT_SEARCH_QUERY_REQUIRED: &str =
    "Query is required. Provide non-empty text, for example: backlog doc search \"architecture\"";

const DOC_SEARCH_HELP: &str = "Usage: hodei-boards doc search [options] <query>\n\nSearch documents using the shared fuzzy index.\n\nOptions:\n  -l, --limit <number>   Limit results returned (1-100)\n  --max-count <n>        Print at most n items after filtering and sorting\n  --skip <n>             Leave out the first n items after filtering and sorting\n  --count                Print only the number of items\n  -h, --help             Display this help\n\nRead-only: this command never writes document files. Exit 1 when the query is empty, too long or the limit is out of range.\n";

fn doc_usage_error(message: &str) -> ExitCode {
    usage_error(message)
}

fn run_doc(args: &[String]) -> ExitCode {
    if args.is_empty() {
        return fail(DOC_HELP.trim_end());
    }
    match args[0].as_str() {
        "-h" | "--help" => print_help(DOC_HELP),
        "create" => doc_create(&args[1..]),
        "update" => doc_update(&args[1..]),
        "view" => doc_view(&args[1..]),
        "list" => doc_list(&args[1..]),
        "search" => doc_search(&args[1..]),
        "archive" => doc_change(&args[1..], "archive"),
        "restore" => doc_change(&args[1..], "restore"),
        "delete" => doc_change(&args[1..], "delete"),
        other if other.starts_with('-') => {
            doc_usage_error(&format!("error: unknown option '{other}'"))
        }
        other => doc_usage_error(&format!("error: unknown command '{other}'")),
    }
}

fn doc_store() -> Result<DocumentStore, ExitCode> {
    project_context().map(|project| DocumentStore::from_project(&project))
}

fn project_and_doc_store() -> Result<(ProjectContext, DocumentStore), ExitCode> {
    let project = project_context()?;
    let store = DocumentStore::from_project(&project);
    Ok((project, store))
}

fn doc_create(args: &[String]) -> ExitCode {
    let mut path: Option<String> = None;
    let mut doc_type: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            positionals.extend(args[index + 1..].iter().cloned());
            break;
        }
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let inline = inline_value.as_deref();
        macro_rules! value {
            ($label:expr) => {
                match take_option_value(args, &mut index, inline, $label) {
                    Ok(value) => value,
                    Err(message) => return doc_usage_error(&message),
                }
            };
        }
        match name {
            "-h" | "--help" => return print_help(DOC_HELP),
            "--plain" => {}
            "-p" | "--path" => path = Some(value!("--path <path>")),
            "-t" | "--type" => doc_type = Some(value!("--type <type>")),
            other if other.starts_with('-') => {
                return doc_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.len() > 1 {
        return doc_usage_error(&format!(
            "error: too many arguments for 'create'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let Some(title) = positionals.first() else {
        return doc_usage_error("error: missing required argument 'title'");
    };
    let (project, store) = match project_and_doc_store() {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    let input = DocumentCreateInput {
        title: title.clone(),
        content: Some(String::new()),
        doc_type,
        path,
        tags: None,
    };
    let document = match store.create_document(input) {
        Ok(document) => document,
        Err(error) => return fail(&error.to_string()),
    };
    let path = store.file_path(&document);
    let message = format!("backlog: Add document {}", document.id);
    if let Err(code) = auto_commit_paths(&project, None, &message, &[path]) {
        return code;
    }
    println!("Created document {}", document.id);
    if !document.path.is_empty() {
        println!("Path: {}", store.display_path(&document));
    }
    ExitCode::SUCCESS
}

fn doc_update(args: &[String]) -> ExitCode {
    let mut title: Option<String> = None;
    let mut content: Option<String> = None;
    let mut path: Option<String> = None;
    let mut doc_type: Option<String> = None;
    let mut tags_values: Vec<String> = Vec::new();
    let mut tags_seen = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            positionals.extend(args[index + 1..].iter().cloned());
            break;
        }
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let inline = inline_value.as_deref();
        macro_rules! value {
            ($label:expr) => {
                match take_option_value(args, &mut index, inline, $label) {
                    Ok(value) => value,
                    Err(message) => return doc_usage_error(&message),
                }
            };
        }
        match name {
            "-h" | "--help" => return print_help(DOC_HELP),
            "--plain" => {}
            "--title" => title = Some(value!("--title <title>")),
            "--content" => content = Some(value!("--content <content>")),
            "-p" | "--path" => path = Some(value!("-p, --path <path>")),
            "-t" | "--type" => doc_type = Some(value!("-t, --type <type>")),
            "--tags" => {
                tags_seen = true;
                tags_values.push(value!("--tags <tags>"));
            }
            other if other.starts_with('-') => {
                return doc_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.len() > 1 {
        return doc_usage_error(&format!(
            "error: too many arguments for 'update'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let Some(id) = positionals.first() else {
        return doc_usage_error("error: missing required argument 'docId'");
    };
    let tags = if tags_seen {
        Some(split_cli_list(&tags_values))
    } else {
        None
    };
    let (project, store) = match project_and_doc_store() {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    let previous = store.get_document(id, None).ok().flatten();
    let input = DocumentUpdateInput {
        id: id.clone(),
        selector_kind: None,
        title,
        content,
        doc_type,
        path,
        tags,
        expected_revision: None,
    };
    let document = match store.update_document(input) {
        Ok(document) => document,
        Err(error) => return fail(&error.to_string()),
    };
    let after = store.file_path(&document);
    let previous_path = previous.as_ref().map(|record| store.file_path(record));
    // Managed documents are rewritten through the same save path as creation,
    // so the oracle commits them as `Add document <id>`; ordinary Markdown files
    // use the file-specific update message.
    let message = if document.is_managed() {
        format!("backlog: Add document {}", document.id)
    } else {
        format!(
            "backlog: Update document {}",
            previous
                .as_ref()
                .map(|record| record.path.clone())
                .unwrap_or_else(|| document.path.clone())
        )
    };
    let committed = match previous_path.as_deref() {
        Some(previous_path) if previous_path != after.as_path() => {
            auto_commit_move(&project, None, &message, previous_path, &after, &[])
        }
        _ => auto_commit_paths(&project, None, &message, &[after]),
    };
    if let Err(code) = committed {
        return code;
    }
    println!("Updated document {}", document_selector(&document));
    if !document.path.is_empty() {
        println!("Path: {}", store.display_path(&document));
    }
    ExitCode::SUCCESS
}

fn doc_view(args: &[String]) -> ExitCode {
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            positionals.extend(args[index + 1..].iter().cloned());
            break;
        }
        match arg.as_str() {
            "-h" | "--help" => return print_help(DOC_HELP),
            "--plain" => {}
            other if other.starts_with('-') => {
                return doc_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.len() > 1 {
        return doc_usage_error(&format!(
            "error: too many arguments for 'view'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let Some(doc_id) = positionals.first() else {
        return doc_usage_error("error: missing required argument 'docId'");
    };
    let store = match doc_store() {
        Ok(store) => store,
        Err(code) => return code,
    };
    let document = match store.get_document(doc_id, None) {
        Ok(Some(document)) => document,
        Ok(None) => return fail(&format!("Document {doc_id} not found.")),
        Err(error) => return fail(&error.to_string()),
    };
    match store.view_text(&document) {
        Some(content) => {
            println!("{content}");
            ExitCode::SUCCESS
        }
        None => fail(&format!("Document {doc_id} not found.")),
    }
}

fn parse_doc_list_positive(value: &str, command: &str) -> Result<usize, String> {
    parse_list_positive(value, "--max-count", command)
}

fn parse_doc_list_skip(value: &str, command: &str) -> Result<usize, String> {
    parse_list_skip(value, command)
}

/// Reads the limit of a document search, the way the snapshot reads it: JavaScript `Number()`
/// over the trimmed value. Unsigned `0x`/`0b`/`0o` radix literals parse in their base (a sign
/// before the prefix is not a numeric literal and stays invalid); every other form goes through
/// the decimal float grammar, and the result must be an integer within the documented range.
fn parse_document_search_limit(value: &str) -> Result<usize, String> {
    let raw = value.trim();
    let invalid = || {
        format!(
            "Invalid limit: {}. Limit must be an integer between 1 and {}.",
            if raw.is_empty() { "(empty)" } else { raw },
            DOCUMENT_SEARCH_LIMIT_MAX
        )
    };
    if raw.is_empty() {
        return Err(invalid());
    }
    if let Some((radix, digits)) = radix_literal(raw) {
        if digits.is_empty() {
            return Err(invalid());
        }
        let mut number: u64 = 0;
        for ch in digits.chars() {
            let Some(digit) = ch.to_digit(radix) else {
                return Err(invalid());
            };
            number = number
                .saturating_mul(radix as u64)
                .saturating_add(digit as u64);
        }
        return if (1..=DOCUMENT_SEARCH_LIMIT_MAX as u64).contains(&number) {
            Ok(number as usize)
        } else {
            Err(invalid())
        };
    }
    match raw.parse::<f64>() {
        Ok(number)
            if number.fract() == 0.0
                && number >= 1.0
                && number <= DOCUMENT_SEARCH_LIMIT_MAX as f64 =>
        {
            Ok(number as usize)
        }
        _ => Err(invalid()),
    }
}

/// Splits an unsigned radix literal (`0x…`, `0b…`, `0o…`, either prefix case) into its base and
/// digit text, mirroring the non-decimal forms JavaScript `Number()` accepts. A leading sign
/// keeps the value on the decimal path, where the float grammar rejects it like `Number()` does.
fn radix_literal(raw: &str) -> Option<(u32, &str)> {
    let bytes = raw.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'0' {
        return None;
    }
    let radix = match bytes[1] {
        b'x' | b'X' => 16,
        b'b' | b'B' => 2,
        b'o' | b'O' => 8,
        _ => return None,
    };
    Some((radix, &raw[2..]))
}

fn quote_shell_argument(argument: &str) -> String {
    let simple = !argument.is_empty()
        && argument.chars().all(|ch| {
            ch.is_ascii_alphanumeric()
                || matches!(ch, '_' | '@' | '+' | ':' | ',' | '.' | '/' | '-')
        });
    if simple {
        argument.to_string()
    } else {
        format!("'{}'", argument.replace('\'', "'\\''"))
    }
}

fn doc_list(args: &[String]) -> ExitCode {
    let mut plain = false;
    let mut max_count: Option<usize> = None;
    let mut skip: Option<usize> = None;
    let mut count = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let inline = inline_value.as_deref();
        macro_rules! value {
            ($label:expr) => {
                match take_option_value(args, &mut index, inline, $label) {
                    Ok(value) => value,
                    Err(message) => return doc_usage_error(&message),
                }
            };
        }
        match name {
            "-h" | "--help" => return print_help(DOC_HELP),
            "--plain" => plain = true,
            "--count" => count = true,
            "--max-count" => {
                match parse_doc_list_positive(&value!("--max-count <n>"), "backlog doc list") {
                    Ok(parsed) => max_count = Some(parsed),
                    Err(message) => return fail(&message),
                }
            }
            "--skip" => match parse_doc_list_skip(&value!("--skip <n>"), "backlog doc list") {
                Ok(parsed) => skip = Some(parsed),
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return doc_usage_error(&format!("error: unknown option '{other}'"));
            }
            other => {
                return doc_usage_error(&format!(
                    "error: too many arguments for 'list'. Expected 0 arguments but got 1: {other}."
                ));
            }
        }
        index += 1;
    }
    let _ = plain;
    let store = match doc_store() {
        Ok(store) => store,
        Err(code) => return code,
    };
    let documents = match store.list_documents() {
        Ok(documents) => documents,
        Err(error) => return fail(&error.to_string()),
    };
    let total = documents.len();
    let skip_count = skip.unwrap_or(0);
    let end = match max_count {
        Some(limit) => total.min(skip_count.saturating_add(limit)),
        None => total,
    };
    let selected: Vec<_> = documents
        .iter()
        .enumerate()
        .filter(|(position, _)| *position >= skip_count && *position < end)
        .map(|(_, document)| document)
        .collect();
    if count {
        println!("{}", selected.len());
        return ExitCode::SUCCESS;
    }
    if !selected.is_empty() || total == 0 {
        if selected.is_empty() {
            println!("No docs found.");
        } else {
            for document in &selected {
                println!("{} - {}", document_selector(document), document.title);
            }
        }
    }
    let cut = selected.len() < total;
    if cut {
        let shown = selected.len();
        let range = if shown > 0 {
            format!("{}-{}", skip_count + 1, skip_count + shown)
        } else {
            "0".to_string()
        };
        let mut footer = format!("Showing {range} of {total} items.");
        let next_skip = if end < total { Some(end) } else { None };
        if let Some(next) = next_skip {
            let mut kept: Vec<String> = vec!["doc".to_string(), "list".to_string()];
            let mut cursor = 0usize;
            while cursor < args.len() {
                let current = &args[cursor];
                if current == "--skip" {
                    cursor += 2;
                    continue;
                }
                if current.starts_with("--skip=") {
                    cursor += 1;
                    continue;
                }
                kept.push(current.clone());
                if matches!(current.as_str(), "--max-count" | "--file") && cursor + 1 < args.len() {
                    cursor += 1;
                    kept.push(args[cursor].clone());
                }
                cursor += 1;
            }
            kept.push("--skip".to_string());
            kept.push(next.to_string());
            let command = kept
                .iter()
                .map(|arg| quote_shell_argument(arg))
                .collect::<Vec<_>>()
                .join(" ");
            footer.push_str(&format!(" Next: backlog {command}"));
        }
        println!("{footer}");
    }
    ExitCode::SUCCESS
}

/// Runs the shared index over the documents of the project.
///
/// The document search shares the index of the task search, so a document
/// matches the same way a task does and the ranking stays comparable.
fn doc_search(args: &[String]) -> ExitCode {
    let mut limit_raw: Option<String> = None;
    let mut max_count_raw: Option<String> = None;
    let mut skip_raw: Option<String> = None;
    let mut count = false;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            positionals.extend(args[index + 1..].iter().cloned());
            break;
        }
        let (name, inline_value) = if arg == "-l" {
            ("-l", None)
        } else if let Some(rest) = arg.strip_prefix("-l") {
            // A short option takes an attached value: -l1 is -l with 1.
            ("-l", Some(rest.to_string()))
        } else {
            match arg.split_once('=') {
                Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
                _ => (arg.as_str(), None),
            }
        };
        let inline = inline_value.as_deref();
        macro_rules! value {
            ($label:expr) => {
                match take_option_value(args, &mut index, inline, $label) {
                    Ok(value) => value,
                    Err(message) => return doc_usage_error(&message),
                }
            };
        }
        match name {
            "-h" | "--help" => return print_help(DOC_SEARCH_HELP),
            "--count" => count = true,
            "-l" | "--limit" => limit_raw = Some(value!("-l, --limit <number>")),
            "--max-count" => max_count_raw = Some(value!("--max-count <n>")),
            "--skip" => skip_raw = Some(value!("--skip <n>")),
            other if other.starts_with('-') => {
                return doc_usage_error(&format!("error: unknown option '{other}'"));
            }
            other => positionals.push(other.to_string()),
        }
        index += 1;
    }
    if positionals.len() > 1 {
        return doc_usage_error(&format!(
            "error: too many arguments for 'search'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let Some(query) = positionals.first() else {
        return doc_usage_error("error: missing required argument 'query'");
    };
    let normalized_query = query.trim();
    if normalized_query.is_empty() {
        return fail(DOCUMENT_SEARCH_QUERY_REQUIRED);
    }
    if normalized_query.encode_utf16().count() > DOCUMENT_SEARCH_QUERY_MAX_LENGTH {
        return fail(&format!(
            "Query must be {DOCUMENT_SEARCH_QUERY_MAX_LENGTH} characters or fewer."
        ));
    }
    let limit = match limit_raw {
        Some(raw) => match parse_document_search_limit(&raw) {
            Ok(parsed) => Some(parsed),
            Err(message) => return fail(&message),
        },
        None => None,
    };
    let max_count = match max_count_raw {
        Some(raw) => match parse_doc_list_positive(&raw, "backlog doc search") {
            Ok(parsed) => Some(parsed),
            Err(message) => return fail(&message),
        },
        None => None,
    };
    let skip = match skip_raw {
        Some(raw) => match parse_doc_list_skip(&raw, "backlog doc search") {
            Ok(parsed) => Some(parsed),
            Err(message) => return fail(&message),
        },
        None => None,
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let documents = match DocumentStore::from_project(&project).list_documents() {
        Ok(documents) => documents,
        Err(error) => return fail(&error.to_string()),
    };
    let corpus = SearchCorpus {
        tasks: &[],
        documents: &documents,
        decisions: &[],
    };
    let types = SearchTypes {
        task: false,
        document: true,
        decision: false,
    };
    let results = search(
        &corpus,
        normalized_query,
        types,
        &TaskFilterOptions::default(),
        limit,
    );
    let total = results.len();
    let skip_count = skip.unwrap_or(0);
    let end = match max_count {
        Some(window) => total.min(skip_count.saturating_add(window)),
        None => total,
    };
    let selected = &results[skip_count.min(total)..end];
    if count {
        println!("{}", selected.len());
        return ExitCode::SUCCESS;
    }
    if !selected.is_empty() || total == 0 {
        print_document_search_results(selected, normalized_query);
    }
    if selected.len() < total {
        let shown = selected.len();
        let range = if shown > 0 {
            format!("{}-{}", skip_count + 1, skip_count + shown)
        } else {
            "0".to_string()
        };
        let mut footer = format!("Showing {range} of {total} items.");
        if end < total {
            footer.push_str(&format!(
                " Next: {}",
                document_search_next_command(args, end)
            ));
        }
        println!("{footer}");
    }
    ExitCode::SUCCESS
}

/// Prints the documents of a search the way the plain output of the snapshot does.
fn print_document_search_results(results: &[SearchResult], query: &str) {
    if results.is_empty() {
        println!("No documents found for \"{query}\".");
        return;
    }
    println!("Documents:");
    for result in results {
        let SearchEntity::Document(document) = result.entity else {
            continue;
        };
        let score = format_search_score(result.score);
        let selector = document_selector(document);
        let metadata = match document.kind {
            DocumentKind::File => String::new(),
            DocumentKind::Managed => format!(
                " (path: {}, type: {}, tags: {})",
                document.path,
                document.doc_type,
                if document.tags.is_empty() {
                    "(none)".to_string()
                } else {
                    document.tags.join(", ")
                }
            ),
        };
        println!("  {selector} - {}{metadata}{score}", document.title);
        let end_of_options = if selector.starts_with('-') { "-- " } else { "" };
        println!(
            "    View: backlog doc view {end_of_options}{}",
            quote_shell_argument(&selector)
        );
    }
}

/// Builds the command that prints the following window of documents.
fn document_search_next_command(args: &[String], next_skip: usize) -> String {
    let mut kept: Vec<String> = vec!["doc".to_string(), "search".to_string()];
    let mut cursor = 0usize;
    while cursor < args.len() {
        let current = args[cursor].clone();
        if current == "--skip" {
            cursor += 2;
            continue;
        }
        if current.starts_with("--skip=") {
            cursor += 1;
            continue;
        }
        kept.push(current.clone());
        if matches!(current.as_str(), "--max-count" | "--limit" | "-l") && cursor + 1 < args.len() {
            cursor += 1;
            kept.push(args[cursor].clone());
        }
        cursor += 1;
    }
    kept.push("--skip".to_string());
    kept.push(next_skip.to_string());
    format!(
        "backlog {}",
        kept.iter()
            .map(|argument| quote_shell_argument(argument))
            .collect::<Vec<_>>()
            .join(" ")
    )
}

fn doc_change(args: &[String], operation: &'static str) -> ExitCode {
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            positionals.extend(args[index + 1..].iter().cloned());
            break;
        }
        match arg.as_str() {
            "-h" | "--help" => return print_help(DOC_HELP),
            other if other.starts_with('-') => {
                return doc_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.len() > 1 {
        return doc_usage_error(&format!(
            "error: too many arguments for '{operation}'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let Some(doc_id) = positionals.first() else {
        return doc_usage_error("error: missing required argument 'docId'");
    };
    let (project, store) = match project_and_doc_store() {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    let previous = store.get_document(doc_id, None).ok().flatten();
    let result = match operation {
        "archive" => store.archive_document(doc_id),
        "restore" => store.restore_document(doc_id),
        _ => store.delete_document(doc_id),
    };
    let change = match result {
        Ok(Some(change)) => change,
        Ok(None) => return fail(&format!("Document not found: {doc_id}")),
        Err(error) => return fail(&error.to_string()),
    };
    if let Some(previous) = &previous {
        let from = store.file_path(previous);
        let (done, verb) = match operation {
            "archive" => ("archived", "Archive"),
            "restore" => ("restored", "Restore"),
            _ => ("deleted", "Delete"),
        };
        let sentence = format!("Document {} was {done}", change.id);
        let message = format!("backlog: {verb} document {}", change.id);
        let committed = if operation == "delete" {
            let mut active = previous.clone();
            active.archived = false;
            let mut paths = vec![from, store.file_path(&active)];
            paths.dedup();
            auto_commit_paths(&project, Some(&sentence), &message, &paths)
        } else {
            let mut moved = previous.clone();
            moved.archived = operation == "archive";
            let to = store.file_path(&moved);
            auto_commit_move(&project, Some(&sentence), &message, &from, &to, &[])
        };
        if let Err(code) = committed {
            return code;
        }
    }
    let verb = match operation {
        "archive" => "Archived",
        "restore" => "Restored",
        _ => "Deleted",
    };
    println!("{verb} document {}", change.id);
    if !change.listed_as_documenting_by.is_empty() {
        println!(
            "Still listed as documentation by: {}",
            change.listed_as_documenting_by.join(", ")
        );
    }
    ExitCode::SUCCESS
}

const EXTENSION_HELP: &str = "Usage: hodei-boards extension <command> [options]\n\nExport or import the portable Hodei extension document of one task without\nchanging the baseline Backlog.md format.\n\nCommands:\n  export <id> --account <account> --source-id <sourceId> [--json]\n      Print the deterministic portable export document as JSON.\n  import <id> --input <file> [--account <account>] [--source-id <sourceId>] [--json]\n      Validate a portable document and write its extension block preserving\n      foreign frontmatter and body sections.\n\nExit 1 on validation errors, identity conflicts, unknown versions or lookup\nfailures; failed commands leave the task unchanged.\n";

fn run_extension(args: &[String]) -> ExitCode {
    if args.is_empty() {
        return print_help(EXTENSION_HELP);
    }
    match args[0].as_str() {
        "-h" | "--help" => print_help(EXTENSION_HELP),
        "export" => extension_export(&args[1..]),
        "import" => extension_import(&args[1..]),
        other => fail(&format!(
            "error: unknown command '{other}'\nRun 'hodei-boards extension --help' to see available commands."
        )),
    }
}

const DOSSIER_HELP: &str = "Usage: hodei-boards dossier <id> [options]\n\nWork dossier (HDB-42 / UX-04): one read-only projection of one task\nthat keeps three planes apart with source and revision each:\n(a) the native task exactly as written, (b) observed execution\nand coordination as references (INT-01 requests/receipts/claims),\nand (c) criterion evidence and acceptance (AG-03). A natively\nDone task stays visible even without an acceptance receipt; no\napproval is invented and no task is reopened. The dossier also\nprojects a material chronology, an intervention tray (cause +\nnext action, deduplicated by cause and revision), honest adapter\ncontrols (pause/cancel/adopt are unavailable in the INT-01\nreference base) and a handoff from capsule checkpoint and\nreceipts that reserves and re-executes nothing. The shared AG-02\ncapsule is embedded verbatim in the JSON view where built. An operational-cost projection (HDB-51) aggregates attempts, waiting, wall-clock spans and accumulated observed execution at read time from the execution journal, evidence store and claim record; values no source recorded are declared unknown with cause (never zero, never estimated), a source the caller may not see is declared not-visible without leaking its content, and no cost ledger is created.\n\nOptions:\n  --request <id> (repeatable) Also observe this execution request\n  --findings <file> (repeatable) Project external finding references from a producer document (Guard scan report, AgentChanges notes or generic findings document). Only producer, anchor and declared status are kept; a finding never creates a task and never blocks closure.\n  --now <unix-seconds>        Observation instant (default: now)\n  --plain / --json            Plain text (default) or versioned JSON\n  -h, --help\n\nExit 1 on a missing task (uniform not-found) or malformed options.\nReading never writes a task byte.\n";

fn run_dossier(args: &[String]) -> ExitCode {
    let mut task_id: Option<String> = None;
    let mut request_ids: Vec<String> = Vec::new();
    let mut findings_paths: Vec<String> = Vec::new();
    let mut now: Option<i64> = None;
    let mut json_output = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let take_value = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            *index += 1;
            match args.get(*index) {
                Some(value) if !value.starts_with("--") => Ok(value.clone()),
                _ => Err(format!("error: option '{label}' argument missing")),
            }
        };
        match name {
            "-h" | "--help" => return print_help(DOSSIER_HELP),
            "--json" => json_output = true,
            "--plain" => json_output = false,
            "--request" => match take_value("--request", &mut index) {
                Ok(value) => request_ids.push(value),
                Err(message) => return fail(&message),
            },
            "--findings" => match take_value("--findings", &mut index) {
                Ok(value) => findings_paths.push(value),
                Err(message) => return fail(&message),
            },
            "--now" => match take_value("--now", &mut index) {
                Ok(value) => match value.trim().parse::<i64>() {
                    Ok(parsed) => now = Some(parsed),
                    Err(_) => return fail("error: --now must be unix seconds"),
                },
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => {
                if task_id.is_some() {
                    return fail(&format!("error: unexpected argument '{positional}'"));
                }
                task_id = Some(positional.to_string());
            }
        }
        index += 1;
    }
    let Some(task_id) = task_id else {
        return fail("error: missing required argument 'taskId'");
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let now = now.unwrap_or_else(crate::task_claims::claim_now);
    let mut external_findings = Vec::new();
    let mut external_findings_known = false;
    for findings_path in &findings_paths {
        match crate::external_findings::load_findings_file(std::path::Path::new(findings_path)) {
            Ok(mut parsed) => {
                external_findings.append(&mut parsed);
                external_findings_known = true;
            }
            Err(error) => return fail(&format!("error: {error}")),
        }
    }
    match crate::task_dossier::dossier_local_with_findings(
        &project,
        &task_id,
        &request_ids,
        now,
        external_findings,
        external_findings_known,
    ) {
        Ok(view) => {
            if json_output {
                match serde_json::to_string_pretty(&view) {
                    Ok(json) => println!("{json}"),
                    Err(error) => {
                        return fail(&format!("error: cannot serialize dossier: {error}"));
                    }
                }
            } else {
                print!("{}", crate::task_dossier::render_plain(&view));
            }
            ExitCode::SUCCESS
        }
        Err(crate::task_dossier::DossierError::NotFound) => fail("error: task not found"),
        Err(error) => fail(&format!("error: {error}")),
    }
}

const REVIEW_HELP: &str = "Usage: hodei-boards review <open|verdict|show> <id> [options]\n\nAnchored review (HDB-375 / R12-REVIEW): open a review round over the current task and code revisions and receive the package to look at (criteria with evidence state, execution receipts, open questions, conflicts and declared limits, without duplicating the dossier); record an attributed verdict (approve or request-changes) anchored to that revision; and consult rounds and verdicts with freshness derived against the revision observed now. A verdict over a previous revision is presented as stale and authorizes nothing; authorizesClose additionally requires the sealed package to carry no open blockers (open questions, conflicts other than historical evidence-stale entries, and criteria unchecked or without verified support), so the signal is scoped to freshness, verdict and the blockers modeled in the package; even an authorizing approval never closes the task by itself, and no review command changes the task file or its status.\n\nCommands:\n  open <id> --actor <name>      Open a round and print its sealed package\n  verdict <id> --actor <name> --verdict <approve|request-changes> --reason <text>\n                                Record a verdict over the open round\n  show <id>                     Consult rounds and verdicts with derived freshness\n\nOptions:\n  --actor <name>                Declared acting principal (required to open and dictate; an assignee never substitutes it)\n  --verdict <value>             approve or request-changes (verdict only)\n  --reason <text>               Declared motive, at most 512 chars (verdict only)\n  --export <file>               Also write the sealed package to <file> (.md for Markdown, otherwise JSON with its verifiable fingerprint)\n  --now <unix-seconds>          Observation instant (default: now)\n  --plain / --json              Plain text (default) or versioned JSON\n  -h, --help\n\nExit 1 with a stable REVIEW_* code on an invalid actor, reason or verdict, a duplicate open or verdict, a stale anchor, a missing open review, or a missing task. The same states and codes are answered by the MCP tools task_review_open/task_review_verdict/task_review_show and the local API /api/tasks/{id}/review routes. Hosted and remote MCP profiles are not composed for review (declared NOT_RUN).\n";

fn run_review(args: &[String]) -> ExitCode {
    let Some(subcommand) = args.first().map(String::as_str) else {
        return fail("error: missing required argument 'command' (open|verdict|show)");
    };
    if matches!(subcommand, "-h" | "--help") {
        return print_help(REVIEW_HELP);
    }
    if !matches!(subcommand, "open" | "verdict" | "show") {
        return fail(&format!(
            "error: unknown review command '{subcommand}' (open|verdict|show)"
        ));
    }
    let mut task_id: Option<String> = None;
    let mut actor: Option<String> = None;
    let mut verdict: Option<String> = None;
    let mut reason: Option<String> = None;
    let mut export_path: Option<String> = None;
    let mut now: Option<i64> = None;
    let mut json_output = false;
    let mut index = 1usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let take_value = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            *index += 1;
            match args.get(*index) {
                Some(value) if !value.starts_with("--") => Ok(value.clone()),
                _ => Err(format!("error: option '{label}' argument missing")),
            }
        };
        match name {
            "-h" | "--help" => return print_help(REVIEW_HELP),
            "--json" => json_output = true,
            "--plain" => json_output = false,
            "--actor" => match take_value("--actor", &mut index) {
                Ok(value) => actor = Some(value),
                Err(message) => return fail(&message),
            },
            "--verdict" => match take_value("--verdict", &mut index) {
                Ok(value) => verdict = Some(value),
                Err(message) => return fail(&message),
            },
            "--reason" => match take_value("--reason", &mut index) {
                Ok(value) => reason = Some(value),
                Err(message) => return fail(&message),
            },
            "--export" => match take_value("--export", &mut index) {
                Ok(value) => export_path = Some(value),
                Err(message) => return fail(&message),
            },
            "--now" => match take_value("--now", &mut index) {
                Ok(value) => match value.trim().parse::<i64>() {
                    Ok(parsed) => now = Some(parsed),
                    Err(_) => return fail("error: --now must be unix seconds"),
                },
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => {
                if task_id.is_some() {
                    return fail(&format!("error: unexpected argument '{positional}'"));
                }
                task_id = Some(positional.to_string());
            }
        }
        index += 1;
    }
    let Some(task_id) = task_id else {
        return fail("error: missing required argument 'taskId'");
    };
    let review_fail = |error: &crate::task_review::ReviewServiceError| -> ExitCode {
        fail(&format!("error: {}: {}", error.code(), error))
    };
    let write_export = |path: &str,
                          package: &hodei_boards_core::ReviewPackage| -> Result<(), String> {
        let content = if path.ends_with(".md") {
            hodei_boards_core::render_package_markdown(package)
        } else {
            serde_json::to_string_pretty(package)
                .map_err(|error| format!("cannot serialize review package: {error}"))?
        };
        fs::write(path, content).map_err(|error| format!("cannot write export {path}: {error}"))
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let all_tasks = match hodei_boards_backlog::task::load_all_tasks(&project) {
        Ok(tasks) => tasks,
        Err(error) => return fail(&format!("error: {error}")),
    };
    let Some(task) = crate::task_claims::find_task_in(&all_tasks, &task_id, &project) else {
        return fail("error: REVIEW_TASK_NOT_FOUND: task not found");
    };
    let now = now.unwrap_or_else(crate::task_claims::claim_now);
    match subcommand {
        "open" => {
            let Some(actor) = actor else {
                return fail(
                    "error: REVIEW_INVALID_ACTOR: --actor is required to open a review",
                );
            };
            let outcome =
                match crate::task_review::open_review(&project, &task, &actor, now) {
                    Ok(outcome) => outcome,
                    Err(error) => return review_fail(&error),
                };
            if let Some(path) = &export_path {
                if let Err(message) = write_export(path, &outcome.package) {
                    return fail(&format!("error: REVIEW_STORE_UNAVAILABLE: {message}"));
                }
            }
            if json_output {
                match serde_json::to_string_pretty(&outcome) {
                    Ok(json) => println!("{json}"),
                    Err(error) => {
                        return fail(&format!("error: cannot serialize review: {error}"));
                    }
                }
            } else {
                print!("{}", crate::task_review::render_open_plain(&outcome));
            }
            ExitCode::SUCCESS
        }
        "verdict" => {
            let Some(actor) = actor else {
                return fail(
                    "error: REVIEW_INVALID_ACTOR: --actor is required to record a verdict",
                );
            };
            let Some(verdict) = verdict else {
                return fail(
                    "error: REVIEW_INVALID_VERDICT: --verdict approve|request-changes is required",
                );
            };
            let Some(reason) = reason else {
                return fail("error: REVIEW_INVALID_REASON: --reason is required");
            };
            let view = match crate::task_review::record_verdict(
                &project,
                &task,
                &actor,
                &verdict,
                &reason,
                now,
            ) {
                Ok(view) => view,
                Err(error) => return review_fail(&error),
            };
            if json_output {
                match serde_json::to_string_pretty(&view) {
                    Ok(json) => println!("{json}"),
                    Err(error) => {
                        return fail(&format!("error: cannot serialize review: {error}"));
                    }
                }
            } else {
                print!("{}", crate::task_review::render_verdict_plain(&view));
            }
            ExitCode::SUCCESS
        }
        _ => {
            let show = match crate::task_review::show_review(&project, &task) {
                Ok(show) => show,
                Err(error) => return review_fail(&error),
            };
            if let Some(path) = &export_path {
                let package = match crate::task_review::latest_package(&project, &task) {
                    Ok(package) => package,
                    Err(error) => return review_fail(&error),
                };
                if let Err(message) = write_export(path, &package) {
                    return fail(&format!("error: REVIEW_STORE_UNAVAILABLE: {message}"));
                }
            }
            if json_output {
                match serde_json::to_string_pretty(&show) {
                    Ok(json) => println!("{json}"),
                    Err(error) => {
                        return fail(&format!("error: cannot serialize review: {error}"));
                    }
                }
            } else {
                print!("{}", crate::task_review::render_show_plain(&show));
            }
            ExitCode::SUCCESS
        }
    }
}

const HANDOFF_HELP: &str = "Usage: hodei-boards handoff <id> [options]\n\nTransfer one task to a second agent (HDB-88 / DIST-AG3): the briefing a successor recovers without any conversational history — objective (title, status, criteria), linked project decisions, open questions, pending interventions and unfulfilled criteria, failed tests, the confirmed-point checkpoint reference and the reservation state as a reference. Everything derives from the dossier planes (native task, observed execution/coordination, criterion evidence) and the shared context capsule; no second knowledge registry is created and no conversational history is copied anywhere. Reading a handoff creates no claim, moves no reservation and re-executes nothing: the recorded holder and generation stand until an ordinary claim, renewal or release moves them.\n\nOptions:\n  --save-checkpoint <file>  Write the confirmed-point checkpoint document for a successor to hand back as 'resume --since <file>' (same document 'context --save-checkpoint' writes)\n  --now <unix-seconds>      Observation instant (default: now)\n  --plain / --json          Plain text (default) or versioned JSON\n  -h, --help                Display this help\n\nExit 1 on a missing task (uniform not-found), malformed options, or a --save-checkpoint that could not be written or built. Reading never writes a task byte.\n";

fn read_checkpoint_document(path: &str) -> Result<hodei_boards_core::ContextCheckpoint, ExitCode> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) => {
            return Err(fail(&format!(
                "error: cannot read checkpoint {path}: {error}"
            )));
        }
    };
    match serde_json::from_str::<hodei_boards_core::ContextCheckpoint>(&content) {
        Ok(checkpoint) => Ok(checkpoint),
        Err(_) => Err(fail(
            "error: CHECKPOINT_REJECTED: checkpoint document is malformed",
        )),
    }
}

fn print_checkpoint_rejection(
    rejection: &hodei_boards_core::CheckpointRejection,
    json_output: bool,
) -> ExitCode {
    let document =
        hodei_boards_core::ContextBuildError::CheckpointRejected(rejection.clone()).to_document();
    if json_output {
        match serde_json::to_string_pretty(&document) {
            Ok(json) => println!("{json}"),
            Err(_) => println!("{}", document.message),
        }
    } else {
        println!("error: {}", document.code);
        println!("message: {}", document.message);
        if let Some(hrn) = &document.task_hrn {
            println!("task: {hrn}");
        }
        if let Some(reason) = &document.reason {
            println!("reason: {reason}");
        }
        if !document.authorized_references.is_empty() {
            println!("authorizedReferences:");
            for reference in &document.authorized_references {
                let target = reference
                    .hrn
                    .clone()
                    .or_else(|| reference.locator.clone())
                    .unwrap_or_default();
                println!("  - {}: {}", reference.kind, target);
            }
        }
        println!(
            "next: request a fresh full capsule without --since, or fetch an authorized reference above"
        );
    }
    ExitCode::from(1)
}

fn run_handoff(args: &[String]) -> ExitCode {
    let mut task_id: Option<String> = None;
    let mut now: Option<i64> = None;
    let mut save_checkpoint: Option<String> = None;
    let mut json_output = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let take_value = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            *index += 1;
            match args.get(*index) {
                Some(value) if !value.starts_with("--") => Ok(value.clone()),
                _ => Err(format!("error: option '{label}' argument missing")),
            }
        };
        match name {
            "-h" | "--help" => return print_help(HANDOFF_HELP),
            "--json" => json_output = true,
            "--plain" => json_output = false,
            "--now" => match take_value("--now", &mut index) {
                Ok(value) => match value.trim().parse::<i64>() {
                    Ok(parsed) => now = Some(parsed),
                    Err(_) => return fail("error: --now must be unix seconds"),
                },
                Err(message) => return fail(&message),
            },
            "--save-checkpoint" => match take_value("--save-checkpoint", &mut index) {
                Ok(value) => save_checkpoint = Some(value),
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => {
                if task_id.is_some() {
                    return fail(&format!("error: unexpected argument '{positional}'"));
                }
                task_id = Some(positional.to_string());
            }
        }
        index += 1;
    }
    let Some(task_id) = task_id else {
        return fail("error: missing required argument 'taskId'");
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let now = now.unwrap_or_else(crate::task_claims::claim_now);
    let (briefing, checkpoint) = match crate::task_dossier::handoff_local(&project, &task_id, now) {
        Ok(outcome) => outcome,
        Err(crate::task_dossier::DossierError::NotFound) => {
            return fail("error: task not found");
        }
        Err(error) => return fail(&format!("error: {error}")),
    };
    if let Some(path) = save_checkpoint {
        match checkpoint {
            Some(checkpoint) => match serde_json::to_string_pretty(&checkpoint) {
                Ok(json) => {
                    if let Err(error) = fs::write(&path, format!("{json}\n")) {
                        return fail(&format!("error: cannot write checkpoint {path}: {error}"));
                    }
                }
                Err(error) => {
                    return fail(&format!("error: cannot serialize checkpoint: {error}"));
                }
            },
            None => {
                return fail(
                    "error: cannot save checkpoint: no capsule was built for this task (context declared unknown)",
                );
            }
        }
    }
    if json_output {
        match serde_json::to_string_pretty(&briefing) {
            Ok(json) => println!("{json}"),
            Err(error) => return fail(&format!("error: cannot serialize handoff: {error}")),
        }
    } else {
        print!("{}", crate::task_dossier::render_transfer_plain(&briefing));
    }
    ExitCode::SUCCESS
}

const RESUME_HELP: &str = "Usage: hodei-boards resume <id> [options]\n\nResume one task from the last confirmed point (HDB-88 / DIST-AG3): rebuild the transfer briefing with the context capsule anchored at the checkpoint handed over by 'handoff --save-checkpoint' (or 'context --save-checkpoint'), so the outcome explains what changed since that point. A checkpoint from another scope (account, source, task or incarnation) or an invalid one (malformed, tampered digest, future issuance) is rejected with CHECKPOINT_REJECTED and no delta is invented; a base that no longer anchors within --max-age yields the resync outcome with the complete authorized capsule offered in its place. Recovering context never transfers the reservation: the recorded holder and generation stand, and with --actor the outcome assesses adoption — holder-confirmed only for the current holder with an active lease, no unresolved operations and an unmoved revision — while every continuation still requires revalidating authority and generation before any effect. An expired lease frees nothing by itself.\n\nOptions:\n  --since <file>         Confirmed-point checkpoint document to resume from\n  --max-age <seconds>    Maximum accepted checkpoint age (default 3600)\n  --actor <name>         Presenting actor whose adoption is assessed (never reserves)\n  --now <unix-seconds>   Observation instant (default: now)\n  --plain / --json       Plain text (default) or versioned JSON\n  -h, --help             Display this help\n\nExit 1 on a missing task (uniform not-found), malformed options, an unreadable or malformed checkpoint document, or CHECKPOINT_REJECTED. An adoption refusal is a finding, not a failure: the command still exits 0 and states the reason. Reading never writes a task byte and never creates or moves a claim.\n";

fn run_resume(args: &[String]) -> ExitCode {
    let mut task_id: Option<String> = None;
    let mut since_path: Option<String> = None;
    let mut max_age: i64 = hodei_boards_core::DEFAULT_CHECKPOINT_MAX_AGE_SECS;
    let mut actor: Option<String> = None;
    let mut now: Option<i64> = None;
    let mut json_output = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let take_value = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            *index += 1;
            match args.get(*index) {
                Some(value) if !value.starts_with("--") => Ok(value.clone()),
                _ => Err(format!("error: option '{label}' argument missing")),
            }
        };
        match name {
            "-h" | "--help" => return print_help(RESUME_HELP),
            "--json" => json_output = true,
            "--plain" => json_output = false,
            "--since" => match take_value("--since", &mut index) {
                Ok(value) => since_path = Some(value),
                Err(message) => return fail(&message),
            },
            "--max-age" => match take_value("--max-age", &mut index) {
                Ok(value) => match value.trim().parse::<i64>() {
                    Ok(parsed) if parsed > 0 => max_age = parsed,
                    _ => return fail("error: --max-age must be a positive integer"),
                },
                Err(message) => return fail(&message),
            },
            "--actor" => match take_value("--actor", &mut index) {
                Ok(value) => actor = Some(value),
                Err(message) => return fail(&message),
            },
            "--now" => match take_value("--now", &mut index) {
                Ok(value) => match value.trim().parse::<i64>() {
                    Ok(parsed) => now = Some(parsed),
                    Err(_) => return fail("error: --now must be unix seconds"),
                },
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => {
                if task_id.is_some() {
                    return fail(&format!("error: unexpected argument '{positional}'"));
                }
                task_id = Some(positional.to_string());
            }
        }
        index += 1;
    }
    let Some(task_id) = task_id else {
        return fail("error: missing required argument 'taskId'");
    };
    let since = match since_path {
        Some(path) => match read_checkpoint_document(&path) {
            Ok(checkpoint) => Some(checkpoint),
            Err(code) => return code,
        },
        None => None,
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let now = now.unwrap_or_else(crate::task_claims::claim_now);
    let resume = match crate::task_dossier::resume_local(
        &project,
        &task_id,
        since,
        max_age,
        actor.as_deref(),
        now,
    ) {
        Ok(resume) => resume,
        Err(crate::task_dossier::DossierError::NotFound) => {
            return fail("error: task not found");
        }
        Err(crate::task_dossier::DossierError::CheckpointRejected(rejection)) => {
            return print_checkpoint_rejection(&rejection, json_output);
        }
        Err(error) => return fail(&format!("error: {error}")),
    };
    if json_output {
        match serde_json::to_string_pretty(&resume) {
            Ok(json) => println!("{json}"),
            Err(error) => return fail(&format!("error: cannot serialize resume: {error}")),
        }
    } else {
        print!("{}", crate::task_dossier::render_resume_plain(&resume));
    }
    ExitCode::SUCCESS
}

const CONTEXT_HELP: &str = "Usage: hodei-boards context <id> [options]\n       hodei-boards context explain [options]\n       hodei-boards context bootstrap [options]\n       hodei-boards context bind-session --session <id> --project <name|path> [options]\n       hodei-boards context detach-session --session <id> [options]\n\nBuild a deterministic, versioned context capsule (HDB-30) for one task.\nThe capsule carries authorized context only: never a credential, grant or claim.\nThe explain form reports how the working directory resolves to a project\n(HDB-67): origin and scope (instance, tenant, project, source) and\nrepository facts for every candidate, without opening anything for writing. The bootstrap form (HDB-87) composes effective scope, configuration references, skill verdicts and an optional task reference for an agent starting here; run 'context bootstrap --help' for its options.\n\nOptions:\n  --budget <bytes>           Explicit budget in the declared unit (default 16384)\n  --checkpoint <file>        Incremental checkpoint from a previous capsule\n  --since <file>             Alias of --checkpoint (HDB-88): capsule with the delta since that confirmed point\n  --save-checkpoint <file>   Write the next checkpoint as JSON\n  --max-age <seconds>        Maximum accepted checkpoint age (default 3600)\n  --cwd <path>               Directory to resolve the project from (explain only; overrides BACKLOG_CWD)\n  --active                   Active-project resolution (explain --active only; HDB-384)\n  --project <name|path>      Explicit selection (explain --active, bind-session)\n  --session <id>             Session binding (explain --active, bind-session, detach-session)\n  --discover-under <path>    Discover projects below a root, read-only (explain --active, repeatable)\n  --json                     Print the versioned document as JSON\n  --plain                    Print the plain-text rendering (default)\n  -h, --help                 Display this help\n\nExit 1 with a structured error document on BUDGET_INSUFFICIENT or CHECKPOINT_REJECTED.\nWhen the resolution is ambiguous, explain still exits 0 and lists every\ncandidate; ordinary commands refuse to open the project until one root is\nselected explicitly (BACKLOG_CWD=<root>, running from that root, or\n--workspace-project <key>).\n";

const CONTEXT_EXPLAIN_HELP: &str = "Usage: hodei-boards context explain [options]\n\nExplain project resolution (HDB-67) from a directory: the origin of the\nscope (.board file, personal association, or local Git/Markdown checkout)\nand its instance, tenant, project and source, plus repository facts\n(top level and remotes) for every candidate project enclosing the\ndirectory. A .board association whose declared repository matches no\nconfigured remote is rejected, so a fork inherits no authorization from\nit. Nothing is opened for writing and no configuration is migrated.\n\nEach candidate also reports its effective destination (HDB-69): the Git-resolved\ncheckout (per-worktree git directory, clone common directory, branch or\ndetached HEAD) and the backlog directory a write would land in. Two worktrees\nof one clone share the common directory but keep their own git directory and\nbacklog folder; two clones on the same branch name differ in all of them. A\nsession opened on a project pins that checkout: if the branch changes, HEAD\nbecomes detached, or the worktree moves, the next write is refused instead of\nbeing redirected to another destination.\n\n.board syntax (also accepted via HODEI_BOARDS_ASSOCIATION_FILE, a\npersonal per-user association file with the same syntax that takes\nprecedence over .board):\n  version = 1\n  [board]\n  instance = \"hodei.example\"\n  tenant = \"acme\"\n  project = \"boards\"\n  [repository]\n  name = \"org/mono\"        (path identity, or url = \"<full remote URL>\")\nFlat `key: value` lines are also accepted. The declared repository\nidentity must match a configured remote (org/mono matches a remote\nending in /org/mono); with no matching remote the association is\nrejected whole and the checkout resolves as a local project.\n\nPersonal descriptor (HDB-68): without HODEI_BOARDS_ASSOCIATION_FILE,\neach user\'s own descriptor is loaded from\n$XDG_CONFIG_HOME/hodei/boards/instances/<instance>/tenants/<tenant>/<project>.board\n(derived from the committed scope; a local alias of the instance from\n$XDG_CONFIG_HOME/hodei/boards/instances.toml, e.g. prod = \"hodei.example\",\nis tried after the canonical directory). It uses the same syntax,\nmay set this user\'s tenant/source, and never overrides the\nrepository binding. Per-account preferences live beside it as\npreferences.toml. Base directories follow XDG_CONFIG_HOME,\nXDG_DATA_HOME, XDG_STATE_HOME, XDG_CACHE_HOME and XDG_RUNTIME_DIR\nwith native fallbacks (~/.config, ~/.local/share, ~/.local/state,\n~/.cache; runtime only when XDG_RUNTIME_DIR is set). Descriptors\ndeclare scope only: credential keys (token, password, api_key, ...)\nare rejected, and credentials are read from the system secret store\n(service hodei-boards, account <instance>/<tenant>/<project>).\n\nAn invalid committed .board, personal descriptor or alias registry\n(or one of unknown version) is reported per candidate with its\norigin and does not alter the previous link: resolution falls back\nto the next source and still exits 0. Only an env-named personal\nassociation that is missing or invalid exits 1.\n\nOptions:\n  --cwd <path>   Directory to resolve from (overrides BACKLOG_CWD)\n  --json         Versioned JSON explanation\n  --plain        Plain text explanation (default)\n  -h, --help     Display this help\n\nExit 0 when a project resolves or candidates are ambiguous (both are\nreported); exit 1 when no project encloses the directory or the\nenv-named personal association is invalid.\n\nActive project (--active, HDB-384): resolution by precedence — explicit\nselection, session binding, linked Git worktree, nearest enclosing\nroot, saved preference — reporting the winning identity (catalog HRN\nwhen catalogued) and the reason (motivo) of every candidate in text\nand JSON. Two homonym clones tying for one explicit name are reported\nas ambiguous with both identities; nothing is selected by list order.\nAn explicit selection contrary to the session bound with\n`context bind-session` selects nothing until `context detach-session`\nnames the detach explicitly. A catalogued project whose directory is\nmissing still resolves here (status missing) but is refused by writes. If a discovery walk reaches its directory bound, the explanation\ncarries `truncated: true` in JSON (`discoveryTruncated: true` in plain\ntext) and warns that the candidate list may be incomplete.\n\nOptions with --active:\n  --active                 Active-project resolution instead of the\n                           ancestor/association explanation above\n  --project <name|path>    Explicit selection: catalog HRN, alias or\n                           slug, visible name of a discovered clone,\n                           or an exact root path (contains a separator\n                           or is an existing directory)\n  --session <id>           Session whose binding participates\n                           (default: $HODEI_BOARDS_SESSION)\n  --discover-under <path>  Also discover projects below this root,\n                           read-only and without following symbolic\n                           links out of it (repeatable)\n\nWith --active, exit 0 whenever an explanation is produced — including\nambiguous and session-conflict documents, which carry the verdict;\nexit 1 on an unknown explicit selection or an unreadable personal\ncatalog.\n";

/// Renders one resolution explanation in plain text.
fn render_resolution_explain_plain(
    explanation: &hodei_boards_backlog::project::ProjectResolutionExplanation,
) -> String {
    let mut out = String::new();
    out.push_str("Context resolution\n");
    out.push_str(&format!("start: {}\n", explanation.start));
    if explanation.ambiguous {
        out.push_str("ambiguous: true\n");
        out.push_str("origin: none (explicit selection required)\n");
    } else if let Some(origin) = &explanation.origin {
        out.push_str(&format!("origin: {origin}\n"));
        out.push_str(&format!(
            "instance: {}\n",
            explanation.instance.as_deref().unwrap_or("-")
        ));
        out.push_str(&format!(
            "tenant: {}\n",
            explanation.tenant.as_deref().unwrap_or("-")
        ));
        out.push_str(&format!(
            "project: {}\n",
            explanation.project.as_deref().unwrap_or("-")
        ));
        out.push_str(&format!(
            "source: {}\n",
            explanation.source.as_deref().unwrap_or("-")
        ));
        out.push_str(&format!(
            "selected: {}\n",
            explanation.selected_root.as_deref().unwrap_or("-")
        ));
    }
    if !explanation.candidates.is_empty() {
        out.push_str("candidates:\n");
        for candidate in &explanation.candidates {
            out.push_str(&format!(
                "  - root: {} origin: {} instance: {} tenant: {} project: {} source: {} selected: {}\n",
                candidate.root,
                candidate.origin,
                candidate.instance,
                candidate.tenant,
                candidate.project,
                candidate.source,
                candidate.selected
            ));
            let repository = &candidate.repository;
            out.push_str(&format!(
                "    repository: {} remotes: {} declaredRepository: {} repositoryMatches: {}\n",
                repository.root.as_deref().unwrap_or("-"),
                if repository.remotes.is_empty() {
                    "-".to_string()
                } else {
                    repository
                        .remotes
                        .iter()
                        .map(|remote| format!("{}={}", remote.name, remote.url))
                        .collect::<Vec<_>>()
                        .join(", ")
                },
                repository.declared_repository.as_deref().unwrap_or("-"),
                match repository.repository_matches {
                    Some(true) => "true",
                    Some(false) => "false",
                    None => "-",
                }
            ));
            out.push_str(&format!(
                "    checkout: gitDir: {} commonDir: {} branch: {} detached: {} backlog: {}\n",
                candidate
                    .checkout
                    .git_dir
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "-".to_string()),
                candidate
                    .checkout
                    .common_dir
                    .as_ref()
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "-".to_string()),
                candidate.checkout.branch.as_deref().unwrap_or("-"),
                candidate.checkout.detached,
                candidate.backlog_path
            ));
            if candidate.association_rejected {
                out.push_str(&format!(
                    "    associationRejected: {}\n",
                    candidate.rejection_reason.as_deref().unwrap_or("rejected")
                ));
            }
            if let Some(descriptor) = &candidate.personal_descriptor_path {
                out.push_str(&format!("    personalDescriptor: {descriptor}\n"));
            }
            if let Some(preferences) = &candidate.personal_preferences_path {
                out.push_str(&format!("    personalPreferences: {preferences}\n"));
            }
        }
    }
    out
}

/// Runs `context explain`: report resolution without opening for writing.
fn run_context_explain(args: &[String]) -> ExitCode {
    let mut json_output = false;
    let mut cwd_option: Option<String> = None;
    let mut active = false;
    let mut project_option: Option<String> = None;
    let mut session_option: Option<String> = None;
    let mut discover_under: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        match name {
            "-h" | "--help" => return print_help(CONTEXT_EXPLAIN_HELP),
            "--json" => json_output = true,
            "--plain" => json_output = false,
            "--cwd" => {
                let value = match inline_value {
                    Some(value) => value,
                    None => match next_value(args, &mut index, "--cwd") {
                        Ok(value) => value,
                        Err(code) => return code,
                    },
                };
                cwd_option = Some(value);
            }
            "--active" => active = true,
            "--project" | "--session" | "--discover-under" => {
                let value = match inline_value {
                    Some(value) => value,
                    None => match next_value(args, &mut index, name) {
                        Ok(value) => value,
                        Err(code) => return code,
                    },
                };
                match name {
                    "--project" => project_option = Some(value),
                    "--session" => session_option = Some(value),
                    _ => discover_under.push(value),
                }
            }
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => {
                return fail(&format!("error: unexpected argument '{positional}'"));
            }
        }
        index += 1;
    }
    if !active
        && (project_option.is_some() || session_option.is_some() || !discover_under.is_empty())
    {
        return fail("error: --project, --session and --discover-under require --active");
    }
    let start = match resolve_runtime_cwd(cwd_option.as_deref()) {
        Ok(start) => start,
        Err(error) => return fail(&error.to_string()),
    };
    if active {
        return run_context_explain_active(
            &start,
            project_option.as_deref(),
            session_option.as_deref(),
            &discover_under,
            json_output,
        );
    }
    let explanation = match hodei_boards_backlog::project::explain_project_resolution(&start) {
        Ok(explanation) => explanation,
        Err(error) => return fail(&error.to_string()),
    };
    if explanation.candidates.is_empty() {
        if json_output {
            match serde_json::to_string_pretty(&explanation) {
                Ok(json) => println!("{json}"),
                Err(_) => println!("No Backlog.md project found."),
            }
        }
        return fail("No Backlog.md project found. Run `backlog init` to initialize.");
    }
    if json_output {
        match serde_json::to_string_pretty(&explanation) {
            Ok(json) => println!("{json}"),
            Err(error) => return fail(&format!("error: cannot serialize explanation: {error}")),
        }
    } else {
        print!("{}", render_resolution_explain_plain(&explanation));
    }
    ExitCode::SUCCESS
}

fn render_active_project_plain(
    explanation: &hodei_boards_backlog::workspace::ActiveProjectExplanation,
) -> String {
    use hodei_boards_backlog::workspace::PathStatus;
    let mut out = String::new();
    out.push_str("Active project resolution\n");
    out.push_str(&format!("start: {}\n", explanation.start));
    if explanation.truncated {
        out.push_str("discoveryTruncated: true\n");
    }
    if let Some(conflict) = &explanation.conflict {
        out.push_str("conflict: true\n");
        out.push_str("origin: none (session detach required)\n");
        out.push_str(&format!(
            "session: {} bound to {}\n",
            conflict.session,
            conflict.session_identity.label()
        ));
        out.push_str(&format!(
            "explicit: {}\n",
            conflict.explicit_identity.label()
        ));
        out.push_str(&format!("message: {}\n", conflict.message));
    } else if explanation.ambiguous {
        out.push_str("ambiguous: true\n");
        out.push_str("origin: none (explicit selection required)\n");
    } else if let Some(selected) = &explanation.selected {
        out.push_str(&format!(
            "origin: {}\n",
            explanation.source.map(|s| s.to_string()).unwrap_or_else(|| "-".to_string())
        ));
        out.push_str(&format!("selected: {}\n", selected.label()));
        out.push_str(&format!("project: {}\n", selected.display_name));
        out.push_str(&format!(
            "root: {}\n",
            selected.root.as_deref().unwrap_or("-")
        ));
        out.push_str(&format!(
            "catalogHrn: {}\n",
            selected.catalog_hrn.as_deref().unwrap_or("-")
        ));
        out.push_str(&format!(
            "pathStatus: {}\n",
            match selected.path_status {
                Some(PathStatus::Present) => "present",
                Some(PathStatus::Missing) => "missing",
                None => "-",
            }
        ));
    } else {
        out.push_str("origin: none\n");
    }
    if !explanation.candidates.is_empty() {
        out.push_str("candidates:\n");
        for candidate in &explanation.candidates {
            let identity = &candidate.identity;
            out.push_str(&format!(
                "  - root: {} name: {} source: {} selected: {} status: {}\n",
                identity.root.as_deref().unwrap_or("-"),
                identity.display_name,
                candidate.source,
                candidate.selected,
                match identity.path_status {
                    Some(PathStatus::Present) => "present",
                    Some(PathStatus::Missing) => "missing",
                    None => "-",
                }
            ));
            out.push_str(&format!("    reason: {}\n", candidate.reason));
            if let Some(hrn) = &identity.catalog_hrn {
                out.push_str(&format!("    catalogHrn: {hrn}\n"));
            }
            if let Some(slug) = &identity.catalog_slug {
                out.push_str(&format!("    slug: {slug}\n"));
            }
        }
    }
    if explanation.truncated {
        out.push_str(
            "warning: project discovery was truncated; the candidate list may be incomplete\n",
        );
    }
    out
}

fn active_explicit_ref(
    start: &std::path::Path,
    value: &str,
) -> hodei_boards_backlog::workspace::ExplicitProjectRef {
    use hodei_boards_backlog::workspace::ExplicitProjectRef;
    let path = std::path::Path::new(value);
    if value.contains('/') || value.contains('\\') || path.is_dir() {
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            start.join(path)
        };
        ExplicitProjectRef::Root(absolute)
    } else {
        ExplicitProjectRef::Name(value.to_string())
    }
}

fn active_request(
    start: &std::path::Path,
    project: Option<&str>,
    session: Option<&str>,
    discover_under: &[String],
) -> hodei_boards_backlog::workspace::ActiveProjectRequest {
    use hodei_boards_backlog::workspace::ActiveProjectRequest;
    let mut request = ActiveProjectRequest::new(start);
    if let Some(value) = project {
        request.explicit = Some(active_explicit_ref(start, value));
    }
    let session_id = session
        .map(str::to_string)
        .or_else(|| {
            std::env::var(hodei_boards_backlog::workspace::ACTIVE_SESSION_ENV)
                .ok()
                .filter(|value| !value.trim().is_empty())
        });
    if let Some(session_id) = session_id {
        request = request.with_session(session_id);
    }
    for root in discover_under {
        let path = std::path::Path::new(root);
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            start.join(path)
        };
        request = request.with_search_root(absolute);
    }
    request
}

const GROUP_HELP: &str = "Usage: hodei-boards group <command> [options]\n\nManage project groups in the personal catalog and query projects by project, group or space (HDB-404). Groups relate projects of one workspace; they own no tasks and grant no permission.\n\nCommands:\n  create --workspace <hrn|alias> --name <name> [--json]\n  list [--workspace <hrn|alias>] [--json]\n  add --group <hrn> --project <hrn|alias|slug> [--json]\n  remove --group <hrn> --project <hrn|alias|slug> [--json]\n  delete --group <hrn> [--json]\n  projects [--project <hrn|alias|slug>] [--group <hrn>] [--workspace <hrn|alias>] [--offset <n>] [--limit <n>] [--json]\n\nOptions:\n  --json        Versioned JSON result\n  -h, --help    Display this help\n\nThe projects query intersects every filter with the catalogued projects (local owner mode) in one paginated pass and reports missing sources; a partial result never enables bulk writes. Operating without a group needs no filter: `group projects` lists every catalogued project. Paging is by offset over the catalog loaded by each invocation, with no snapshot token between invocations: a catalog change between pages can duplicate or omit entries.\n";

struct GroupOptions {
    json: bool,
    values: std::collections::HashMap<String, Vec<String>>,
}

impl GroupOptions {
    fn first(&self, name: &str) -> Option<&str> {
        self.values
            .get(name)
            .and_then(|values| values.first())
            .map(String::as_str)
    }

    fn all(&self, name: &str) -> Vec<&str> {
        self.values
            .get(name)
            .map(|values| values.iter().map(String::as_str).collect())
            .unwrap_or_default()
    }
}

fn parse_group_options(args: &[String]) -> Result<GroupOptions, ExitCode> {
    let mut json = false;
    let mut values: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        match name {
            "-h" | "--help" => return Err(print_help(GROUP_HELP)),
            "--json" => json = true,
            "--workspace" | "--name" | "--group" | "--project" | "--offset" | "--limit" => {
                let value = match inline_value {
                    Some(value) => value,
                    None => next_value(args, &mut index, name)?,
                };
                values.entry(name.to_string()).or_default().push(value);
            }
            other if other.starts_with('-') => {
                return Err(fail(&format!("error: unknown option '{other}'")));
            }
            positional => {
                return Err(fail(&format!("error: unexpected argument '{positional}'")));
            }
        }
        index += 1;
    }
    Ok(GroupOptions { json, values })
}

fn parse_group_usize(
    options: &GroupOptions,
    name: &str,
    default: usize,
) -> Result<usize, ExitCode> {
    match options.first(name) {
        None => Ok(default),
        Some(value) => value.parse::<usize>().map_err(|_| {
            fail(&format!(
                "error: invalid value {value:?} for {name}: expected a non-negative integer"
            ))
        }),
    }
}

fn group_entry_json(group: &hodei_boards_backlog::workspace::GroupEntry) -> serde_json::Value {
    serde_json::json!({
        "hrn": group.hrn.canonical(),
        "workspace": group.workspace_hrn.canonical(),
        "members": group.members.iter().map(|member| member.canonical()).collect::<Vec<_>>(),
    })
}

fn print_group_json(document: &serde_json::Value) -> ExitCode {
    match serde_json::to_string_pretty(document) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(&format!("error: cannot serialize result: {error}")),
    }
}

fn save_group_catalog(
    dirs: &hodei_boards_backlog::workspace::BoardsDirs,
    catalog: &hodei_boards_backlog::workspace::LocalCatalog,
) -> Result<PathBuf, ExitCode> {
    catalog.save(dirs).map_err(|error| fail(&error.to_string()))
}

/// Runs `group ...`: project-group management and scoped project
/// queries over the personal catalog (HDB-404). Mutations persist
/// through the catalog save path; reads never write.
fn run_group(args: &[String]) -> ExitCode {
    use hodei_boards_backlog::workspace::ScopedProjectQuery;

    let Some(command) = args.first().map(String::as_str) else {
        print!("{GROUP_HELP}");
        return ExitCode::SUCCESS;
    };
    if matches!(command, "-h" | "--help" | "help") {
        return print_help(GROUP_HELP);
    }
    let options = match parse_group_options(&args[1..]) {
        Ok(options) => options,
        Err(code) => return code,
    };
    let (dirs, mut catalog) = match load_active_catalog_and_dirs() {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    match command {
        "create" => {
            let Some(workspace_ref) = options.first("--workspace") else {
                return fail("error: --workspace <hrn|alias> is required");
            };
            let Some(name) = options.first("--name") else {
                return fail("error: --name <name> is required");
            };
            let Some(workspace) = catalog.resolve_workspace(workspace_ref) else {
                return fail(&format!("error: no catalogued workspace {workspace_ref:?}"));
            };
            let group = match catalog.create_group(&workspace.hrn, name) {
                Ok(group) => group,
                Err(error) => return fail(&error.to_string()),
            };
            let path = match save_group_catalog(&dirs, &catalog) {
                Ok(path) => path,
                Err(code) => return code,
            };
            if options.json {
                print_group_json(&serde_json::json!({
                    "schemaVersion": 1,
                    "group": group_entry_json(&group),
                    "catalogFile": path.display().to_string(),
                }))
            } else {
                println!(
                    "Group {} created in workspace {} (0 members).\ncatalog: {}",
                    group.hrn.canonical(),
                    group.workspace_hrn.canonical(),
                    path.display()
                );
                ExitCode::SUCCESS
            }
        }
        "list" => {
            let groups = match options.first("--workspace") {
                Some(workspace_ref) => {
                    let Some(workspace) = catalog.resolve_workspace(workspace_ref) else {
                        return fail(&format!("error: no catalogued workspace {workspace_ref:?}"));
                    };
                    catalog.groups_in_workspace(&workspace.hrn)
                }
                None => catalog.groups(),
            };
            if options.json {
                print_group_json(&serde_json::json!({
                    "schemaVersion": 1,
                    "groups": groups.iter().map(group_entry_json).collect::<Vec<_>>(),
                }))
            } else if groups.is_empty() {
                println!("No groups in the personal catalog.");
                ExitCode::SUCCESS
            } else {
                for group in &groups {
                    println!(
                        "{} workspace={} members={}",
                        group.hrn.canonical(),
                        group.workspace_hrn.canonical(),
                        group.members.len()
                    );
                }
                ExitCode::SUCCESS
            }
        }
        "add" | "remove" => {
            let Some(group_ref) = options.first("--group") else {
                return fail("error: --group <hrn> is required");
            };
            let Some(project_ref) = options.first("--project") else {
                return fail("error: --project <hrn|alias|slug> is required");
            };
            let Some(group) = catalog.resolve_group(group_ref) else {
                return fail(&format!("error: no catalogued group {group_ref:?}"));
            };
            let Some(project) = catalog.resolve_project(project_ref) else {
                return fail(&format!("error: no catalogued project {project_ref:?}"));
            };
            let already_member = group.members.contains(&project.hrn);
            let updated = if command == "add" {
                catalog.add_group_member(&group.hrn, &project.hrn)
            } else {
                catalog.remove_group_member(&group.hrn, &project.hrn)
            };
            let updated = match updated {
                Ok(group) => group,
                Err(error) => return fail(&error.to_string()),
            };
            let path = match save_group_catalog(&dirs, &catalog) {
                Ok(path) => path,
                Err(code) => return code,
            };
            if options.json {
                let mut document = serde_json::json!({
                    "schemaVersion": 1,
                    "group": group_entry_json(&updated),
                    "catalogFile": path.display().to_string(),
                });
                if command == "add" {
                    document["added"] = serde_json::json!(!already_member);
                }
                print_group_json(&document)
            } else if command == "add" && already_member {
                println!(
                    "Project {} is already a member of group {}.",
                    project.hrn.canonical(),
                    group.hrn.canonical()
                );
                ExitCode::SUCCESS
            } else if command == "add" {
                println!(
                    "Project {} added to group {} ({} members).",
                    project.hrn.canonical(),
                    group.hrn.canonical(),
                    updated.members.len()
                );
                ExitCode::SUCCESS
            } else {
                println!(
                    "Project {} removed from group {} ({} members).",
                    project.hrn.canonical(),
                    group.hrn.canonical(),
                    updated.members.len()
                );
                ExitCode::SUCCESS
            }
        }
        "delete" => {
            let Some(group_ref) = options.first("--group") else {
                return fail("error: --group <hrn> is required");
            };
            let Some(group) = catalog.resolve_group(group_ref) else {
                return fail(&format!("error: no catalogued group {group_ref:?}"));
            };
            let deleted = match catalog.delete_group(&group.hrn) {
                Ok(group) => group,
                Err(error) => return fail(&error.to_string()),
            };
            let path = match save_group_catalog(&dirs, &catalog) {
                Ok(path) => path,
                Err(code) => return code,
            };
            if options.json {
                print_group_json(&serde_json::json!({
                    "schemaVersion": 1,
                    "deleted": group_entry_json(&deleted),
                    "catalogFile": path.display().to_string(),
                }))
            } else {
                println!(
                    "Group {} deleted; its member projects are untouched.\ncatalog: {}",
                    deleted.hrn.canonical(),
                    path.display()
                );
                ExitCode::SUCCESS
            }
        }
        "projects" => {
            // Goldfish F1 (HDB-404): a reference with HRN shape
            // already entered the core query, where an unknown
            // HRN is a missing source in a partial result. A
            // non-HRN reference that resolves to nothing (0
            // visible-name candidates) must take the same path:
            // a missing source with the rest returned, never a
            // hard failure hiding it. A visible name shared by
            // 2+ projects is ambiguous, not unknown, and keeps
            // failing typed: it never resolves silently.
            let mut query = ScopedProjectQuery::default();
            let mut unresolved: Vec<String> = Vec::new();
            for value in options.all("--project") {
                match catalog.resolve_project(value) {
                    Some(entry) => query.project_hrns.push(entry.hrn),
                    None => match hodei_hrn::Hrn::parse(value) {
                        Ok(hrn) => query.project_hrns.push(hrn),
                        Err(_) => {
                            let candidates = catalog.project_name_candidates(value);
                            if candidates.len() >= 2 {
                                let named = candidates
                                    .iter()
                                    .map(|entry| entry.hrn.canonical())
                                    .collect::<Vec<_>>()
                                    .join(", ");
                                return fail(&format!(
                                    "error: project reference {value:?} is ambiguous: it is the visible name of {} catalogued projects ({named}); use an exact HRN, alias or slug",
                                    candidates.len()
                                ));
                            }
                            unresolved.push(format!("project:{value}"));
                        }
                    },
                }
            }
            for value in options.all("--group") {
                match catalog.resolve_group(value) {
                    Some(entry) => query.group_hrns.push(entry.hrn),
                    None => match hodei_hrn::Hrn::parse(value) {
                        Ok(hrn) => query.group_hrns.push(hrn),
                        Err(_) => unresolved.push(format!("group:{value}")),
                    },
                }
            }
            for value in options.all("--workspace") {
                match catalog.resolve_workspace(value) {
                    Some(entry) => query.workspace_hrns.push(entry.hrn),
                    None => match hodei_hrn::Hrn::parse(value) {
                        Ok(hrn) => query.workspace_hrns.push(hrn),
                        Err(_) => unresolved.push(format!("workspace:{value}")),
                    },
                }
            }
            let offset = match parse_group_usize(&options, "--offset", 0) {
                Ok(value) => value,
                Err(code) => return code,
            };
            let limit = match parse_group_usize(&options, "--limit", 50) {
                Ok(value) => value,
                Err(code) => return code,
            };
            let authorized: Vec<hodei_hrn::Hrn> = catalog
                .projects()
                .iter()
                .map(|entry| entry.hrn.clone())
                .collect();
            let mut page = match catalog.query_projects_scoped(&query, &authorized, offset, limit) {
                Ok(page) => page,
                Err(error) => return fail(&error.to_string()),
            };
            if !unresolved.is_empty() {
                let query_empty = query.project_hrns.is_empty()
                    && query.group_hrns.is_empty()
                    && query.workspace_hrns.is_empty();
                if query_empty {
                    // Every supplied filter was an unresolved
                    // non-HRN reference: the core empty query
                    // would otherwise list every project. The
                    // honest result is empty and partial.
                    page.projects.clear();
                    page.total = 0;
                }
                let mut missing: std::collections::BTreeSet<String> =
                    page.missing_sources.iter().cloned().collect();
                missing.extend(unresolved);
                page.missing_sources = missing.into_iter().collect();
            }
            let partial = page.is_partial();
            let allows_bulk_write = page.allows_bulk_write();
            if options.json {
                let next_offset = if offset + page.projects.len() < page.total {
                    Some(offset + page.projects.len())
                } else {
                    None
                };
                print_group_json(&serde_json::json!({
                    "schemaVersion": 1,
                    "projects": page.projects.iter().map(|entry| serde_json::json!({
                        "hrn": entry.hrn.canonical(),
                        "workspace": entry.workspace_hrn.canonical(),
                        "slug": entry.slug,
                        "alias": entry.alias,
                        "status": serde_json::to_value(entry.status).unwrap_or(serde_json::Value::Null),
                    })).collect::<Vec<_>>(),
                    "total": page.total,
                    "offset": page.offset,
                    "limit": page.limit,
                    "nextOffset": next_offset,
                    "missingSources": page.missing_sources,
                    "partial": partial,
                    "allowsBulkWrite": allows_bulk_write,
                }))
            } else {
                if page.projects.is_empty() {
                    println!("No catalogued projects match.");
                }
                for entry in &page.projects {
                    match &entry.alias {
                        Some(alias) => println!(
                            "{} slug={} workspace={} alias={}",
                            entry.hrn.canonical(),
                            entry.slug,
                            entry.workspace_hrn.canonical(),
                            alias
                        ),
                        None => println!(
                            "{} slug={} workspace={}",
                            entry.hrn.canonical(),
                            entry.slug,
                            entry.workspace_hrn.canonical()
                        ),
                    }
                }
                if partial {
                    println!(
                        "Partial coverage: missing sources: {}. Bulk writes are not enabled on this result.",
                        page.missing_sources.join(", ")
                    );
                }
                ExitCode::SUCCESS
            }
        }
        other => fail(&format!(
            "error: unknown group command '{other}'\n\n{GROUP_HELP}"
        )),
    }
}

fn load_active_catalog_and_dirs(
) -> Result<
    (
        hodei_boards_backlog::workspace::BoardsDirs,
        hodei_boards_backlog::workspace::LocalCatalog,
    ),
    ExitCode,
> {
    let dirs = hodei_boards_backlog::workspace::app_dirs()
        .map_err(|error| fail(&error.to_string()))?;
    let catalog = hodei_boards_backlog::workspace::LocalCatalog::load(&dirs)
        .map_err(|error| fail(&error.to_string()))?;
    Ok((dirs, catalog))
}

/// Runs `context explain --active`: active-project resolution
/// (HDB-384) without opening anything for writing.
fn run_context_explain_active(
    start: &std::path::Path,
    project: Option<&str>,
    session: Option<&str>,
    discover_under: &[String],
    json_output: bool,
) -> ExitCode {
    let (dirs, catalog) = match load_active_catalog_and_dirs() {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    let request = active_request(start, project, session, discover_under);
    let explanation =
        match hodei_boards_backlog::workspace::explain_active_project(&dirs, &catalog, &request) {
            Ok(explanation) => explanation,
            Err(error) => return fail(&error.to_string()),
        };
    let empty = explanation.selected.is_none()
        && explanation.candidates.is_empty()
        && !explanation.ambiguous
        && explanation.conflict.is_none();
    if json_output {
        match serde_json::to_string_pretty(&explanation) {
            Ok(json) => println!("{json}"),
            Err(error) => return fail(&format!("error: cannot serialize explanation: {error}")),
        }
    } else if !empty || explanation.truncated {
        print!("{}", render_active_project_plain(&explanation));
    }
    if empty {
        return fail("No Backlog.md project found. Run `backlog init` to initialize.");
    }
    ExitCode::SUCCESS
}

const CONTEXT_BIND_SESSION_HELP: &str = "Usage: hodei-boards context bind-session --session <id> --project <name|path> [options]\n\nBind a session explicitly to one project (HDB-384), resolved by the\nactive-project precedence: catalog HRN, alias or slug, visible name of\ndiscovered clones, or an exact root path. Binding records the project\nidentity for `$HODEI_BOARDS_SESSION` resolutions; it never binds\nimplicitly, and a later contrary explicit selection stays blocked\nuntil `context detach-session` detaches this session explicitly.\n\nOptions:\n  --session <id>     Session identifier to bind (required)\n  --project <value>  Project to bind: catalog name or exact root (required)\n  --cwd <path>       Directory to resolve from (overrides BACKLOG_CWD)\n  --json             Versioned JSON result\n  --plain            Plain text result (default)\n  -h, --help         Display this help\n\nExit 0 when the session is bound; exit 1 on an unknown project, an\ninvalid session id, or an unreadable personal catalog.\n";

fn run_context_bind_session(args: &[String]) -> ExitCode {
    let mut json_output = false;
    let mut cwd_option: Option<String> = None;
    let mut session_option: Option<String> = None;
    let mut project_option: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        match name {
            "-h" | "--help" => return print_help(CONTEXT_BIND_SESSION_HELP),
            "--json" => json_output = true,
            "--plain" => json_output = false,
            "--cwd" | "--session" | "--project" => {
                let value = match inline_value {
                    Some(value) => value,
                    None => match next_value(args, &mut index, name) {
                        Ok(value) => value,
                        Err(code) => return code,
                    },
                };
                match name {
                    "--cwd" => cwd_option = Some(value),
                    "--session" => session_option = Some(value),
                    _ => project_option = Some(value),
                }
            }
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => {
                return fail(&format!("error: unexpected argument '{positional}'"));
            }
        }
        index += 1;
    }
    let (Some(session_id), Some(project)) = (session_option, project_option) else {
        return fail("error: --session and --project are required");
    };
    let start = match resolve_runtime_cwd(cwd_option.as_deref()) {
        Ok(start) => start,
        Err(error) => return fail(&error.to_string()),
    };
    let (dirs, catalog) = match load_active_catalog_and_dirs() {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    let request = active_request(&start, Some(&project), None, &[]);
    let identity =
        match hodei_boards_backlog::workspace::resolve_active_project(&dirs, &catalog, &request) {
            Ok(identity) => identity,
            Err(error) => return fail(&error.to_string()),
        };
    match hodei_boards_backlog::workspace::bind_session_project(&dirs, &session_id, &identity) {
        Ok(path) => {
            if json_output {
                let document = serde_json::json!({
                    "schemaVersion": 1,
                    "session": session_id,
                    "bound": true,
                    "project": serde_json::to_value(&identity).unwrap_or(serde_json::Value::Null),
                    "bindingFile": path.display().to_string(),
                });
                match serde_json::to_string_pretty(&document) {
                    Ok(json) => println!("{json}"),
                    Err(error) => {
                        return fail(&format!("error: cannot serialize result: {error}"))
                    }
                }
            } else {
                println!(
                    "Session '{session_id}' bound to project {}.",
                    identity.label()
                );
                println!("binding: {}", path.display());
            }
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.to_string()),
    }
}

const CONTEXT_DETACH_SESSION_HELP: &str = "Usage: hodei-boards context detach-session --session <id> [options]\n\nDetach a session from its bound project explicitly (HDB-384).\nDetachment is never implicit: changing directory or selecting another\nproject never detaches, and a selection contrary to the bound session\nstays blocked until this command runs. Detaching an unbound session\nreports detached=false and still exits 0.\n\nOptions:\n  --session <id>   Session identifier to detach (required)\n  --json           Versioned JSON result\n  --plain          Plain text result (default)\n  -h, --help       Display this help\n\nExit 0 when the session was detached or was not bound; exit 1 on an\ninvalid session id.\n";

fn stored_project_label(project: &hodei_boards_backlog::workspace::StoredProjectRef) -> String {
    match (&project.hrn, &project.root) {
        (Some(hrn), _) => format!("{} ({hrn})", project.display_name),
        (None, Some(root)) => format!("{} ({})", project.display_name, root.display()),
        (None, None) => project.display_name.clone(),
    }
}

fn run_context_detach_session(args: &[String]) -> ExitCode {
    let mut json_output = false;
    let mut session_option: Option<String> = None;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        match name {
            "-h" | "--help" => return print_help(CONTEXT_DETACH_SESSION_HELP),
            "--json" => json_output = true,
            "--plain" => json_output = false,
            "--session" => {
                let value = match inline_value {
                    Some(value) => value,
                    None => match next_value(args, &mut index, name) {
                        Ok(value) => value,
                        Err(code) => return code,
                    },
                };
                session_option = Some(value);
            }
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => {
                return fail(&format!("error: unexpected argument '{positional}'"));
            }
        }
        index += 1;
    }
    let Some(session_id) = session_option else {
        return fail("error: --session is required");
    };
    let dirs = match hodei_boards_backlog::workspace::app_dirs() {
        Ok(dirs) => dirs,
        Err(error) => return fail(&error.to_string()),
    };
    match hodei_boards_backlog::workspace::detach_session_project(&dirs, &session_id) {
        Ok(previous) => {
            if json_output {
                let document = match &previous {
                    Some(binding) => serde_json::json!({
                        "schemaVersion": 1,
                        "session": session_id,
                        "detached": true,
                        "project": {
                            "displayName": binding.project.display_name,
                            "catalogHrn": binding.project.hrn,
                            "root": binding.project.root.as_ref().map(|p| p.display().to_string()),
                        },
                    }),
                    None => serde_json::json!({
                        "schemaVersion": 1,
                        "session": session_id,
                        "detached": false,
                        "project": null,
                    }),
                };
                match serde_json::to_string_pretty(&document) {
                    Ok(json) => println!("{json}"),
                    Err(error) => {
                        return fail(&format!("error: cannot serialize result: {error}"))
                    }
                }
            } else {
                match &previous {
                    Some(binding) => println!(
                        "Session '{session_id}' detached from project {}.",
                        stored_project_label(&binding.project)
                    ),
                    None => println!("Session '{session_id}' was not bound to any project."),
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.to_string()),
    }
}

const CAPABILITIES_HELP: &str = "Usage: hodei-boards capabilities discover [options]\n       hodei-boards capabilities describe <id> [options]\n       hodei-boards capabilities llms|schema [options]\n       hodei-boards discover [options]          (alias of capabilities discover)\n       hodei-boards describe <id> [options]     (alias of capabilities describe)\n\nDiscover and describe the versioned capability catalog (HDB-89 / DIST-API1):\nwhat the CLI, MCP and WebMCP surfaces can do, with each capability's input,\noutput, permission, effects, offline availability and idempotency, plus\nthe annotations (readOnlyHint, destructiveHint, idempotentHint) every MCP\nand WebMCP tool publishes. Mutating MCP tools accept one optional\n`idempotency_key` argument and mutating `task`, `doc` and `decision`\ncommands one `--idempotency-key <key>`: repeating the call with the same\nkey and content replays the original result without repeating effects,\nand reusing the key with different content is a typed conflict.\n`llms` prints llms.txt generated from this catalog and `schema` prints\nthe full capability schema document; both committed files are generated\nby those commands and a test fails when either drifts from the catalog.\nDiscovery is progressive: `discover` lists only the capabilities available\nto the requesting actor, surface and catalog version. `describe` answers\nwith a three-way verdict that never conflates the two failures:\nabsent (status absent: unknown id, no handler on that surface, or an\nunsupported version) is not denied (status denied: the capability exists\nbut the actor's profile or presented permission does not allow it).\nIn hosted mode the local surfaces refuse records, so discovery there\nreports every known capability as denied by the hosted profile.\n\nOptions:\n  --actor <name>        Declared actor the discovery is for (echoed back)\n  --permission <perm>   Permission the actor presents: read or write\n                        (default: the full local set, read and write)\n  --surface <surface>   Only capabilities handled on this surface:\n                        cli, mcp or webmcp (default: any)\n  --version <n>         Requested catalog version (default: current, 1)\n  --json                Print the versioned document as JSON\n  --plain               Print the plain-text rendering (default)\n  -h, --help            Display this help\n\nExit 0 when discovery answers (an unsupported version answers with an\nempty list and versionStatus unsupported) or when describe finds the\ncapability available. Describe exits 1 on absent and on denied; the\nJSON/plain document still carries the verdict and its reason.\n";

/// Runs `capabilities discover|describe` (aliases `discover` and
/// `describe` route here): report the versioned catalog for one
/// actor, surface and version without touching any record.
fn run_capabilities(args: &[String]) -> ExitCode {
    let Some(verb) = args.first() else {
        return print_help(CAPABILITIES_HELP);
    };
    if matches!(verb.as_str(), "-h" | "--help" | "help") {
        return print_help(CAPABILITIES_HELP);
    }
    if matches!(verb.as_str(), "llms" | "schema") {
        for arg in &args[1..] {
            match arg.as_str() {
                "-h" | "--help" => return print_help(CAPABILITIES_HELP),
                "--plain" | "--json" => {}
                other => {
                    return fail(&format!(
                        "error: unknown option '{other}' for capabilities {verb}\nRun 'hodei-boards capabilities --help' to see available options."
                    ));
                }
            }
        }
        if verb == "llms" {
            print!("{}", crate::capabilities::render_llms_txt());
        } else {
            print!("{}", crate::capabilities::render_capabilities_schema());
        }
        return ExitCode::SUCCESS;
    }
    if !matches!(verb.as_str(), "discover" | "describe") {
        return fail(&format!(
            "error: unknown command '{verb}' for capabilities\nRun 'hodei-boards capabilities --help' to see available commands."
        ));
    }
    let is_describe = verb == "describe";
    let mut request =
        crate::capabilities::DiscoveryRequest::new(crate::capabilities::current_profile());
    let mut json_output = false;
    let mut plain_output = false;
    let mut capability_id: Option<String> = None;
    let mut index = 1usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let take_value = |label: &str, index: &mut usize| -> Result<String, ExitCode> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            *index += 1;
            match args.get(*index) {
                Some(value) if !value.starts_with('-') => Ok(value.clone()),
                _ => Err(fail(&format!("error: option '{label}' argument missing"))),
            }
        };
        match name {
            "-h" | "--help" => return print_help(CAPABILITIES_HELP),
            "--json" => json_output = true,
            "--plain" => plain_output = true,
            "--actor" => match take_value("--actor", &mut index) {
                Ok(value) => request.actor = Some(value),
                Err(code) => return code,
            },
            "--permission" => match take_value("--permission", &mut index) {
                Ok(value) => match crate::capabilities::Permission::parse(&value) {
                    Some(permission) => request.presented = Some(permission),
                    None => {
                        return fail(&format!(
                            "error: --permission must be 'read' or 'write', got '{value}'"
                        ));
                    }
                },
                Err(code) => return code,
            },
            "--surface" => match take_value("--surface", &mut index) {
                Ok(value) => match crate::capabilities::Surface::parse(&value) {
                    Some(surface) => request.surface = Some(surface),
                    None => {
                        return fail(&format!(
                            "error: --surface must be 'cli', 'mcp' or 'webmcp', got '{value}'"
                        ));
                    }
                },
                Err(code) => return code,
            },
            "--version" => match take_value("--version", &mut index) {
                Ok(value) => match value.trim().parse::<u32>() {
                    Ok(parsed) => request.version = parsed,
                    Err(_) => return fail("error: --version must be a non-negative integer"),
                },
                Err(code) => return code,
            },
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => {
                if !is_describe {
                    return fail(&format!("error: unexpected argument '{positional}'"));
                }
                if capability_id.is_some() {
                    return fail(&format!("error: unexpected argument '{positional}'"));
                }
                capability_id = Some(positional.to_string());
            }
        }
        index += 1;
    }
    if json_output && plain_output {
        return fail("--json cannot be combined with --plain.");
    }
    if is_describe {
        let Some(id) = capability_id else {
            return fail("error: missing required argument 'capabilityId'");
        };
        let description = crate::capabilities::describe(&id, &request);
        if json_output {
            match serde_json::to_string_pretty(&description.document) {
                Ok(json) => println!("{json}"),
                Err(error) => {
                    return fail(&format!("error: cannot serialize description: {error}"));
                }
            }
        } else {
            print!(
                "{}",
                crate::capabilities::render_describe_plain(&description.document)
            );
        }
        return match description.status {
            crate::capabilities::DescribeStatus::Available => ExitCode::SUCCESS,
            _ => ExitCode::from(1),
        };
    }
    let document = crate::capabilities::discover(&request);
    if json_output {
        match serde_json::to_string_pretty(&document) {
            Ok(json) => println!("{json}"),
            Err(error) => return fail(&format!("error: cannot serialize discovery: {error}")),
        }
    } else {
        print!("{}", crate::capabilities::render_discover_plain(&document));
    }
    ExitCode::SUCCESS
}

const CONTEXT_BOOTSTRAP_HELP: &str = "Usage: hodei-boards context bootstrap [options]\n\nCompose the agent bootstrap for this checkout (HDB-87 / DIST-AG2): the effective tenant, project, repository and task references, applicable configuration revisions, and authorized skill references with verdicts, under one explicit budget. References only: nothing is written, no skill or instruction body is copied into the repository, and nothing is installed. A local rule can only narrow permissions: the effective set is the serving profile intersected with --permission, so asking for a write skill under a read ceiling answers denied, an unknown skill answers absent, and an unsupported catalog version answers incompatible-version. Whatever the budget omits is declared in the document, never cut silently. This is the same composition the MCP context_bootstrap tool returns.\n\nOptions:\n  --task <id>            Reference one task capsule by versioned reference\n  --budget <bytes>       Explicit budget in the declared unit (default 16384)\n  --permission <perm>    Permission ceiling presented: read or write (default: full local set)\n  --version <n>          Requested catalog version (default: current)\n  --skill <id>           Ask about one skill reference (repeatable)\n  --json                 Print the versioned document as JSON\n  --plain                Print the plain-text rendering (default)\n  -h, --help             Display this help\n\nExit 0 when the bootstrap answers, including denied, absent or incompatible skill verdicts. Exit 1 on an unknown task, malformed options, or BUDGET_INSUFFICIENT with the exact minimum budget.\n";

/// Runs `context bootstrap`: compose scope, configuration
/// references, skill verdicts and an optional task reference
/// (HDB-87). Shares the adapter with MCP, so both surfaces
/// resolve the same effective scope from the same checkout.
fn run_context_bootstrap(args: &[String]) -> ExitCode {
    let mut task_id: Option<String> = None;
    let mut budget: Option<u32> = None;
    let mut presented: Option<crate::capabilities::Permission> = None;
    let mut catalog_version: Option<u32> = None;
    let mut requested_skill_ids: Vec<String> = Vec::new();
    let mut json_output = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let take_value = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            *index += 1;
            match args.get(*index) {
                Some(value) if !value.starts_with("--") => Ok(value.clone()),
                _ => Err(format!("error: option '{label}' argument missing")),
            }
        };
        match name {
            "-h" | "--help" => return print_help(CONTEXT_BOOTSTRAP_HELP),
            "--json" => json_output = true,
            "--plain" => json_output = false,
            "--task" => match take_value("--task", &mut index) {
                Ok(value) if task_id.is_none() => task_id = Some(value),
                Ok(_) => return fail("error: option '--task' may only be given once"),
                Err(message) => return fail(&message),
            },
            "--budget" => match take_value("--budget", &mut index) {
                Ok(value) if budget.is_none() => match value.trim().parse::<u32>() {
                    Ok(parsed) => budget = Some(parsed),
                    Err(_) => return fail("error: --budget must be a non-negative integer"),
                },
                Ok(_) => return fail("error: option '--budget' may only be given once"),
                Err(message) => return fail(&message),
            },
            "--permission" => match take_value("--permission", &mut index) {
                Ok(value) if presented.is_none() => {
                    match crate::capabilities::Permission::parse(&value) {
                        Some(parsed) => presented = Some(parsed),
                        None => {
                            return fail("error: --permission must be 'read' or 'write'");
                        }
                    }
                }
                Ok(_) => return fail("error: option '--permission' may only be given once"),
                Err(message) => return fail(&message),
            },
            "--version" => match take_value("--version", &mut index) {
                Ok(value) if catalog_version.is_none() => match value.trim().parse::<u32>() {
                    Ok(parsed) => catalog_version = Some(parsed),
                    Err(_) => return fail("error: --version must be a non-negative integer"),
                },
                Ok(_) => return fail("error: option '--version' may only be given once"),
                Err(message) => return fail(&message),
            },
            "--skill" => match take_value("--skill", &mut index) {
                Ok(value) => requested_skill_ids.push(value),
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => {
                return fail(&format!("error: unexpected argument '{positional}'"));
            }
        }
        index += 1;
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let mut params =
        crate::task_context::BootstrapRequestParams::new(crate::task_claims::claim_now());
    params.task_id = task_id;
    params.budget = budget.unwrap_or(hodei_boards_core::DEFAULT_BUDGET_BYTES);
    params.presented = presented;
    params.catalog_version = catalog_version.unwrap_or(crate::capabilities::CATALOG_SCHEMA_VERSION);
    params.requested_skill_ids = requested_skill_ids;
    match crate::task_context::build_bootstrap_local(
        &project,
        crate::capabilities::Surface::Cli,
        &params,
    ) {
        Ok(bootstrap) => {
            if json_output {
                match serde_json::to_string_pretty(&bootstrap) {
                    Ok(json) => println!("{json}"),
                    Err(error) => {
                        return fail(&format!("error: cannot serialize bootstrap: {error}"));
                    }
                }
            } else {
                print!(
                    "{}",
                    crate::task_context::render_plain_bootstrap(&bootstrap)
                );
            }
            ExitCode::SUCCESS
        }
        Err(error) => {
            if let Some(document) = crate::task_context::bootstrap_error_document(&error) {
                if json_output {
                    match serde_json::to_string_pretty(&document) {
                        Ok(json) => println!("{json}"),
                        Err(_) => println!("{}", document.message),
                    }
                } else {
                    println!("error: {}", document.code);
                    println!("message: {}", document.message);
                    if let Some(minimum) = document.minimum_budget {
                        println!("minimumBudget: {minimum}");
                    }
                    if let Some(unit) = &document.unit {
                        println!("unit: {unit}");
                    }
                    if let Some(counter) = &document.counter {
                        println!("counter: {counter}");
                    }
                    if let Some(requested) = document.requested_budget {
                        println!("requestedBudget: {requested}");
                    }
                }
                return ExitCode::from(1);
            }
            fail(&format!("error: {error}"))
        }
    }
}

fn run_context(args: &[String]) -> ExitCode {
    if args.first().is_some_and(|first| first == "explain") {
        return run_context_explain(&args[1..]);
    }
    if args.first().is_some_and(|first| first == "bind-session") {
        return run_context_bind_session(&args[1..]);
    }
    if args.first().is_some_and(|first| first == "detach-session") {
        return run_context_detach_session(&args[1..]);
    }
    if args.first().is_some_and(|first| first == "bootstrap") {
        return run_context_bootstrap(&args[1..]);
    }
    let mut task_id: Option<String> = None;
    let mut budget: u32 = hodei_boards_core::DEFAULT_BUDGET_BYTES;
    let mut checkpoint_path: Option<String> = None;
    let mut save_checkpoint: Option<String> = None;
    let mut max_age: i64 = hodei_boards_core::DEFAULT_CHECKPOINT_MAX_AGE_SECS;
    let mut json_output = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let take_value = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            *index += 1;
            match args.get(*index) {
                Some(value) if !value.starts_with("--") => Ok(value.clone()),
                _ => Err(format!("error: option '{label}' argument missing")),
            }
        };
        match name {
            "-h" | "--help" => return print_help(CONTEXT_HELP),
            "--json" => json_output = true,
            "--plain" => json_output = false,
            "--budget" => match take_value("--budget", &mut index) {
                Ok(value) => match value.trim().parse::<u32>() {
                    Ok(parsed) => budget = parsed,
                    Err(_) => return fail("error: --budget must be a non-negative integer"),
                },
                Err(message) => return fail(&message),
            },
            "--max-age" => match take_value("--max-age", &mut index) {
                Ok(value) => match value.trim().parse::<i64>() {
                    Ok(parsed) if parsed > 0 => max_age = parsed,
                    _ => return fail("error: --max-age must be a positive integer"),
                },
                Err(message) => return fail(&message),
            },
            "--checkpoint" | "--since" => match take_value(name, &mut index) {
                Ok(value) => {
                    if checkpoint_path
                        .as_deref()
                        .is_some_and(|existing| existing != value)
                    {
                        return fail("error: --checkpoint and --since must name the same file");
                    }
                    checkpoint_path = Some(value);
                }
                Err(message) => return fail(&message),
            },
            "--save-checkpoint" => match take_value("--save-checkpoint", &mut index) {
                Ok(value) => save_checkpoint = Some(value),
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => {
                if task_id.is_some() {
                    return fail(&format!("error: unexpected argument '{positional}'"));
                }
                task_id = Some(positional.to_string());
            }
        }
        index += 1;
    }
    let Some(task_id) = task_id else {
        return fail("error: missing required argument 'taskId'");
    };
    let checkpoint = match checkpoint_path {
        Some(path) => match fs::read_to_string(&path) {
            Ok(content) => {
                match serde_json::from_str::<hodei_boards_core::ContextCheckpoint>(&content) {
                    Ok(checkpoint) => Some(checkpoint),
                    Err(_) => {
                        return fail(
                            "error: CHECKPOINT_REJECTED: checkpoint document is malformed",
                        );
                    }
                }
            }
            Err(error) => {
                return fail(&format!("error: cannot read checkpoint {path}: {error}"));
            }
        },
        None => None,
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let mut request =
        crate::task_context::ContextRequestParams::new(task_id, crate::task_claims::claim_now());
    request.budget = budget;
    request.checkpoint = checkpoint;
    request.max_checkpoint_age_secs = max_age;
    let capsule = match crate::task_context::build_local(&project, &request) {
        Ok(capsule) => capsule,
        Err(error) => {
            if let Some(document) = crate::task_context::error_document(&error) {
                if json_output {
                    match serde_json::to_string_pretty(&document) {
                        Ok(json) => println!("{json}"),
                        Err(_) => println!("{}", document.message),
                    }
                } else {
                    println!("error: {}", document.code);
                    println!("message: {}", document.message);
                    if let Some(hrn) = &document.task_hrn {
                        println!("task: {hrn}");
                    }
                    if let Some(minimum) = document.minimum_budget {
                        println!("minimumBudget: {minimum}");
                    }
                    if let Some(unit) = &document.unit {
                        println!("unit: {unit}");
                    }
                    if let Some(counter) = &document.counter {
                        println!("counter: {counter}");
                    }
                    if let Some(requested) = document.requested_budget {
                        println!("requestedBudget: {requested}");
                    }
                    if !document.authorized_references.is_empty() {
                        println!("authorizedReferences:");
                        for reference in &document.authorized_references {
                            let target = reference
                                .hrn
                                .clone()
                                .or_else(|| reference.locator.clone())
                                .unwrap_or_default();
                            println!("  - {}: {}", reference.kind, target);
                        }
                    }
                }
                return ExitCode::from(1);
            }
            return fail(&format!("error: {error}"));
        }
    };
    if let Some(path) = save_checkpoint {
        match serde_json::to_string_pretty(&capsule.checkpoint) {
            Ok(json) => {
                if let Err(error) = fs::write(&path, format!("{json}\n")) {
                    return fail(&format!("error: cannot write checkpoint {path}: {error}"));
                }
            }
            Err(error) => return fail(&format!("error: cannot serialize checkpoint: {error}")),
        }
    }
    if json_output {
        match serde_json::to_string_pretty(&capsule) {
            Ok(json) => println!("{json}"),
            Err(error) => return fail(&format!("error: cannot serialize capsule: {error}")),
        }
    } else {
        print!("{}", crate::task_context::render_plain(&capsule));
    }
    ExitCode::SUCCESS
}

const WORK_HELP: &str = "Usage: hodei-boards work <command> [options]\\n\\nWork experience (HDB-39): your own work with tenant/project/source\\nclear, saved queries, authorized deep links and the context,\\nevidence and eligibility panels — the same services agents use.\\n\\nCommands:\\n  my-work --actor <name> [filters]  Tasks assigned to the actor or claimed by them (--tui terminal view)\\n  saved-queries save <id> --actor <name> --title <text> [filters]\\n                                    Save a query with its filters and current scope\\n  saved-queries list              List saved query definitions\\n  saved-queries execute <id> --actor <name>\\n                                    Run a saved query over authorized data only\\n  saved-queries delete <id>       Delete a saved query definition\\n  open <deep-link> --actor <name> Authorize and open a boards:// link at open time\\n  panels <id> [--actor <name>]    Context, eligibility and evidence panels\\n  sources                         Visible sources and their sync state\\n  shell --actor <name>            Scope, counts, saved queries and sources\\n  projects --actor <name> [--source <root>] (repeatable)\\n                                    My Work in parallel: one lane per project with\\n                                    repository and independent Git/Boards states\\n  projects open <stable-key> --actor <name> [--source <root>]\\n                                    Open one task pinned to its authorized\\n                                    destination (homonym-safe key)\\n\\nFilters: --status <s> (repeatable), --assignee <n>, --label <l>,\\n--milestone <m>, --text <t>, --without-assignee (only tasks with no assignee).\nUse --plain or --json for output.\\n";

#[derive(Debug, Default)]
struct WorkOptions {
    actor: Option<String>,
    title: Option<String>,
    status: Vec<String>,
    assignee: Option<String>,
    without_assignee_only: bool,
    label: Option<String>,
    milestone: Option<String>,
    text: Option<String>,
    source: Vec<String>,
    json: bool,
    tui: bool,
    positionals: Vec<String>,
}

fn parse_work_options(args: &[String]) -> Result<WorkOptions, String> {
    let mut options = WorkOptions::default();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut take = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = &inline {
                return Ok(value.clone());
            }
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or_else(|| format!("error: option '{label}' argument missing"))
        };
        match name {
            "--json" => options.json = true,
            "--plain" => options.json = false,
            "--tui" => options.tui = true,
            "--actor" => options.actor = Some(take("--actor", &mut index)?),
            "--title" => options.title = Some(take("--title", &mut index)?),
            "--status" => options.status.push(take("--status", &mut index)?),
            "--assignee" => options.assignee = Some(take("--assignee", &mut index)?),
            "--without-assignee" => options.without_assignee_only = true,
            "--label" => options.label = Some(take("--label", &mut index)?),
            "--milestone" => options.milestone = Some(take("--milestone", &mut index)?),
            "--text" => options.text = Some(take("--text", &mut index)?),
            "--source" => options.source.push(take("--source", &mut index)?),
            other if other.starts_with('-') => {
                return Err(format!("error: unknown option '{other}'"));
            }
            positional => options.positionals.push(positional.to_string()),
        }
        index += 1;
    }
    Ok(options)
}

/// Explicit `--source` roots (repeatable) for the parallel view;
/// without them the current project is the only lane.
fn work_project_roots(
    project: &hodei_boards_backlog::project::ProjectContext,
    options: &WorkOptions,
) -> Vec<std::path::PathBuf> {
    if options.source.is_empty() {
        vec![project.root.clone()]
    } else {
        options
            .source
            .iter()
            .map(std::path::PathBuf::from)
            .collect()
    }
}

fn work_filter(options: &WorkOptions) -> hodei_boards_core::WorkFilter {
    hodei_boards_core::WorkFilter {
        statuses: options.status.clone(),
        assignee: options.assignee.clone(),
        without_assignee_only: options.without_assignee_only,
        label: options.label.clone(),
        milestone: options.milestone.clone(),
        text: options.text.clone(),
        ..Default::default()
    }
}

fn work_error_exit(error: crate::work_experience::WorkError) -> ExitCode {
    match error {
        crate::work_experience::WorkError::NotFound => fail("error: task not found"),
        other => fail(&format!("error: {other}")),
    }
}

fn print_work_json<T: serde::Serialize>(value: &T) -> ExitCode {
    match serde_json::to_string_pretty(value) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(&format!("error: cannot serialize work output: {error}")),
    }
}

fn render_work_items_plain(items: &[crate::work_experience::WorkItemOut]) -> String {
    let mut out = String::new();
    if items.is_empty() {
        out.push_str("No items.\n");
        return out;
    }
    for entry in items {
        let item = &entry.item;
        out.push_str(&format!(
            "- {} [{}] {} claim:{}",
            item.task_id,
            item.roles.join(", "),
            item.title,
            item.claim_role.state
        ));
        if let Some(holder) = &item.claim_role.holder_subject {
            out.push_str(&format!(" ({holder})"));
        }
        if let Some(agent) = &item.agent_execution {
            out.push_str(&format!(" agent-execution:{}", agent.reference));
        }
        out.push_str(&format!("\n  link: {}\n", entry.deep_link));
    }
    out
}

fn require_actor(options: &WorkOptions) -> Result<String, ExitCode> {
    options
        .actor
        .clone()
        .filter(|actor| !actor.trim().is_empty())
        .ok_or_else(|| fail("error: --actor <name> is required for this work command"))
}

fn run_work(args: &[String]) -> ExitCode {
    let Some(command) = args.first() else {
        return print_help(WORK_HELP);
    };
    if matches!(command.as_str(), "-h" | "--help") {
        return print_help(WORK_HELP);
    }
    let rest = &args[1..];
    let options = match parse_work_options(rest) {
        Ok(options) => options,
        Err(message) => return fail(&message),
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    match command.as_str() {
        "my-work" => {
            let actor = match require_actor(&options) {
                Ok(actor) => actor,
                Err(code) => return code,
            };
            if options.tui {
                if !crate::tui::interactive_terminal() {
                    return fail("error: --tui requires an interactive terminal");
                }
                return match crate::tui::run_my_work(project, actor) {
                    Ok(()) => ExitCode::SUCCESS,
                    Err(message) => fail(&format!("error: {message}")),
                };
            }
            match crate::work_experience::my_work_local(&project, &actor, &work_filter(&options)) {
                Ok(report) => {
                    if options.json {
                        print_work_json(&report)
                    } else {
                        print!("{}", crate::work_experience::render_my_work_plain(&report));
                        ExitCode::SUCCESS
                    }
                }
                Err(error) => work_error_exit(error),
            }
        }
        "projects" => {
            // Parallel projects (HDB-95): `projects open <key>` pins
            // the detail to its authorized destination; bare
            // `projects` lists one lane per --source root (default:
            // the current project).
            let actor = match require_actor(&options) {
                Ok(actor) => actor,
                Err(code) => return code,
            };
            let roots = work_project_roots(&project, &options);
            let filter = work_filter(&options);
            if options.positionals.first().map(String::as_str) == Some("open") {
                let Some(key) = options.positionals.get(1) else {
                    return fail("error: missing required argument 'stableKey'");
                };
                return match crate::work_experience::open_parallel_detail_local(
                    &roots, &actor, &filter, key,
                ) {
                    Ok(task) => {
                        if options.json {
                            print_work_json(&task)
                        } else {
                            let mut out = format!("key: {}\n", task.stable_key);
                            out.push_str(&format!("label: {}\n", task.accessible_label));
                            out.push_str(&format!(
                                "scope {}/{}/{}\n",
                                task.item.scope.account,
                                task.item.scope.project_id.as_deref().unwrap_or("-"),
                                task.item.scope.source_id
                            ));
                            out.push_str(&format!(
                                "- {} [{}] {} claim:{}\n",
                                task.item.task_id,
                                task.item.roles.join(", "),
                                task.item.title,
                                task.item.claim_role.state
                            ));
                            if let Some(session) = &task.session {
                                out.push_str(&format!("session: {session}\n"));
                            }
                            if let Some(worktree) = &task.worktree {
                                out.push_str(&format!("worktree: {worktree}\n"));
                            }
                            out.push_str(&format!("link: {}\n", task.deep_link));
                            print!("{out}");
                            ExitCode::SUCCESS
                        }
                    }
                    Err(error) => work_error_exit(error),
                };
            }
            match crate::work_experience::parallel_work_local(&roots, &actor, &filter) {
                Ok(view) => {
                    if options.json {
                        print_work_json(&view)
                    } else {
                        print!("{}", crate::work_experience::render_parallel_plain(&view));
                        ExitCode::SUCCESS
                    }
                }
                Err(error) => work_error_exit(error),
            }
        }
        "saved-queries" => run_work_saved_queries(&project, &options),
        "open" => {
            let Some(link) = options.positionals.first() else {
                return fail("error: missing required argument 'deepLink'");
            };
            let actor = match require_actor(&options) {
                Ok(actor) => actor,
                Err(code) => return code,
            };
            let roots = work_project_roots(&project, &options);
            match crate::work_experience::open_deep_link_parallel_local(&roots, link, &actor) {
                Ok(opened) => {
                    if options.json {
                        print_work_json(&opened)
                    } else {
                        println!("link: {}", opened.link.format());
                        print!(
                            "{}",
                            render_work_items_plain(std::slice::from_ref(&opened.item))
                        );
                        ExitCode::SUCCESS
                    }
                }
                Err(error) => work_error_exit(error),
            }
        }
        "panels" => {
            let Some(task_id) = options.positionals.first() else {
                return fail("error: missing required argument 'taskId'");
            };
            match crate::work_experience::panels_local(&project, task_id, options.actor.as_deref())
            {
                Ok(panels) => {
                    if options.json {
                        print_work_json(&panels)
                    } else {
                        println!(
                            "Task {} scope {}/{}/{}",
                            panels.task_id,
                            panels.scope.account,
                            panels.scope.project_id.as_deref().unwrap_or("-"),
                            panels.scope.source_id
                        );
                        for (label, meta) in [
                            ("context", &panels.context.meta),
                            ("eligibility", &panels.eligibility.meta),
                            ("evidence", &panels.evidence.meta),
                        ] {
                            println!(
                                "{label}: source={} status={} revision={} ({})",
                                meta.source,
                                meta.status,
                                meta.revision.as_deref().unwrap_or("-"),
                                meta.coverage
                            );
                        }
                        println!(
                            "eligibility: {} freshness={} causes={}",
                            panels.eligibility.section.verdict,
                            panels.eligibility.section.freshness,
                            panels.eligibility.section.causes.len()
                        );
                        println!(
                            "evidence criteria: {} (historical {})",
                            panels.evidence.section.criteria.len(),
                            panels.evidence.section.historical.len()
                        );
                        ExitCode::SUCCESS
                    }
                }
                Err(error) => work_error_exit(error),
            }
        }
        "sources" => {
            let sources = crate::work_experience::sources_local(&project);
            if options.json {
                print_work_json(&serde_json::json!({ "sources": sources }))
            } else {
                for source in &sources {
                    println!(
                        "{} visible={} manageable={} editable={} sync={} revision={}",
                        source.source_id,
                        source.visible,
                        source.manageable,
                        source.editable,
                        source.sync.status,
                        source.sync.revision.as_deref().unwrap_or("-")
                    );
                }
                ExitCode::SUCCESS
            }
        }
        "shell" => {
            let actor = match require_actor(&options) {
                Ok(actor) => actor,
                Err(code) => return code,
            };
            match crate::work_experience::shell_local(&project, &actor) {
                Ok(snapshot) => {
                    if options.json {
                        print_work_json(&snapshot)
                    } else {
                        println!(
                            "scope {}/{}/{} principal={} state={} myWork={} claims={}",
                            snapshot.scope.account,
                            snapshot.scope.project_id.as_deref().unwrap_or("-"),
                            snapshot.scope.source_id,
                            snapshot.principal,
                            snapshot.ui_state,
                            snapshot.my_work_count,
                            snapshot.claims_status
                        );
                        for query in &snapshot.saved_queries {
                            println!("saved-query: {} ({})", query.id, query.title);
                        }
                        for source in &snapshot.sources {
                            println!(
                                "source: {} visible={} manageable={} sync={}",
                                source.source_id,
                                source.visible,
                                source.manageable,
                                source.sync.status
                            );
                        }
                        ExitCode::SUCCESS
                    }
                }
                Err(error) => work_error_exit(error),
            }
        }
        other => fail(&format!(
            "error: unknown work command '{other}'\n{WORK_HELP}"
        )),
    }
}

fn run_work_saved_queries(project: &ProjectContext, options: &WorkOptions) -> ExitCode {
    let Some(subcommand) = options.positionals.first() else {
        return print_help(WORK_HELP);
    };
    match subcommand.as_str() {
        "save" => {
            let Some(id) = options.positionals.get(1) else {
                return fail("error: missing required argument 'id'");
            };
            let actor = match require_actor(options) {
                Ok(actor) => actor,
                Err(code) => return code,
            };
            if options.assignee.is_some() && options.without_assignee_only {
                return fail("error: --without-assignee cannot be combined with --assignee.");
            }
            let title = options.title.clone().unwrap_or_else(|| id.clone());
            match crate::work_experience::save_query_local(
                project,
                id,
                &title,
                &actor,
                work_filter(options),
            ) {
                Ok(query) => {
                    if options.json {
                        print_work_json(&query)
                    } else {
                        println!(
                            "saved {} ({}) scope {}/{}/{}",
                            query.id,
                            query.title,
                            query.scope.account,
                            query.scope.project_id.as_deref().unwrap_or("-"),
                            query.scope.source_id
                        );
                        ExitCode::SUCCESS
                    }
                }
                Err(error) => work_error_exit(error),
            }
        }
        "list" => match crate::work_experience::list_saved_queries_local(project) {
            Ok(queries) => {
                if options.json {
                    print_work_json(&serde_json::json!({ "savedQueries": queries }))
                } else {
                    if queries.is_empty() {
                        println!("No saved queries.");
                    }
                    for query in &queries {
                        println!(
                            "{} owner={} scope={}/{}/{} title={}",
                            query.id,
                            query.owner,
                            query.scope.account,
                            query.scope.project_id.as_deref().unwrap_or("-"),
                            query.scope.source_id,
                            query.title
                        );
                    }
                    ExitCode::SUCCESS
                }
            }
            Err(error) => work_error_exit(error),
        },
        "execute" => {
            let Some(id) = options.positionals.get(1) else {
                return fail("error: missing required argument 'id'");
            };
            let actor = match require_actor(options) {
                Ok(actor) => actor,
                Err(code) => return code,
            };
            match crate::work_experience::execute_saved_query_local(project, id, &actor) {
                Ok(execution) => {
                    if options.json {
                        print_work_json(&execution)
                    } else {
                        println!(
                            "query {} scopeMatches={} claims={}",
                            execution.query.id, execution.scope_matches, execution.claims_status
                        );
                        print!("{}", render_work_items_plain(&execution.items));
                        ExitCode::SUCCESS
                    }
                }
                Err(error) => work_error_exit(error),
            }
        }
        "delete" => {
            let Some(id) = options.positionals.get(1) else {
                return fail("error: missing required argument 'id'");
            };
            match crate::work_experience::SavedQueryStore::for_project(project).delete(id) {
                Ok(true) => {
                    println!("deleted {id}");
                    ExitCode::SUCCESS
                }
                Ok(false) => fail("error: task not found"),
                Err(error) => work_error_exit(error),
            }
        }
        other => fail(&format!("error: unknown saved-queries command '{other}'")),
    }
}

fn resolve_task_local(project: &ProjectContext, id: &str) -> Result<Task, String> {
    let all = load_all_tasks(project).map_err(|error| error.to_string())?;
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    match resolve_task_strict(&all, id, &prefix) {
        TaskResolution::Found(task) => Ok(task.clone()),
        TaskResolution::Ambiguous(candidates) => Err(MutationError::Ambiguous {
            id: canonical_task_id(id, &prefix),
            candidates: candidates
                .iter()
                .filter_map(|task| task.file_path.as_ref())
                .map(|path| path.display().to_string())
                .collect(),
        }
        .to_string()),
        TaskResolution::Invalid | TaskResolution::NotFound => {
            match resolve_task_for_view(project, &all, id) {
                Err(error) => Err(error.to_string()),
                Ok(Some(task)) => Ok(task),
                Ok(None) => Err(format!(
                    "Task {id} not found. Task lookups read only the local working copy; use 'backlog browser' to see tasks from other branches."
                )),
            }
        }
    }
}

const PLAN_HELP: &str = "Usage: hodei-boards plan <command> [options]\n\nPlanning by team and iteration (HDB-40 / UX-02) without imposing a\nprocess: optional team, work type and iteration live only in the\nportable `hodei.planning` extension block of each task (EXT-01\nv1). A Kanban project with no planning fields works unchanged;\nassigning fields rewrites only those lines. Views use the\nproject's configured statuses and the same authorized scope as\n`work`; no capacity, story points or individual productivity is\ncomputed or estimated.\n\nCommands:\n  iteration <name> [filters]  Tasks of one iteration grouped by configured\n                              status (pending, and completed for the\n                              terminal status)\n  backlog [filters]           Every task grouped by iteration, with\n                              unassigned work shown separately\n  hierarchy <id>              Native parent/children hierarchy apart\n                              from direct dependencies and dependents\n  assign <id> [options]       Set or clear team/workType/iteration of one\n                              task (only the extension lines change)\n  move-iteration <new> --task <id>... [--apply]\n                              Bulk iteration change. Without --apply it\n                              only previews, task by task; with --apply\n                              each task is applied or kept as a conflict\n                              with its reason, and re-running is\n                              idempotent for moved tasks\n\nOptions:\n  --team <name> / --clear-team          Planning team filter or assignment\n  --work-type <type> / --clear-work-type  Planning work type likewise\n  --iteration <name> / --clear-iteration  Planning iteration likewise\n  --status <s> (repeatable), --assignee <n>, --label <l>, --milestone <m>,\n  --text <t>, --unassigned              View filters (same clauses as work)\n  --task <id> (repeatable), --tasks <id,id>  Tasks of a bulk move\n  --apply / --preview           Apply a bulk move, or preview it (default)\n  --plain / --json              Plain text (default) or versioned JSON\n  -h, --help\n\nExit 1 on malformed input, circular parent/dependency links in a\nview, archived assignment targets and refused patches (unknown\nextension versions, flow-style planning). A bulk report lists\nconflicts per task instead of failing the whole operation.\n";

#[derive(Debug, Default)]
struct PlanOptions {
    json: bool,
    team: Option<String>,
    work_type: Option<String>,
    iteration: Option<String>,
    clear_team: bool,
    clear_work_type: bool,
    clear_iteration: bool,
    unassigned: bool,
    apply: bool,
    preview: bool,
    tasks: Vec<String>,
    status: Vec<String>,
    assignee: Option<String>,
    label: Option<String>,
    milestone: Option<String>,
    text: Option<String>,
    positionals: Vec<String>,
}

fn parse_plan_options(args: &[String]) -> Result<PlanOptions, String> {
    let mut options = PlanOptions::default();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut take = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = &inline {
                return Ok(value.clone());
            }
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or_else(|| format!("error: option '{label}' argument missing"))
        };
        match name {
            "--json" => options.json = true,
            "--plain" => options.json = false,
            "--apply" => options.apply = true,
            "--preview" => options.preview = true,
            "--unassigned" => options.unassigned = true,
            "--clear-team" => options.clear_team = true,
            "--clear-work-type" => options.clear_work_type = true,
            "--clear-iteration" => options.clear_iteration = true,
            "--team" => options.team = Some(take("--team", &mut index)?),
            "--work-type" => options.work_type = Some(take("--work-type", &mut index)?),
            "--iteration" => options.iteration = Some(take("--iteration", &mut index)?),
            "--status" => options.status.push(take("--status", &mut index)?),
            "--assignee" => options.assignee = Some(take("--assignee", &mut index)?),
            "--label" => options.label = Some(take("--label", &mut index)?),
            "--milestone" => options.milestone = Some(take("--milestone", &mut index)?),
            "--text" => options.text = Some(take("--text", &mut index)?),
            "--task" => options.tasks.push(take("--task", &mut index)?),
            "--tasks" => {
                let raw = take("--tasks", &mut index)?;
                options.tasks.extend(
                    raw.split(',')
                        .map(|part| part.trim().to_string())
                        .filter(|part| !part.is_empty()),
                );
            }
            other if other.starts_with('-') => {
                return Err(format!("error: unknown option '{other}'"));
            }
            positional => options.positionals.push(positional.to_string()),
        }
        index += 1;
    }
    Ok(options)
}

fn plan_filter(options: &PlanOptions) -> hodei_boards_core::WorkFilter {
    hodei_boards_core::WorkFilter {
        statuses: options.status.clone(),
        assignee: options.assignee.clone(),
        label: options.label.clone(),
        milestone: options.milestone.clone(),
        text: options.text.clone(),
        team: options.team.clone(),
        work_type: options.work_type.clone(),
        iteration: options.iteration.clone(),
        unassigned_iteration_only: options.unassigned,
        without_assignee_only: false,
    }
}

fn render_planning_item_plain(item: &hodei_boards_core::PlanningItem) -> String {
    let mut details: Vec<String> = Vec::new();
    if let Some(team) = &item.team {
        details.push(format!("team:{team}"));
    }
    if let Some(work_type) = &item.work_type {
        details.push(format!("type:{work_type}"));
    }
    if let Some(iteration) = &item.iteration {
        details.push(format!("iteration:{iteration}"));
    }
    if item.planning_state != "known" {
        details.push(format!("planning:{}", item.planning_state));
    }
    if let Some(parent) = &item.parent_task_id {
        details.push(format!("parent:{parent}"));
    }
    if !item.children_task_ids.is_empty() {
        details.push(format!("children:{}", item.children_task_ids.join(",")));
    }
    for dependency in &item.dependencies {
        details.push(format!("dep:{}:{}", dependency.task_id, dependency.state));
    }
    let suffix = if details.is_empty() {
        String::new()
    } else {
        format!(" ({})", details.join(", "))
    };
    format!(
        "- {} [{}] {}{}\n",
        item.task_id, item.status, item.title, suffix
    )
}

fn render_planning_view_plain(view: &hodei_boards_core::PlanningView) -> String {
    let mut out = format!(
        "Plan {} scope {}/{}/{}\n",
        if view.mode == "iteration" {
            format!("iteration '{}'", view.iteration.as_deref().unwrap_or("-"))
        } else {
            "backlog".to_string()
        },
        view.scope.account,
        view.scope.project_id.as_deref().unwrap_or("-"),
        view.scope.source_id
    );
    out.push_str(&format!(
        "configured statuses: [{}]; terminal: {}\n",
        view.configured_statuses.join(", "),
        view.terminal_status
            .as_deref()
            .unwrap_or("(none configured)")
    ));
    out.push_str(&format!("grouping: {}\n", view.grouping_explanation));
    for entry in &view.groups {
        out.push_str(&format!(
            "\n{} ({}): {}\n",
            entry.key, entry.class, entry.item_count
        ));
        out.push_str(&format!("  {}\n", entry.explanation));
        for item in &entry.items {
            out.push_str("  ");
            out.push_str(&render_planning_item_plain(item));
        }
    }
    out.push_str(&format!(
        "\ntotal: {}; absent data (never estimated): {}\n",
        view.total_items,
        view.absent_data.join(", ")
    ));
    out
}

fn render_hierarchy_plain(view: &hodei_boards_core::HierarchyView) -> String {
    let mut out = format!(
        "Hierarchy {} scope {}/{}/{}\n",
        view.task_id,
        view.scope.account,
        view.scope.project_id.as_deref().unwrap_or("-"),
        view.scope.source_id
    );
    out.push_str(&format!(
        "parent: {}\n",
        view.parent_task_id.as_deref().unwrap_or("(none)")
    ));
    out.push_str(&format!("ancestors: {}\n", view.ancestors.join(", ")));
    out.push_str(&format!(
        "children: {}\n",
        view.children_task_ids.join(", ")
    ));
    out.push_str(&format!("descendants: {}\n", view.descendants.join(", ")));
    if view.dependencies.is_empty() {
        out.push_str("dependencies: (none)\n");
    } else {
        for dependency in &view.dependencies {
            out.push_str(&format!(
                "dependency: {} ({})\n",
                dependency.task_id, dependency.state
            ));
        }
    }
    out.push_str(&format!("dependents: {}\n", view.dependents.join(", ")));
    out.push_str(&format!("{}\n", view.explanation));
    out
}

fn render_assign_plain(report: &crate::work_experience::AssignPlanningReport) -> String {
    let format_fields = |fields: &hodei_boards_core::PlanningFields| {
        format!(
            "team={} workType={} iteration={}",
            fields.team.as_deref().unwrap_or("-"),
            fields.work_type.as_deref().unwrap_or("-"),
            fields.iteration.as_deref().unwrap_or("-")
        )
    };
    format!(
        "{} planning changed={}\n  before: {}\n  after: {}\n",
        report.task_id,
        if report.changed { "yes" } else { "no" },
        format_fields(&report.before),
        format_fields(&report.after)
    )
}

fn render_bulk_plain(report: &crate::work_experience::BulkIterationReport) -> String {
    let mut out = format!(
        "Bulk iteration change to '{}'{} scope {}/{}/{}\n",
        report.target_iteration,
        if report.preview_only {
            " (preview; nothing written)"
        } else {
            " (applied)"
        },
        report.scope.account,
        report.scope.project_id.as_deref().unwrap_or("-"),
        report.scope.source_id
    );
    for entry in &report.entries {
        let item = &entry.entry;
        out.push_str(&format!(
            "- {}: {} (iteration: {} -> {})",
            item.task_id,
            item.action,
            item.from_iteration.as_deref().unwrap_or("(none)"),
            item.to_iteration
        ));
        if let Some(reason) = &item.reason {
            out.push_str(&format!(" — {reason}"));
        }
        out.push('\n');
    }
    out
}

fn run_plan(args: &[String]) -> ExitCode {
    let Some(command) = args.first() else {
        return print_help(PLAN_HELP);
    };
    if matches!(command.as_str(), "-h" | "--help") {
        return print_help(PLAN_HELP);
    }
    let options = match parse_plan_options(&args[1..]) {
        Ok(options) => options,
        Err(message) => return fail(&message),
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    match command.as_str() {
        "iteration" => {
            let Some(name) = options.positionals.first() else {
                return fail("error: missing required argument 'iteration'");
            };
            if name.trim().is_empty() {
                return fail("error: iteration name must not be empty");
            }
            match crate::work_experience::planning_view_local(
                &project,
                Some(name),
                &plan_filter(&options),
            ) {
                Ok(view) => {
                    if options.json {
                        print_work_json(&view)
                    } else {
                        print!("{}", render_planning_view_plain(&view));
                        ExitCode::SUCCESS
                    }
                }
                Err(error) => work_error_exit(error),
            }
        }
        "backlog" => {
            match crate::work_experience::planning_view_local(
                &project,
                None,
                &plan_filter(&options),
            ) {
                Ok(view) => {
                    if options.json {
                        print_work_json(&view)
                    } else {
                        print!("{}", render_planning_view_plain(&view));
                        ExitCode::SUCCESS
                    }
                }
                Err(error) => work_error_exit(error),
            }
        }
        "hierarchy" => {
            let Some(task_id) = options.positionals.first() else {
                return fail("error: missing required argument 'taskId'");
            };
            match crate::work_experience::hierarchy_local(&project, task_id) {
                Ok(view) => {
                    if options.json {
                        print_work_json(&view)
                    } else {
                        print!("{}", render_hierarchy_plain(&view));
                        ExitCode::SUCCESS
                    }
                }
                Err(error) => work_error_exit(error),
            }
        }
        "assign" => {
            let Some(task_id) = options.positionals.first() else {
                return fail("error: missing required argument 'taskId'");
            };
            let mut patch = hodei_boards_backlog::extension::PlanningPatch::default();
            let mut touched = false;
            let mut assign_slot = |slot: &mut Option<Option<String>>,
                                   set_value: &Option<String>,
                                   clear: bool,
                                   touched: &mut bool|
             -> Result<(), String> {
                if set_value.is_some() && clear {
                    return Err(
                        "error: planning field given both a value and its clear flag".to_string(),
                    );
                }
                if let Some(value) = set_value {
                    *slot = Some(Some(value.clone()));
                    *touched = true;
                } else if clear {
                    *slot = Some(None);
                    *touched = true;
                }
                Ok(())
            };
            for (slot, set_value, clear) in [
                (&mut patch.team, &options.team, options.clear_team),
                (
                    &mut patch.work_type,
                    &options.work_type,
                    options.clear_work_type,
                ),
                (
                    &mut patch.iteration,
                    &options.iteration,
                    options.clear_iteration,
                ),
            ] {
                if let Err(message) = assign_slot(slot, set_value, clear, &mut touched) {
                    return fail(&message);
                }
            }
            if !touched {
                return fail(
                    "error: nothing to assign: pass --team, --work-type or --iteration (or a --clear-* flag)",
                );
            }
            match crate::work_experience::assign_planning_local(&project, task_id, &patch) {
                Ok(report) => {
                    if options.json {
                        print_work_json(&report)
                    } else {
                        print!("{}", render_assign_plain(&report));
                        ExitCode::SUCCESS
                    }
                }
                Err(error) => work_error_exit(error),
            }
        }
        "move-iteration" => {
            let Some(target) = options.positionals.first() else {
                return fail("error: missing required argument 'targetIteration'");
            };
            if options.apply && options.preview {
                return fail("error: --apply and --preview are mutually exclusive");
            }
            let mut ids = options.tasks.clone();
            ids.extend(options.positionals.iter().skip(1).cloned());
            if ids.is_empty() {
                return fail("error: at least one --task <id> is required for a bulk move");
            }
            match crate::work_experience::bulk_iteration_local(
                &project,
                &ids,
                target,
                options.apply,
            ) {
                Ok(report) => {
                    if options.json {
                        print_work_json(&report)
                    } else {
                        print!("{}", render_bulk_plain(&report));
                        ExitCode::SUCCESS
                    }
                }
                Err(error) => work_error_exit(error),
            }
        }
        other => fail(&format!(
            "error: unknown plan command '{other}'\n{PLAN_HELP}"
        )),
    }
}

const PORTFOLIO_HELP: &str = "Usage: hodei-boards portfolio <command> [options]\n\nMulti-project portfolio (HDB-41 / UX-03): one read-only list over\nauthorized sources keyed by account/source/project/task/\nincarnation, never by the bare task id, so two projects reusing\nthe same visible id keep distinct tasks. Blockers and\nunlockable results come from the native dependencies over each\nowning source plus portable global links; a shared descendant\nreached by several paths is counted once, and anything not\nvisible (withheld, down or stale source) is unknown, never\nresolved. There are no editable copies in the portfolio:\n`edit` routes to the owning source service and returns its\nreceipt and resulting revision. No graph database and no global\nscheduler are involved; rebuilding the derived index writes no\ntask byte.\n\nCommands:\n  list [filters]              Portfolio list/table with per-source\n                              coverage and served revisions\n  open <portable-link>        Authorize and open a canonical key,\n                              boards:// deep link or global HRN id\n                              at open time (uniform not-found)\n  edit <portable-link> [options]\n                              Edit title/status through the owning\n                              source service; returns its receipt\n  rebuild [filters]           Re-derive the index from the canonical\n                              sources and list the rebuilt view\n\nOptions:\n  --source <path> (repeatable) Project root acting as one source.\n                              Without it, the current project is\n                              the single source. An unreadable root\n                              degrades to partial coverage\n  --status <s> (repeatable), --assignee <n>, --label <l>,\n  --milestone <m>, --text <t>, --team <t>, --work-type <t>,\n  --iteration <i>, --unassigned  View filters (as in work/plan)\n  --title <text>              New title (edit)\n  --expected-revision <sha256> Reject when the canonical file\n                              changed since it was observed (edit)\n  --now <unix-seconds>        View instant for freshness: sources are\n                              observed at load time, so a view\n                              instant more than --max-age after\n                              loading declares them stale\n  --max-age <seconds>         Maximum source age before stale\n                              (default 300)\n  --plain / --json            Plain text (default) or versioned JSON\n  -h, --help\n\nExit 1 on malformed links, uniform not-found opens/edits, stale\nexpected revisions and invalid owner values. Read commands\n(list/open/rebuild) never write a task byte.\n";

#[derive(Debug, Default)]
struct PortfolioOptions {
    json: bool,
    sources: Vec<String>,
    status: Vec<String>,
    assignee: Option<String>,
    label: Option<String>,
    milestone: Option<String>,
    text: Option<String>,
    team: Option<String>,
    work_type: Option<String>,
    iteration: Option<String>,
    unassigned: bool,
    title: Option<String>,
    expected_revision: Option<String>,
    now: Option<i64>,
    max_age: Option<u64>,
    positionals: Vec<String>,
}

fn parse_portfolio_options(args: &[String]) -> Result<PortfolioOptions, String> {
    let mut options = PortfolioOptions::default();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let mut take = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = &inline {
                return Ok(value.clone());
            }
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or_else(|| format!("error: option '{label}' argument missing"))
        };
        match name {
            "--json" => options.json = true,
            "--plain" => options.json = false,
            "--unassigned" => options.unassigned = true,
            "--source" => options.sources.push(take("--source", &mut index)?),
            "--status" => options.status.push(take("--status", &mut index)?),
            "--assignee" => options.assignee = Some(take("--assignee", &mut index)?),
            "--label" => options.label = Some(take("--label", &mut index)?),
            "--milestone" => options.milestone = Some(take("--milestone", &mut index)?),
            "--text" => options.text = Some(take("--text", &mut index)?),
            "--team" => options.team = Some(take("--team", &mut index)?),
            "--work-type" => options.work_type = Some(take("--work-type", &mut index)?),
            "--iteration" => options.iteration = Some(take("--iteration", &mut index)?),
            "--title" => options.title = Some(take("--title", &mut index)?),
            "--expected-revision" => {
                options.expected_revision = Some(take("--expected-revision", &mut index)?);
            }
            "--now" => {
                let raw = take("--now", &mut index)?;
                options.now = Some(
                    raw.trim()
                        .parse::<i64>()
                        .map_err(|_| "error: --now must be unix seconds".to_string())?,
                );
            }
            "--max-age" => {
                let raw = take("--max-age", &mut index)?;
                options.max_age =
                    Some(raw.trim().parse::<u64>().map_err(|_| {
                        "error: --max-age must be non-negative seconds".to_string()
                    })?);
            }
            other if other.starts_with('-') => {
                return Err(format!("error: unknown option '{other}'"));
            }
            positional => options.positionals.push(positional.to_string()),
        }
        index += 1;
    }
    Ok(options)
}

fn portfolio_filter(options: &PortfolioOptions) -> hodei_boards_core::WorkFilter {
    hodei_boards_core::WorkFilter {
        statuses: options.status.clone(),
        assignee: options.assignee.clone(),
        label: options.label.clone(),
        milestone: options.milestone.clone(),
        text: options.text.clone(),
        team: options.team.clone(),
        work_type: options.work_type.clone(),
        iteration: options.iteration.clone(),
        unassigned_iteration_only: options.unassigned,
        without_assignee_only: false,
    }
}

fn portfolio_roots(options: &PortfolioOptions) -> Result<Vec<std::path::PathBuf>, ExitCode> {
    if options.sources.is_empty() {
        let project = project_context()?;
        return Ok(vec![project.root.clone()]);
    }
    let cwd =
        std::env::current_dir().map_err(|_| fail("error: cannot resolve current directory"))?;
    let mut roots: Vec<std::path::PathBuf> = Vec::new();
    for raw in &options.sources {
        let path = std::path::Path::new(raw);
        let absolute = if path.is_absolute() {
            path.to_path_buf()
        } else {
            cwd.join(path)
        };
        let key = std::fs::canonicalize(&absolute).unwrap_or(absolute);
        if !roots.contains(&key) {
            roots.push(key);
        }
    }
    Ok(roots)
}

fn portfolio_error_exit(error: crate::portfolio::PortfolioError) -> ExitCode {
    match error {
        crate::portfolio::PortfolioError::NotFound => fail("error: task not found"),
        crate::portfolio::PortfolioError::Invalid(message)
        | crate::portfolio::PortfolioError::Conflict(message) => fail(&format!("error: {message}")),
        crate::portfolio::PortfolioError::Io(message) => fail(&format!("error: {message}")),
    }
}

fn run_portfolio(args: &[String]) -> ExitCode {
    let Some(command) = args.first() else {
        return print_help(PORTFOLIO_HELP);
    };
    if matches!(command.as_str(), "-h" | "--help") {
        return print_help(PORTFOLIO_HELP);
    }
    let options = match parse_portfolio_options(&args[1..]) {
        Ok(options) => options,
        Err(message) => return fail(&message),
    };
    let roots = match portfolio_roots(&options) {
        Ok(roots) => roots,
        Err(code) => return code,
    };
    let now = options.now.unwrap_or_else(crate::task_claims::claim_now);
    let max_age = Some(
        options
            .max_age
            .unwrap_or(hodei_boards_core::DEFAULT_MAX_SOURCE_AGE_SECS),
    );
    match command.as_str() {
        "list" | "rebuild" => {
            let view = if command == "rebuild" {
                crate::portfolio::rebuild_portfolio_local(
                    &roots,
                    &portfolio_filter(&options),
                    now,
                    max_age,
                )
            } else {
                crate::portfolio::portfolio_local(&roots, &portfolio_filter(&options), now, max_age)
            };
            if options.json {
                println!(
                    "{}",
                    serde_json::to_string(&view).unwrap_or_else(|_| "null".to_string())
                );
            } else {
                print!("{}", crate::portfolio::render_portfolio_plain(&view));
            }
            ExitCode::SUCCESS
        }
        "open" => {
            let Some(link) = options.positionals.first() else {
                return fail("error: missing required argument 'portable-link'");
            };
            match crate::portfolio::open_link_local(&roots, link, now, max_age) {
                Ok(entry) => {
                    if options.json {
                        println!(
                            "{}",
                            serde_json::to_string(&entry).unwrap_or_else(|_| "null".to_string())
                        );
                    } else {
                        print!("{}", crate::portfolio::render_portfolio_entry_plain(&entry));
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => portfolio_error_exit(error),
            }
        }
        "edit" => {
            let Some(link) = options.positionals.first() else {
                return fail("error: missing required argument 'portable-link'");
            };
            // Status is carried as the --status filter slot reused
            // as the single edit value; more than one is ambiguous.
            if options.status.len() > 1 {
                return fail("error: portfolio edit accepts at most one --status");
            }
            match crate::portfolio::edit_via_portfolio_local(
                &roots,
                link,
                options.title.clone(),
                options.status.first().cloned(),
                options.expected_revision.clone(),
                now,
                max_age,
            ) {
                Ok(report) => {
                    if options.json {
                        println!(
                            "{}",
                            serde_json::to_string(&report).unwrap_or_else(|_| "null".to_string())
                        );
                    } else {
                        print!("{}", crate::portfolio::render_portfolio_edit_plain(&report));
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => portfolio_error_exit(error),
            }
        }
        other => fail(&format!(
            "error: unknown portfolio command '{other}'\n{PORTFOLIO_HELP}"
        )),
    }
}

fn extension_export(args: &[String]) -> ExitCode {
    let mut account: Option<String> = None;
    let mut source_id: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let take_value = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            *index += 1;
            match args.get(*index) {
                Some(value) if !value.starts_with("--") => Ok(value.clone()),
                _ => Err(format!("error: option '{label}' argument missing")),
            }
        };
        match name {
            "-h" | "--help" => return print_help(EXTENSION_HELP),
            "--json" => {}
            "--account" => match take_value("--account", &mut index) {
                Ok(value) => account = Some(value),
                Err(message) => return fail(&message),
            },
            "--source-id" => match take_value("--source-id", &mut index) {
                Ok(value) => source_id = Some(value),
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.is_empty() {
        return fail("error: missing required argument 'taskId'");
    }
    if positionals.len() > 1 {
        return fail(&format!(
            "error: too many arguments for 'export'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let Some(account) = account else {
        return fail("error: missing required option '--account <account>'");
    };
    let Some(source_id) = source_id else {
        return fail("error: missing required option '--source-id <sourceId>'");
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let task = match resolve_task_local(&project, &positionals[0]) {
        Ok(task) => task,
        Err(message) => return fail(&message),
    };
    let Some(file_path) = task.file_path.clone() else {
        return fail("Task has no file path");
    };
    let content = match fs::read_to_string(&file_path) {
        Ok(content) => content,
        Err(error) => return fail(&format!("Cannot read {}: {error}", file_path.display())),
    };
    let document = match build_export_document(&task, &content, &account, &source_id) {
        Ok(document) => document,
        Err(error) => return fail(&error.to_string()),
    };
    match serde_json::to_string_pretty(&document) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(&format!("Cannot serialize export document: {error}")),
    }
}

fn extension_import(args: &[String]) -> ExitCode {
    let mut account: Option<String> = None;
    let mut source_id: Option<String> = None;
    let mut input_path: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let take_value = |label: &str, index: &mut usize| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            *index += 1;
            match args.get(*index) {
                Some(value) if !value.starts_with("--") => Ok(value.clone()),
                _ => Err(format!("error: option '{label}' argument missing")),
            }
        };
        match name {
            "-h" | "--help" => return print_help(EXTENSION_HELP),
            "--json" => {}
            "--account" => match take_value("--account", &mut index) {
                Ok(value) => account = Some(value),
                Err(message) => return fail(&message),
            },
            "--source-id" => match take_value("--source-id", &mut index) {
                Ok(value) => source_id = Some(value),
                Err(message) => return fail(&message),
            },
            "--input" => match take_value("--input", &mut index) {
                Ok(value) => input_path = Some(value),
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return fail(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.is_empty() {
        return fail("error: missing required argument 'taskId'");
    }
    if positionals.len() > 1 {
        return fail(&format!(
            "error: too many arguments for 'import'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let Some(input_path) = input_path else {
        return fail("error: missing required option '--input <file>'");
    };
    let raw = match fs::read_to_string(&input_path) {
        Ok(raw) => raw,
        Err(error) => return fail(&format!("Cannot read {input_path}: {error}")),
    };
    let value: serde_json::Value = match serde_json::from_str(&raw) {
        Ok(value) => value,
        Err(error) => return fail(&format!("Invalid import document: {error}")),
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let task_before = match resolve_task_local(&project, &positionals[0]) {
        Ok(task) => task,
        Err(message) => return fail(&message),
    };
    let outcome = match prepare_import_for_task(&value, &task_before.id) {
        Ok(outcome) => outcome,
        Err(error) => return fail(&error.to_string()),
    };
    let Some(file_path) = task_before.file_path.clone() else {
        return fail("Task has no file path");
    };
    let before = match fs::read_to_string(&file_path) {
        Ok(content) => content,
        Err(error) => return fail(&format!("Cannot read {}: {error}", file_path.display())),
    };
    if let Some(reason) = extension_import_blocker(&before) {
        return fail(&format!("Cannot import into {}: {reason}", task_before.id));
    }
    if let Some(identity) = &outcome.document.identity {
        if let Some(expected_account) = account.as_deref() {
            if identity.account != expected_account {
                return fail(&format!(
                    "extension identity {}/{} does not match --account {}",
                    identity.account, identity.source_id, expected_account
                ));
            }
        }
        if let Some(expected_source) = source_id.as_deref() {
            if identity.source_id != expected_source {
                return fail(&format!(
                    "extension identity sourceId {} does not match --source-id {}",
                    identity.source_id, expected_source
                ));
            }
        }
        // The identity already recorded on the task binds the import even when
        // the caller does not repeat the account and the source.
        if let Some(recorded) = parse_extension(&before)
            .document
            .and_then(|document| document.identity)
        {
            if recorded.account != identity.account || recorded.source_id != identity.source_id {
                return fail(&format!(
                    "extension identity {}/{} does not match the identity recorded on {} ({}/{})",
                    identity.account,
                    identity.source_id,
                    task_before.id,
                    recorded.account,
                    recorded.source_id
                ));
            }
        }
    }
    let mut report = outcome.report;
    let existing = existing_extension_fields(&before);
    report.dropped_by_replacement = existing.dropped;
    report.omitted_by_policy.extend(existing.omitted);
    report.normalize();
    let mut input = empty_edit_input();
    input.extension = Some(outcome.document.clone());
    // The write is bound to the revision that was inspected, so a concurrent
    // change of the task cannot slip between the check and the locked write.
    input.expected_revision = Some(sha256_hex(before.as_bytes()));
    let result = match edit_task(&project, &positionals[0], input) {
        Ok(result) => result,
        Err(error) => return fail(&error.to_string()),
    };
    if let Err(message) =
        commit_task_edit_result(&project, task_before.file_path.as_deref(), &result, false)
    {
        return fail(&message);
    }
    let after = match fs::read_to_string(&result.file_path) {
        Ok(content) => content,
        Err(error) => {
            return fail(&format!(
                "Cannot read {}: {error}",
                result.file_path.display()
            ))
        }
    };
    let status = if before == after {
        "unchanged"
    } else {
        "imported"
    };
    let output = serde_json::json!({
        "schema": "hodei-boards/extension-import@1",
        "taskId": result.task.id,
        "status": status,
        "report": report,
    });
    match serde_json::to_string_pretty(&output) {
        Ok(json) => {
            println!("{json}");
            ExitCode::SUCCESS
        }
        Err(error) => fail(&format!("Cannot serialize import report: {error}")),
    }
}

const TASK_PROMOTE_ANSWER_HELP: &str = "Usage: hodei-boards task promote-answer <taskId> <number> [options]\n\nPromote an answered question to a project decision. Repeating the command returns the linked decision.\n\nOptions:\n  -t, --title <title>  Decision title, defaults to the first line of the question\n  --decision <text>    Decision text, defaults to the answer\n  --plain              Plain text output\n  -h, --help           Display this help\n";

fn task_promote_answer(args: &[String]) -> ExitCode {
    let mut title: Option<String> = None;
    let mut decision_text: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            positionals.extend(args[index + 1..].iter().cloned());
            break;
        }
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let inline = inline_value.as_deref();
        macro_rules! value {
            ($label:expr) => {
                match take_option_value(args, &mut index, inline, $label) {
                    Ok(value) => value,
                    Err(message) => return task_usage_error(&message),
                }
            };
        }
        match name {
            "-h" | "--help" => return print_help(TASK_PROMOTE_ANSWER_HELP),
            "--plain" => {}
            "-t" | "--title" => title = Some(value!("-t, --title <title>")),
            "--decision" => decision_text = Some(value!("--decision <text>")),
            other if other.starts_with('-') && !looks_like_negative_number(other) => {
                return task_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.is_empty() {
        return task_usage_error("error: missing required argument 'taskId'");
    }
    if positionals.len() == 1 {
        return task_usage_error("error: missing required argument 'number'");
    }
    if positionals.len() > 2 {
        return task_usage_error(&format!(
            "error: too many arguments for 'promote-answer'. Expected 2 arguments but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let number =
        match parse_positive_question_number(&positionals[1], "backlog task promote-answer --help")
        {
            Ok(number) => number,
            Err(code) => return code,
        };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    match promote_answer(
        &project,
        &positionals[0],
        number,
        PromoteAnswerEdits {
            title,
            decision: decision_text,
        },
    ) {
        Ok(decision) => {
            println!("{} - {}", decision.id, decision.title);
            ExitCode::SUCCESS
        }
        Err(error) => fail(&error.to_string()),
    }
}

const DECISION_HELP: &str = "Usage: hodei-boards decision <command> [options]\n\nManage project decisions by ID.\n\nCommands:\n  create <title> [options]        Create a decision\n  edit <decisionId> [options]     Edit a decision\n  view <decisionId> [options]     View one decision\n  list [options]                  List decisions\n  archive <decisionId>            Archive a decision\n  restore <decisionId>            Restore an archived decision\n  delete <decisionId>             Delete an archived decision\n\nMutating commands accept --idempotency-key <key> for safe retries\n(see `capabilities describe`).\n";

fn decision_usage_error(message: &str) -> ExitCode {
    eprintln!("{message}");
    eprintln!("Run with --help to see accepted fields and examples.");
    ExitCode::from(1)
}

fn run_decision(args: &[String]) -> ExitCode {
    if args.is_empty() {
        return fail(DECISION_HELP.trim_end());
    }
    match args[0].as_str() {
        "-h" | "--help" => print_help(DECISION_HELP),
        "create" => decision_create(&args[1..]),
        "edit" => decision_edit(&args[1..]),
        "view" => decision_view(&args[1..]),
        "list" => decision_list(&args[1..]),
        "archive" => decision_change(&args[1..], "archive"),
        "restore" => decision_change(&args[1..], "restore"),
        "delete" => decision_change(&args[1..], "delete"),
        other if other.starts_with('-') => {
            decision_usage_error(&format!("error: unknown option '{other}'"))
        }
        other => decision_usage_error(&format!("error: unknown command '{other}'")),
    }
}

fn decision_store() -> Result<DecisionStore, ExitCode> {
    project_context().map(|project| DecisionStore::from_project(&project))
}

fn project_and_decision_store() -> Result<(ProjectContext, DecisionStore), ExitCode> {
    let project = project_context()?;
    let store = DecisionStore::from_project(&project);
    Ok((project, store))
}

fn decision_create(args: &[String]) -> ExitCode {
    let mut status: Option<String> = None;
    let mut context: Option<String> = None;
    let mut decision_body: Option<String> = None;
    let mut consequences: Option<String> = None;
    let mut alternatives: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            positionals.extend(args[index + 1..].iter().cloned());
            break;
        }
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let inline = inline_value.as_deref();
        macro_rules! value {
            ($label:expr) => {
                match take_option_value(args, &mut index, inline, $label) {
                    Ok(value) => value,
                    Err(message) => return decision_usage_error(&message),
                }
            };
        }
        match name {
            "-h" | "--help" => return print_help(DECISION_HELP),
            "--plain" => {}
            "-s" | "--status" => status = Some(value!("-s, --status <status>")),
            "--context" => context = Some(value!("--context <text>")),
            "--decision" => decision_body = Some(value!("--decision <text>")),
            "--consequences" => consequences = Some(value!("--consequences <text>")),
            "--alternatives" => alternatives = Some(value!("--alternatives <text>")),
            other if other.starts_with('-') => {
                return decision_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.is_empty() {
        return decision_usage_error("error: missing required argument 'title'");
    }
    if positionals.len() > 1 {
        return decision_usage_error(&format!(
            "error: too many arguments for 'create'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let (project, store) = match project_and_decision_store() {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    let input = DecisionCreateInput {
        title: positionals[0].clone(),
        status,
        context,
        decision: decision_body,
        consequences,
        alternatives,
    };
    let decision = match store.create_decision(input) {
        Ok(decision) => decision,
        Err(error) => return fail(&error.to_string()),
    };
    let path = store.file_path(&decision);
    let message = format!("backlog: Add decision {}", decision.id);
    if let Err(code) = auto_commit_paths(&project, None, &message, &[path]) {
        return code;
    }
    println!("Created decision {}", decision.id);
    ExitCode::SUCCESS
}

fn decision_edit(args: &[String]) -> ExitCode {
    let mut title: Option<String> = None;
    let mut status: Option<String> = None;
    let mut superseded_by: Option<String> = None;
    let mut resolution_reason: Option<String> = None;
    let mut preserve_approval = false;
    let mut context: Option<String> = None;
    let mut decision_body: Option<String> = None;
    let mut consequences: Option<String> = None;
    let mut alternatives: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        if arg == "--" {
            positionals.extend(args[index + 1..].iter().cloned());
            break;
        }
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let inline = inline_value.as_deref();
        macro_rules! value {
            ($label:expr) => {
                match take_option_value(args, &mut index, inline, $label) {
                    Ok(value) => value,
                    Err(message) => return decision_usage_error(&message),
                }
            };
        }
        match name {
            "-h" | "--help" => return print_help(DECISION_HELP),
            "--plain" => {}
            "-t" | "--title" => title = Some(value!("-t, --title <title>")),
            "-s" | "--status" => status = Some(value!("-s, --status <status>")),
            "--superseded-by" => superseded_by = Some(value!("--superseded-by <id>")),
            "--reason" | "--resolution-reason" => {
                resolution_reason = Some(value!("--reason <text>"));
            }
            "--preserve-approval" => preserve_approval = true,
            "--context" => context = Some(value!("--context <text>")),
            "--decision" => decision_body = Some(value!("--decision <text>")),
            "--consequences" => consequences = Some(value!("--consequences <text>")),
            "--alternatives" => alternatives = Some(value!("--alternatives <text>")),
            other if other.starts_with('-') => {
                return decision_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.is_empty() {
        return decision_usage_error("error: missing required argument 'decisionId'");
    }
    if positionals.len() > 1 {
        return decision_usage_error(&format!(
            "error: too many arguments for 'edit'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    if title.is_none()
        && status.is_none()
        && superseded_by.is_none()
        && resolution_reason.is_none()
        && context.is_none()
        && decision_body.is_none()
        && consequences.is_none()
        && alternatives.is_none()
    {
        return fail(
            "Provide at least one edit field. For example: backlog decision edit decision-1 --context \"New context\"",
        );
    }
    let (project, store) = match project_and_decision_store() {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    let previous = store.get_decision(&positionals[0]).ok().flatten();
    let input = DecisionUpdateInput {
        id: positionals[0].clone(),
        title,
        status,
        superseded_by,
        resolution_reason,
        preserve_approval,
        context,
        decision: decision_body,
        consequences,
        alternatives,
        expected_revision: None,
    };
    let decision = match store.update_decision(input) {
        Ok(decision) => decision,
        Err(error) => return fail(&error.to_string()),
    };
    let after = store.file_path(&decision);
    let previous_path = previous.as_ref().map(|record| store.file_path(record));
    let message = format!("backlog: Update decision {}", decision.id);
    let committed = match previous_path.as_deref() {
        Some(previous_path) if previous_path != after.as_path() => {
            auto_commit_move(&project, None, &message, previous_path, &after, &[])
        }
        _ => auto_commit_paths(&project, None, &message, &[after]),
    };
    if let Err(code) = committed {
        return code;
    }
    println!("Updated decision {}", decision.id);
    ExitCode::SUCCESS
}

fn decision_view(args: &[String]) -> ExitCode {
    let mut plain = false;
    let mut json = false;
    let mut positionals: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return print_help(DECISION_HELP),
            "--plain" => plain = true,
            "--json" => json = true,
            other if other.starts_with('-') => {
                return decision_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
    }
    if plain && json {
        return fail("--json cannot be combined with --plain.");
    }
    if positionals.is_empty() {
        return decision_usage_error("error: missing required argument 'decisionId'");
    }
    if positionals.len() > 1 {
        return decision_usage_error(&format!(
            "error: too many arguments for 'view'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let store = DecisionStore::from_project(&project);
    let decision = match store.get_decision(&positionals[0]) {
        Ok(Some(decision)) => decision,
        Ok(None) => return fail(&format!("Decision {} not found.", positionals[0])),
        Err(error) => return fail(&error.to_string()),
    };
    let tasks = load_all_tasks(&project).unwrap_or_default();
    let decision = decision_for_view(&decision, &tasks);
    let chain = store.supersession_chain(&decision).unwrap_or_default();
    let statuses = store.configured_statuses();
    if json {
        print!(
            "{}",
            hodei_boards_backlog::decisions::render_decision_view_json_with_chain(
                &decision, &chain, &statuses
            )
        );
    } else {
        println!(
            "{}",
            hodei_boards_backlog::decisions::format_decision_plain_text_with_chain(
                &decision, &chain
            )
        );
    }
    ExitCode::SUCCESS
}

fn parse_decision_list_positive(value: &str) -> Result<usize, String> {
    match value.trim().parse::<usize>() {
        Ok(number) if number >= 1 => Ok(number),
        _ => Err(
            "--max-count must be a positive integer (1 or greater). Try 'backlog decision list --help' for options."
                .to_string(),
        ),
    }
}

fn parse_decision_list_skip(value: &str) -> Result<usize, String> {
    match value.trim().parse::<usize>() {
        Ok(number) => Ok(number),
        _ => Err(
            "--skip must be a non-negative integer (0 or greater). Try 'backlog decision list --help' for options."
                .to_string(),
        ),
    }
}

fn decision_list(args: &[String]) -> ExitCode {
    let mut json = false;
    let mut max_count: Option<usize> = None;
    let mut skip: Option<usize> = None;
    let mut count = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        let inline = inline_value.as_deref();
        macro_rules! value {
            ($label:expr) => {
                match take_option_value(args, &mut index, inline, $label) {
                    Ok(value) => value,
                    Err(message) => return decision_usage_error(&message),
                }
            };
        }
        match name {
            "-h" | "--help" => return print_help(DECISION_HELP),
            "--plain" => {}
            "--json" => json = true,
            "--count" => count = true,
            "--max-count" => match parse_decision_list_positive(&value!("--max-count <n>")) {
                Ok(parsed) => max_count = Some(parsed),
                Err(message) => return fail(&message),
            },
            "--skip" => match parse_decision_list_skip(&value!("--skip <n>")) {
                Ok(parsed) => skip = Some(parsed),
                Err(message) => return fail(&message),
            },
            other if other.starts_with('-') => {
                return decision_usage_error(&format!("error: unknown option '{other}'"));
            }
            other => {
                return decision_usage_error(&format!(
                    "error: too many arguments for 'list'. Expected 0 arguments but got 1: {other}."
                ));
            }
        }
        index += 1;
    }
    if count && json {
        return fail("--count cannot be combined with --json. Try 'backlog decision list --help' for options.");
    }
    let store = match decision_store() {
        Ok(store) => store,
        Err(code) => return code,
    };
    let decisions = match store.list_decisions() {
        Ok(decisions) => decisions,
        Err(error) => return fail(&error.to_string()),
    };
    let total = decisions.len();
    let skip_count = skip.unwrap_or(0);
    let end = match max_count {
        Some(limit) => total.min(skip_count.saturating_add(limit)),
        None => total,
    };
    let selected: Vec<_> = decisions
        .iter()
        .enumerate()
        .filter(|(position, _)| *position >= skip_count && *position < end)
        .map(|(_, decision)| decision.clone())
        .collect();
    if count {
        println!("{}", selected.len());
        return ExitCode::SUCCESS;
    }
    if json {
        let cut = if selected.len() < total || skip_count > 0 {
            let next = if end < total { Some(end) } else { None };
            Some((total, next))
        } else {
            None
        };
        print!("{}", render_decision_list_json(&selected, cut));
        return ExitCode::SUCCESS;
    }
    if decisions.is_empty() {
        println!("No decisions found.");
        return ExitCode::SUCCESS;
    }
    for decision in &selected {
        let status = if decision.status.is_empty() {
            String::new()
        } else {
            format!(" ({})", decision.status)
        };
        let replacement = decision
            .superseded_by
            .as_deref()
            .map(|id| format!(" [superseded by {id}]"))
            .unwrap_or_default();
        println!(
            "{} - {}{}{}",
            decision.id, decision.title, status, replacement
        );
    }
    let cut = selected.len() < total || skip_count > 0;
    if cut {
        let shown = selected.len();
        let range = if shown > 0 {
            format!("{}-{}", skip_count + 1, skip_count + shown)
        } else {
            "0".to_string()
        };
        let mut footer = format!("Showing {range} of {total} items.");
        let next_skip = if end < total { Some(end) } else { None };
        if let Some(next) = next_skip {
            let mut kept: Vec<String> = vec!["decision".to_string(), "list".to_string()];
            let mut cursor = 0usize;
            while cursor < args.len() {
                let current = &args[cursor];
                if current == "--skip" {
                    cursor += 2;
                    continue;
                }
                if current.starts_with("--skip=") {
                    cursor += 1;
                    continue;
                }
                kept.push(current.clone());
                if current == "--max-count" && cursor + 1 < args.len() {
                    cursor += 1;
                    kept.push(args[cursor].clone());
                }
                cursor += 1;
            }
            kept.push("--skip".to_string());
            kept.push(next.to_string());
            let command = kept
                .iter()
                .map(|arg| quote_shell_argument(arg))
                .collect::<Vec<_>>()
                .join(" ");
            footer.push_str(&format!(" Next: backlog {command}"));
        }
        println!("{footer}");
    }
    ExitCode::SUCCESS
}

fn decision_change(args: &[String], operation: &'static str) -> ExitCode {
    let mut positionals: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return print_help(DECISION_HELP),
            other if other.starts_with('-') => {
                return decision_usage_error(&format!("error: unknown option '{other}'"));
            }
            positional => positionals.push(positional.to_string()),
        }
    }
    if positionals.is_empty() {
        return decision_usage_error("error: missing required argument 'decisionId'");
    }
    if positionals.len() > 1 {
        return decision_usage_error(&format!(
            "error: too many arguments for '{operation}'. Expected 1 argument but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let (project, store) = match project_and_decision_store() {
        Ok(pair) => pair,
        Err(code) => return code,
    };
    let previous = store.get_decision(&positionals[0]).ok().flatten();
    let result = match operation {
        "archive" => store.archive_decision(&positionals[0]),
        "restore" => store.restore_decision(&positionals[0]),
        _ => store.delete_decision(&positionals[0]),
    };
    let change = match result {
        Ok(Some(change)) => change,
        Ok(None) => return fail(&format!("Decision not found: {}", positionals[0])),
        Err(error) => return fail(&error.to_string()),
    };
    if let Some(previous) = &previous {
        let from = store.file_path(previous);
        let (done, verb) = match operation {
            "archive" => ("archived", "Archive"),
            "restore" => ("restored", "Restore"),
            _ => ("deleted", "Delete"),
        };
        let sentence = format!("Decision {} was {done}", change.id);
        let message = format!("backlog: {verb} decision {}", change.id);
        let committed = if operation == "delete" {
            let mut active = previous.clone();
            active.archived = false;
            let mut paths = vec![from, store.file_path(&active)];
            paths.dedup();
            auto_commit_paths(&project, Some(&sentence), &message, &paths)
        } else {
            let mut moved = previous.clone();
            moved.archived = operation == "archive";
            let to = store.file_path(&moved);
            auto_commit_move(&project, Some(&sentence), &message, &from, &to, &[])
        };
        if let Err(code) = committed {
            return code;
        }
    }
    let verb = match operation {
        "archive" => "Archived",
        "restore" => "Restored",
        _ => "Deleted",
    };
    println!("{verb} decision {}", change.id);
    if !change.listed_as_documenting_by.is_empty() {
        println!(
            "Still listed as documentation by: {}",
            change.listed_as_documenting_by.join(", ")
        );
    }
    ExitCode::SUCCESS
}

fn empty_edit_input() -> EditTaskInput {
    EditTaskInput {
        title: None,
        description: None,
        status: None,
        assignee: None,
        labels: None,
        add_labels: Vec::new(),
        remove_labels: Vec::new(),
        priority: None,
        task_type: None,
        project: None,
        due_date: Patch::Keep,
        milestone: Patch::Keep,
        ordinal: None,
        dependencies: None,
        add_dependencies: Vec::new(),
        remove_dependencies: Vec::new(),
        references: None,
        add_references: Vec::new(),
        remove_references: Vec::new(),
        documentation: None,
        add_documentation: Vec::new(),
        remove_documentation: Vec::new(),
        modified_files: None,
        acceptance_criteria_set: None,
        acceptance_criteria_items_set: None,
        add_acceptance_criteria: Vec::new(),
        remove_acceptance_criteria: Vec::new(),
        check_acceptance_criteria: Vec::new(),
        uncheck_acceptance_criteria: Vec::new(),
        add_definition_of_done: Vec::new(),
        remove_definition_of_done: Vec::new(),
        check_definition_of_done: Vec::new(),
        uncheck_definition_of_done: Vec::new(),
        implementation_plan: None,
        append_implementation_plan: Vec::new(),
        clear_implementation_plan: false,
        implementation_notes: None,
        append_implementation_notes: Vec::new(),
        clear_implementation_notes: false,
        final_summary: None,
        append_final_summary: Vec::new(),
        clear_final_summary: false,
        comments_append: Vec::new(),
        comment_author: None,
        ask_question: None,
        answer_question: None,
        question_link: None,
        extension: None,
        expected_revision: None,
        frozen_updated_date: None,
    }
}

const HOOKS_HELP: &str = "Usage: hodei-boards hooks <status|doctor|install|uninstall|reconcile|verify-pushes|commit-msg> [options]\n\nManage local Git hook chains (pre-commit, prepare-commit-msg, commit-msg,\npost-checkout, post-commit, post-merge, post-rewrite, pre-push) without\nbreaking the user's existing chain.\nInstallation is an explicit personal opt-in stored only in the Git\ndirectory; it is never read from the versioned .board file.\n\nCommands:\n  status                Report manager, core.hooksPath and per-hook state\n  doctor                Report incompatible managers, bypass mismatches and\n                        hooks that changed since installation\n  install [--integrate] Install a delegating chain preserving any previous hook\n  uninstall             Remove the managed chain, restoring previous hooks\n                        and preserving foreign or changed files\n  reconcile             Consume captured post-checkout/post-commit/post-merge\n                        events into the local branch/commit/merge registry\n                        (HDB-80): revalidate each captured checkout, bind a\n                        task only on an exact task-worktree match (a branch\n                        name alone only suggests), link each commit once,\n                        and keep unresolved merges unintegrated pending\n  verify-pushes         Run the explicit bounded remote-reference query (HDB-81): confirm refs observed at the expected commit, prove rejection when the remote still shows the previous commit, leave timeouts unknown, and join integrated merges\n  commit-msg prepare|validate <message-file>\n                        Internal plumbing (HDB-83) called by the managed prepare-commit-msg/commit-msg scripts after delegating to any previous hook: suggest (prepare) or validate (validate) the optional Task-Id trailer under the locally configured hodei-boards.commit-trailer-mode (off by default, informative, strict)\n\nOptions:\n  --integrate           Explicitly integrate with a detected manager\n                        (husky, lefthook, pre-commit, custom core.hooksPath)\n                        without changing its configuration\n  --plain | --json      Plain text (default) or versioned JSON\n  -h, --help            Display this help\n\nEffects:\n  A previous hook is preserved as a `.hodei-boards-prev` sidecar and runs\n  first with the same arguments and stdin; its veto is preserved. The\n  managed script then records one brief local idempotent event carrying\n  the checkout destination captured at occurrence time and exits without\n  network access; a recording failure leaves a recoverable diagnostic in\n  hook-failures.log and never blocks Git. Install refuses in the hosted profile\n  and while bypass_git_hooks is enabled; the script also skips hosted\n  and HODEI_BOARDS_BYPASS_GIT_HOOKS=1 invocations. Uninstall leaves\n  foreign files untouched and reports hooks changed after installation\n  instead of deleting them (exit 1 when any hook changed). Reconcile is\n  read-only toward Git and the hook chain: it runs no hook, uses no\n  network, and a corrupt registry is reported instead of overwritten. Pre-push events reconcile as requested intentions only (HDB-81), never as publications; a confirmed push implies neither a merge nor task closure. The managed prepare-commit-msg/commit-msg scripts compose the optional Task-Id trailer convention (HDB-83) after the previous hook: informative mode suggests the trailer for exactly one candidate task and never blocks, strict mode requires it and blocks ambiguous or missing identities (no assignment), and an ambiguous identity is never assigned in any mode. The trailer is written once and idempotently (repeated hooks, amends and already prepared messages keep the message and a single trailer) and only ever carries a safe public task identifier. The managed pre-commit hook adds no Boards check of its own, only delegation to the locally configured previous hook. Boards commits revalidate the same rule at the authority even when bypass_git_hooks skips the client hooks; the hosted profile neither runs hooks nor applies the trailer. Without opt-in (mode off) commit behaviour is unchanged, and if the hodei-boards binary is missing from PATH strict mode fails closed instead of silently skipping the rule.\n";

/// Resolves hook options from the project policy when a project is
/// openable from the working directory; a bare Git checkout without a
/// project still manages its local chain with no bypass policy.
fn hooks_options(integrate: bool) -> hodei_boards_backlog::git_hooks::HooksOptions {
    // Open without `project_context()`: that helper prints its failure
    // to stderr, and a bare Git checkout must stay silent here.
    let bypass_git_hooks = ProjectContext::open_runtime(None)
        .map(|project| project.config.bypass_git_hooks == Some(true))
        .unwrap_or(false);
    hodei_boards_backlog::git_hooks::HooksOptions {
        hosted: crate::hosted::hosted_mode_requested(),
        bypass_git_hooks,
        integrate,
    }
}

fn hooks_start_dir() -> PathBuf {
    resolve_runtime_cwd(None)
        .unwrap_or_else(|_| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

fn print_hooks_status_plain(status: &hodei_boards_backlog::git_hooks::HooksStatus) {
    println!("Repository: {}", status.repository_root);
    println!("Hooks directory: {}", status.hooks_dir);
    match &status.core_hooks_path {
        Some(value) => println!("core.hooksPath: {value}"),
        None => println!("core.hooksPath: (unset)"),
    }
    println!(
        "Hook manager: {} ({})",
        status.manager, status.manager_detail
    );
    if !status.integration_hint.is_empty() {
        println!("Integration: {}", status.integration_hint);
    }
    println!(
        "bypass_git_hooks: {}",
        if status.bypass_git_hooks {
            "true"
        } else {
            "false"
        }
    );
    println!("Hooks:");
    for hook in &status.hooks {
        let previous = match &hook.previous_hook {
            Some(name) => format!(" previous={name} present={}", hook.previous_present),
            None => String::new(),
        };
        println!(
            "  {}: {}{} executable={}",
            hook.name, hook.state, previous, hook.executable
        );
    }
    println!(
        "Event log: {} ({} events)",
        status.event_log, status.event_count
    );
}

fn hooks_status_json(status: &hodei_boards_backlog::git_hooks::HooksStatus) -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "repository_root": status.repository_root,
        "hooks_dir": status.hooks_dir,
        "core_hooks_path": status.core_hooks_path,
        "manager": status.manager.as_str(),
        "manager_detail": status.manager_detail,
        "integration_hint": status.integration_hint,
        "bypass_git_hooks": status.bypass_git_hooks,
        "hosted": status.hosted,
        "hooks": status.hooks.iter().map(|hook| serde_json::json!({
            "name": hook.name,
            "path": hook.path,
            "state": hook.state.as_str(),
            "previous_hook": hook.previous_hook,
            "previous_present": hook.previous_present,
            "previous_missing": hook.previous_missing,
            "changed_since_install": hook.changed_since_install,
            "executable": hook.executable,
        })).collect::<Vec<_>>(),
        "manifest_path": status.manifest_path,
        "event_log": status.event_log,
        "event_count": status.event_count,
    })
}

/// Runs the local sync command over a previewed change (HDB-77 /
/// DIST-SYN5, presentation HDB-108): mode-gated publication with
/// per-item local receipts, retained conflicts and honest states.
const SYNC_HELP: &str = "Usage: hodei-boards sync [options]\n       hodei-boards sync --all [options]\n\nSynchronize a previewed task change under a mode policy (HDB-77 /\nDIST-SYN5): preview first, publish only what the mode, the\nsource policy and the specific decision grants allow, and never\npublish a decision involuntarily. The local surface merges the\npreviewed candidate against the current files (the already\nstaged state); downloading fresh remote pages is the hosted\nSyncService fetch advance, which applies the same mode gates\nbefore any adapter call. Conflicts are retained with their\ncandidate preserved; resolving them stays the explicit\n`task change` resolve path, never an automatic side effect.\n\nModes (--mode, default manual):\n  manual        Only this explicit invocation synchronizes.\n  assisted      Publishes exclusively tasks named by --allow\n                (repeatable or comma-separated; empty list\n                publishes nothing). Being listed never grants\n                a sensitive decision.\n  automatic     Follows the source policy and the specific\n                grants below without a per-item order; the\n                local project is an owned writable source.\n  offline       Opens no network, publishes nothing and\n                reports every outcome as provisional.\n\nOptions:\n  --actor <name>        Acting principal (required)\n  --token <t>           Proposal preview token (required; with\n                        --all it is the default for every project)\n  --token-for <key>=<t> Per-project token for --all, keyed by\n                        workspace project key or --source root\n                        (repeatable)\n  --allow <taskId>      Assisted allow-list entry (repeatable)\n  --authorize-accept-criteria  Specific grant: accept criteria\n  --authorize-delete    Specific grant: delete tasks\n  --authorize-change-criteria  Specific grant: change criteria\n  --dry-run             Preview only: write nothing at all\n  --all                 Synchronize every explicitly selected\n                        project, one result per project\n  --source <root>       Project root selection for --all\n                        (repeatable)\n  --workspace-file <p>  Workspace manifest selection for --all\n  --yes                 Confirm a writing --all run (required\n                        unless --dry-run or --mode offline)\n  --now <unix-seconds>  Observation instant (default: now)\n  --plain | --json      Plain text (default) or versioned JSON\n  -h, --help            Display this help\n\nEffects:\n  A publishing run merges through the gated SYN3 pull and\n  publishes only the planned subset with per-item receipts;\n  a converged deletion removes its file only when the delete\n  grant and the disposition both allow it. --dry-run, offline\n  and unordered manual runs write nothing (no staging, cursor,\n  sidecar or task files). --all requires an explicit selection\n  (--workspace-file or --source) and, for writing runs, --yes;\n  a project that fails to open or whose token does not\n  validate is reported as its own failed result while the\n  remaining projects still run. Exit 1 on usage errors, on a\n  failed single run, or when any --all project failed.\n\nPresentation states (HDB-108; the same vocabulary as MCP):\n  prepared              Previewed or planned; no local write is\n                        confirmed for the item yet.\n  applied_local         A local receipt confirms the local file\n                        write. This is not a remote confirmation:\n                        the item stays pending remote.\n  pending_remote        Publication was planned but the local\n                        receipt does not confirm the item.\n  confirmed_by_receipt  A remote receipt confirms the item. The\n                        local surface presents no remote receipt,\n                        so its runs never claim this state; its\n                        per-item receipts prove local writes only.\n  Offline runs and disconnects keep every item prepared or applied\n  locally and still awaiting remote confirmation. The JSON report\n  carries the same states under presentation.items[].state with\n  presentation.summary counts.\n\nConflicts and holds:\n  A conflicted item keeps disposition conflict-retained: it is\n  never published or overwritten, its per-field conflicts and\n  fieldDiff stay on the JSON item (items[].conflicts), a publishing\n  run preserves its candidate (items[].preservedCandidate), and it\n  presents as prepared while other items still advance. Resolve it\n  through the explicit task change path, never automatically.\n  Held items (hold-sensitive, hold-not-listed) likewise present as\n  prepared and write nothing: JSON names the missing specific grant\n  in items[].missingAuthority (with items[].sensitiveDecisions);\n  pass the matching --authorize-* grant and repeat the same\n  --token. Being allow-listed never grants a sensitive decision.\n  Presentation performs no authorization itself; these gates are\n  decided before any receipt exists.\n\nRetry:\n  Repeating a run with the same --token is safe. Dry, offline, held\n  and conflicted runs consume nothing, so the same token can be\n  repeated (for example with the missing grant added). After a\n  publishing run, a repeat converges to a no-change local receipt\n  at the same resulting revision, still applied_local and awaiting\n  remote confirmation: confirmed operations are reused by\n  operation identity and never replayed, and a local retry never\n  upgrades the item to confirmed_by_receipt.\n\nCancellation:\n  Sync is one synchronous run with no cancel flag or token.\n  Interrupting it (Ctrl-C/SIGTERM) ends the run with no report and\n  no success claim; per-item operations already persisted before\n  their effects are reconciled by operation identity on retry,\n  never blindly repeated. There is no cancelled presentation\n  state: an interrupted run presents nothing.\n\nErrors and exit status:\n  Exit 1 when the run itself fails — usage errors, a missing or\n  invalid --token, or a store failure — printed as\n  `error: <CODE>: ...` (for example NOT_FOUND for an unknown\n  preview token). A completed report that lists conflict-retained\n  or hold-* items still exits 0 on a single run: those are per-item\n  outcomes in the report, not run failures. With --all, exit 1\n  when any selected project failed.\n";

struct SyncCliOptions {
    actor: Option<String>,
    token: Option<String>,
    token_for: Vec<(String, String)>,
    mode: hodei_boards_core::SyncMode,
    allow: Vec<String>,
    decisions: hodei_boards_core::DecisionAuthority,
    dry_run: bool,
    all: bool,
    yes: bool,
    sources: Vec<String>,
    workspace_file: Option<String>,
    now: Option<i64>,
    json: bool,
}

fn parse_sync_options(args: &[String]) -> Result<SyncCliOptions, ExitCode> {
    use hodei_boards_core::DecisionAuthority;
    let mut options = SyncCliOptions {
        actor: None,
        token: None,
        token_for: Vec::new(),
        mode: hodei_boards_core::SyncMode::Manual,
        allow: Vec::new(),
        decisions: DecisionAuthority::none(),
        dry_run: false,
        all: false,
        yes: false,
        sources: Vec::new(),
        workspace_file: None,
        now: None,
        json: false,
    };
    let mut cursor = 0usize;
    while cursor < args.len() {
        let arg = &args[cursor];
        let (name, inline) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with("--") => {
                (name.to_string(), Some(value.to_string()))
            }
            _ => (arg.clone(), None),
        };
        let mut take = |cursor: &mut usize| -> Result<String, ExitCode> {
            if let Some(value) = &inline {
                return Ok(value.clone());
            }
            *cursor += 1;
            args.get(*cursor)
                .cloned()
                .ok_or_else(|| fail(&format!("error: option '{name}' requires a value")))
        };
        match name.as_str() {
            "-h" | "--help" => return Err(print_help(SYNC_HELP)),
            "--json" => options.json = true,
            "--plain" => options.json = false,
            "--actor" => options.actor = Some(take(&mut cursor)?),
            "--token" => options.token = Some(take(&mut cursor)?),
            "--token-for" => {
                let value = take(&mut cursor)?;
                let Some((key, token)) = value.split_once('=') else {
                    return Err(fail("error: --token-for expects <project>=<token>"));
                };
                options
                    .token_for
                    .push((key.trim().to_string(), token.trim().to_string()));
            }
            "--mode" => {
                let value = take(&mut cursor)?;
                options.mode = hodei_boards_core::SyncMode::parse(&value).ok_or_else(|| {
                    fail(&format!(
                        "error: invalid --mode '{value}': use manual, assisted, automatic or offline"
                    ))
                })?;
            }
            "--allow" => {
                let value = take(&mut cursor)?;
                options
                    .allow
                    .extend(value.split(',').map(|part| part.trim().to_string()));
            }
            "--authorize-accept-criteria" => {
                options.decisions = options.decisions.grant_accept_criteria();
            }
            "--authorize-delete" => {
                options.decisions = options.decisions.grant_delete();
            }
            "--authorize-change-criteria" => {
                options.decisions = options.decisions.grant_change_criteria();
            }
            "--dry-run" => options.dry_run = true,
            "--all" => options.all = true,
            "--yes" => options.yes = true,
            "--source" => options.sources.push(take(&mut cursor)?),
            "--workspace-file" => options.workspace_file = Some(take(&mut cursor)?),
            "--now" => {
                let value = take(&mut cursor)?;
                options.now = Some(value.trim().parse::<i64>().map_err(|_| {
                    fail(&format!(
                        "error: invalid --now '{value}': expected unix seconds"
                    ))
                })?);
            }
            other => return Err(fail(&format!("error: unknown option '{other}'"))),
        }
        cursor += 1;
    }
    Ok(options)
}

fn sync_policy_for(options: &SyncCliOptions) -> hodei_boards_core::SyncPolicy {
    use hodei_boards_core::{SourceSyncPolicy, SyncPolicy};
    SyncPolicy::new(options.mode)
        .with_dry_run(options.dry_run)
        .with_source(SourceSyncPolicy::owner_writable())
        .with_decisions(options.decisions)
        .with_allow_list(options.allow.iter().cloned())
}

/// Plain-text sync presentation (HDB-108): reads the real report
/// through [`crate::sync_presentation`] so a local receipt is shown
/// as `applied_local` with remote confirmation still pending, never
/// as a remote confirmation.
fn print_sync_report_plain(report: &serde_json::Value) {
    let presentation = crate::sync_presentation::present_sync_report(report);
    println!(
        "sync mode={} dryRun={} provisional={}",
        report["mode"].as_str().unwrap_or("?"),
        report["dryRun"].as_bool().unwrap_or(false),
        report["provisional"].as_bool().unwrap_or(false)
    );
    println!(
        "presentation prepared={} appliedLocal={} pendingRemote={} confirmedByReceipt={} awaitingRemoteConfirmation={} remoteReceipt={}",
        presentation.prepared,
        presentation.applied_local,
        presentation.pending_remote,
        presentation.confirmed_by_receipt,
        presentation.awaiting_remote_confirmation,
        if presentation.remote_receipt_present {
            "presented"
        } else {
            "none"
        }
    );
    let presented_by_id: std::collections::BTreeMap<&str, &crate::sync_presentation::SyncItemPresentation> =
        presentation
            .items
            .iter()
            .map(|item| (item.task_id.as_str(), item))
            .collect();
    let local_receipt_by_task: std::collections::BTreeMap<&str, &serde_json::Value> = report
        ["published"]["items"]
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(|entry| Some((entry["taskId"].as_str()?, entry)))
                .collect()
        })
        .unwrap_or_default();
    if let Some(items) = report["items"].as_array() {
        for item in items {
            let task_id = item["taskId"].as_str().unwrap_or("?");
            let shown = presented_by_id.get(task_id);
            let rev = item["currentRevision"]
                .as_str()
                .and_then(|s| s.get(..12).or(Some(s)))
                .unwrap_or("-");
            let receipt_id = local_receipt_by_task
                .get(task_id)
                .and_then(|entry| entry["receiptId"].as_str())
                .unwrap_or("-");
            println!(
                "{} outcome={} disposition={} state={} remotePending={} revision={} receiptId={} reason={}",
                task_id,
                item["outcome"].as_str().unwrap_or("?"),
                item["disposition"].as_str().unwrap_or("?"),
                shown.map_or("prepared", |shown| shown.state.as_str()),
                shown.is_none_or(|shown| shown.remote_pending()),
                rev,
                receipt_id,
                item["reason"].as_str().unwrap_or("?")
            );
            if let Some(conflicts) = item["conflicts"].as_array() {
                for conflict in conflicts {
                    println!(
                        "  conflict field={} kind={} base={} local={} remote={} preservedCandidate={}",
                        conflict["field"].as_str().unwrap_or("?"),
                        conflict["kind"].as_str().unwrap_or("?"),
                        conflict["base"],
                        conflict["local"],
                        conflict["remote"],
                        item["preservedCandidate"].as_bool().unwrap_or(false),
                    );
                }
            }
        }
    }
    for task_id in report["deletionsApplied"]
        .as_array()
        .map(|values| values.iter().filter_map(|v| v.as_str()).collect::<Vec<_>>())
        .unwrap_or_default()
    {
        println!("deleted {task_id} (applied locally; remote confirmation pending unless a remote receipt confirms it)");
    }
    if let Some(receipt) = report["published"].as_object() {
        println!(
            "localReceipt (local file writes only; not a remote receipt) confirmed={} rejected={} failed={} indeterminate={}",
            receipt["confirmed"].as_u64().unwrap_or(0),
            receipt["rejected"].as_u64().unwrap_or(0),
            receipt["failed"].as_u64().unwrap_or(0),
            receipt["indeterminate"].as_u64().unwrap_or(0)
        );
    }
    if !presentation.remote_receipt_present {
        println!(
            "remoteConfirmation: none presented ({} item(s) pending remote)",
            presentation.awaiting_remote_confirmation
        );
    }
}

fn sync_outcome_json(outcome: &crate::task_changes::SyncProjectOutcome) -> serde_json::Value {
    serde_json::json!({
        "label": outcome.label,
        "tenant": outcome.tenant,
        "ok": outcome.ok,
        "code": outcome.code,
        "message": outcome.message,
        "report": outcome.report.as_ref().map(crate::sync_presentation::enrich_sync_report),
    })
}

fn run_sync(args: &[String]) -> ExitCode {
    use hodei_boards_core::SyncMode;
    let options = match parse_sync_options(args) {
        Ok(options) => options,
        Err(code) => return code,
    };
    let Some(actor) = options
        .actor
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToString::to_string)
    else {
        return fail(
            "error: --actor is required; assignee, session and claim references do not substitute the acting principal",
        );
    };
    let now = options.now.unwrap_or_else(crate::task_claims::claim_now);
    let policy = sync_policy_for(&options);
    if !options.all {
        let Some(token) = options.token.as_deref().filter(|v| !v.trim().is_empty()) else {
            return fail("error: --token <token> is required for sync");
        };
        let project = match project_context() {
            Ok(project) => project,
            Err(code) => return code,
        };
        let binding = crate::task_changes::local_binding(&project, &actor);
        let claims = crate::task_changes::FileClaimSource::for_project(&project);
        return match crate::task_changes::sync_changes(
            &project,
            token,
            &binding,
            &[],
            &claims,
            now,
            &policy,
            None,
        ) {
            Ok(report) => {
                if options.json {
                    let presented = crate::sync_presentation::enrich_sync_report(&report);
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&presented)
                            .unwrap_or_else(|_| presented.to_string())
                    );
                } else {
                    print_sync_report_plain(&report);
                }
                ExitCode::SUCCESS
            }
            Err(error) => fail(&format!("error: {}: {error}", error.code())),
        };
    }
    // --all: explicit selection first, confirmation for writes,
    // then one isolated result per selected project.
    if options.workspace_file.is_none() && options.sources.is_empty() {
        return fail(
            "error: sync --all requires explicit selection: pass --workspace-file <path> or at least one --source <root>",
        );
    }
    let writing = !options.dry_run && !matches!(options.mode, SyncMode::Offline);
    if writing && !options.yes {
        return fail(
            "error: sync --all requires --yes to confirm the selected projects; nothing was synchronized",
        );
    }
    let cwd = match resolve_runtime_cwd(None) {
        Ok(path) => path,
        Err(error) => return fail(&error.to_string()),
    };
    let mut entries: Vec<(String, String, PathBuf, Option<String>)> = Vec::new();
    if let Some(file) = &options.workspace_file {
        let manifest =
            match hodei_boards_backlog::workspace::resolve_workspace_file(&cwd, Some(file)) {
                Ok(path) => path,
                Err(message) => return fail(&message),
            };
        let projects = match hodei_boards_backlog::workspace::read_workspace_projects(&manifest) {
            Ok(projects) => projects,
            Err(message) => return fail(&message),
        };
        for entry in projects {
            entries.push((entry.id.clone(), entry.id, entry.path, entry.error));
        }
    }
    for source in &options.sources {
        let root = PathBuf::from(source);
        let absolute = if root.is_absolute() {
            root.clone()
        } else {
            cwd.join(root)
        };
        entries.push((source.clone(), source.clone(), absolute, None));
    }
    let token_for = |key: &str, label: &str| -> Option<String> {
        options
            .token_for
            .iter()
            .find(|(entry_key, _)| entry_key == key || entry_key == label)
            .map(|(_, token)| token.clone())
            .or_else(|| options.token.clone())
    };
    let mut failure_by_label: std::collections::BTreeMap<String, serde_json::Value> =
        std::collections::BTreeMap::new();
    let mut jobs: Vec<crate::task_changes::SyncProjectJob> = Vec::new();
    for (label, key, path, entry_error) in &entries {
        if let Some(message) = entry_error {
            failure_by_label.insert(
                label.clone(),
                serde_json::json!({
                    "label": label, "tenant": "local", "ok": false,
                    "code": "PROJECT_UNREADABLE", "message": message, "report": null,
                }),
            );
            continue;
        }
        let Some(token) = token_for(key, label).filter(|v| !v.trim().is_empty()) else {
            failure_by_label.insert(
                label.clone(),
                serde_json::json!({
                    "label": label, "tenant": "local", "ok": false,
                    "code": "MISSING_TOKEN",
                    "message": "no --token or --token-for token selected for this project",
                    "report": null,
                }),
            );
            continue;
        };
        match ProjectContext::open(path) {
            Ok(project) => {
                let binding = crate::task_changes::local_binding(&project, &actor);
                jobs.push(crate::task_changes::SyncProjectJob {
                    label: label.clone(),
                    tenant: binding.tenant.clone(),
                    project,
                    token,
                    presented: binding,
                    staged: Vec::new(),
                    policy: policy.clone(),
                    now_unix: now,
                });
            }
            Err(error) => {
                failure_by_label.insert(
                    label.clone(),
                    serde_json::json!({
                        "label": label, "tenant": "local", "ok": false,
                        "code": "PROJECT_OPEN_FAILED", "message": error.to_string(),
                        "report": null,
                    }),
                );
            }
        }
    }
    let outcomes = crate::task_changes::sync_projects(jobs);
    let mut by_label: std::collections::BTreeMap<String, serde_json::Value> =
        std::collections::BTreeMap::new();
    let mut any_failed = !failure_by_label.is_empty();
    for outcome in &outcomes {
        if !outcome.ok {
            any_failed = true;
        }
        by_label.insert(outcome.label.clone(), sync_outcome_json(outcome));
    }
    by_label.extend(failure_by_label);
    let results: Vec<serde_json::Value> = entries
        .iter()
        .filter_map(|(label, _, _, _)| by_label.get(label).cloned())
        .collect();
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "mode": options.mode.as_str(),
                "dryRun": options.dry_run,
                "provisional": policy.is_provisional(),
                "results": results,
            }))
            .unwrap_or_else(|_| "null".to_string())
        );
    } else {
        for result in &results {
            let label = result["label"].as_str().unwrap_or("?");
            if result["ok"].as_bool().unwrap_or(false) {
                // Never a bare `ok`: a project that ran without error
                // may still be only applied locally and pending remote
                // confirmation (HDB-108).
                let headline = (!result["report"].is_null())
                    .then(|| crate::sync_presentation::present_sync_report(&result["report"]))
                    .map(|presentation| {
                        format!(
                            "state={} awaitingRemoteConfirmation={} confirmedByReceipt={}",
                            presentation.headline_state().as_str(),
                            presentation.awaiting_remote_confirmation,
                            presentation.confirmed_by_receipt
                        )
                    })
                    .unwrap_or_else(|| "state=prepared".to_string());
                println!("{label}: {headline}");
                if let Some(report) = result["report"].as_object() {
                    print_sync_report_plain(&serde_json::Value::Object(report.clone()));
                }
            } else {
                println!(
                    "{label}: failed code={} message={}",
                    result["code"].as_str().unwrap_or("?"),
                    result["message"].as_str().unwrap_or("?")
                );
            }
        }
    }
    if any_failed {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// Prints one plain line per recorded push ref (HDB-81),
/// mirroring the Git link lines of `hooks reconcile`.
fn print_push_publications(pushes: &[hodei_boards_core::PushPublication]) {
    for push in pushes {
        for record in &push.refs {
            let task = push.task_id.as_deref().unwrap_or("-");
            let by = record.confirmed_by.as_deref().unwrap_or("-");
            println!(
                "  push {} {} {} commit={} state={} by={} task={}",
                push.id.get(..8).unwrap_or(&push.id),
                push.remote_name.as_deref().unwrap_or("-"),
                record.remote_ref,
                record
                    .expected_commit
                    .get(..8)
                    .unwrap_or(&record.expected_commit),
                record.state.as_str(),
                by,
                task,
            );
            for diagnostic in &record.diagnostics {
                println!("    diagnostic: {diagnostic}");
            }
        }
        for diagnostic in &push.diagnostics {
            println!("    diagnostic: {diagnostic}");
        }
    }
}

/// Runs the internal `hooks commit-msg prepare|validate` plumbing
/// (HDB-83) invoked by the managed prepare-commit-msg/commit-msg
/// scripts. Informative suggestions go to stderr with exit 0; strict
/// violations and configuration errors exit 1 with the typed reason.
fn run_commit_msg_hook_command(args: &[String]) -> ExitCode {
    use hodei_boards_backlog::git_commit_msg::{run_commit_msg_hook, CommitMsgHookAction};
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        return print_help(HOOKS_HELP);
    }
    let [action, message_file] = args else {
        return fail("error: usage: hodei-boards hooks commit-msg prepare|validate <message-file>");
    };
    let action = match action.as_str() {
        "prepare" => CommitMsgHookAction::Prepare,
        "validate" => CommitMsgHookAction::Validate,
        other => {
            return fail(&format!(
                "error: unknown commit-msg action '{other}'\nRun 'hodei-boards hooks --help' for usage."
            ));
        }
    };
    let start = hooks_start_dir();
    match run_commit_msg_hook(&start, std::path::Path::new(message_file), action) {
        Ok(outcome) => {
            if let Some(warning) = outcome.warning {
                eprintln!("hodei-boards: {warning}");
            }
            ExitCode::SUCCESS
        }
        Err(error) => fail(&format!("hodei-boards commit-msg hook: {error}")),
    }
}

fn run_hooks(args: &[String]) -> ExitCode {
    use hodei_boards_backlog::git_hooks as hooks_api;
    let Some(command) = args.first() else {
        return print_help(HOOKS_HELP);
    };
    if matches!(command.as_str(), "-h" | "--help" | "help") {
        return print_help(HOOKS_HELP);
    }
    // HDB-83 plumbing for the managed prepare-commit-msg/commit-msg
    // scripts: `hooks commit-msg prepare|validate <message-file>`.
    // It takes positional arguments, so it is handled before the
    // option loop below and never opens a project (which could
    // write); it only reads Git configuration and staged paths.
    if command == "commit-msg" {
        return run_commit_msg_hook_command(&args[1..]);
    }
    if !matches!(
        command.as_str(),
        "status" | "doctor" | "install" | "uninstall" | "reconcile" | "verify-pushes"
    ) {
        return fail(&format!(
            "error: unknown hooks command '{command}'\nRun 'hodei-boards hooks --help' for usage."
        ));
    }
    let mut json = false;
    let mut integrate = false;
    for arg in &args[1..] {
        match arg.as_str() {
            "-h" | "--help" => return print_help(HOOKS_HELP),
            "--json" => json = true,
            "--plain" => json = false,
            "--integrate" if command == "install" => integrate = true,
            other => {
                return fail(&format!(
                    "error: unexpected argument '{other}' for hooks {command}"
                ));
            }
        }
    }
    let options = hooks_options(integrate);
    let start = hooks_start_dir();
    match command.as_str() {
        "status" => match hooks_api::inspect_hooks(&start, &options) {
            Ok(status) => {
                if json {
                    println!("{}", hooks_status_json(&status));
                } else {
                    print_hooks_status_plain(&status);
                }
                ExitCode::SUCCESS
            }
            Err(error) => fail(&error.to_string()),
        },
        "doctor" => match hooks_api::diagnose_hooks(&start, &options) {
            Ok(report) => {
                if json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "version": 1,
                            "status": hooks_status_json(&report.status),
                            "findings": report.findings,
                        })
                    );
                } else {
                    print_hooks_status_plain(&report.status);
                    if report.findings.is_empty() {
                        println!("Doctor: no hook findings.");
                    } else {
                        println!("Doctor findings:");
                        for finding in &report.findings {
                            match &finding.hook {
                                Some(hook) => {
                                    println!("  [{}] {}: {}", finding.code, hook, finding.message)
                                }
                                None => println!("  [{}] {}", finding.code, finding.message),
                            }
                        }
                    }
                }
                if report.has_findings() {
                    ExitCode::from(1)
                } else {
                    ExitCode::SUCCESS
                }
            }
            Err(error) => fail(&error.to_string()),
        },
        "install" => {
            match hooks_api::install_hooks(&start, &options) {
                Ok(outcome) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::json!({
                                "version": 1,
                                "hooks_dir": outcome.hooks_dir,
                                "manager": outcome.manager.as_str(),
                                "integrated": outcome.integrated,
                                "installed": outcome.installed,
                                "already_installed": outcome.already_installed,
                                "previous_preserved": outcome.previous_preserved,
                            })
                        );
                    } else {
                        println!("Hooks directory: {}", outcome.hooks_dir);
                        println!("Hook manager: {}", outcome.manager);
                        if outcome.integrated {
                            println!("Integration: explicit --integrate; manager configuration unchanged.");
                        }
                        for name in &outcome.installed {
                            println!("Installed {name}");
                        }
                        for name in &outcome.already_installed {
                            println!("Already installed {name} (unchanged)");
                        }
                        for name in &outcome.previous_preserved {
                            println!("Preserved previous {name} as {name}.hodei-boards-prev");
                        }
                        if outcome.installed.is_empty() && outcome.already_installed.is_empty() {
                            println!("No hooks installed.");
                        }
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => fail(&error.to_string()),
            }
        }
        "uninstall" => match hooks_api::uninstall_hooks(&start, &options) {
            Ok(outcome) => {
                let changed = !outcome.changed.is_empty();
                if json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "version": 1,
                            "removed": outcome.removed,
                            "restored_previous": outcome.restored_previous,
                            "preserved_foreign": outcome.preserved_foreign,
                            "changed": outcome.changed,
                            "missing_previous": outcome.missing_previous,
                        })
                    );
                } else {
                    for name in &outcome.removed {
                        println!("Removed {name}");
                    }
                    for name in &outcome.restored_previous {
                        println!("Restored previous {name}");
                    }
                    for name in &outcome.preserved_foreign {
                        println!("Preserved foreign {name} (untouched)");
                    }
                    for name in &outcome.changed {
                        println!(
                            "Changed since install {name}: preserved untouched; review it by hand"
                        );
                    }
                    for name in &outcome.missing_previous {
                        println!("Missing previous {name}: recorded previous hook was not found");
                    }
                    if outcome.removed.is_empty()
                        && outcome.preserved_foreign.is_empty()
                        && outcome.changed.is_empty()
                    {
                        println!("No managed hooks to remove.");
                    }
                }
                if changed {
                    ExitCode::from(1)
                } else {
                    ExitCode::SUCCESS
                }
            }
            Err(error) => fail(&error.to_string()),
        },
        "reconcile" => match hodei_boards_backlog::git_events::reconcile_git_events(&start) {
            Ok(report) => {
                if json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "version": 1,
                            "registry_path": report.registry_path,
                            "events_seen": report.events_seen,
                            "links_added": report.links_added,
                            "links": report
                                .links
                                .iter()
                                .map(|link| serde_json::to_value(link).unwrap_or(serde_json::Value::Null))
                                .collect::<Vec<_>>(),
                            "rewrites": report.rewrites,
                            "pushes_added": report.pushes_added,
                            "pushes": report
                                .pushes
                                .iter()
                                .map(|push| serde_json::to_value(push).unwrap_or(serde_json::Value::Null))
                                .collect::<Vec<_>>(),
                            "diagnostics": report.diagnostics,
                        })
                    );
                } else {
                    println!("Git registry: {}", report.registry_path);
                    println!(
                        "Events consumed: {} ({} links added, {} total)",
                        report.events_seen,
                        report.links_added,
                        report.links.len()
                    );
                    for link in &report.links {
                        let task = link.task_id.as_deref().unwrap_or("-");
                        let suggested = if link.suggested_task_ids.is_empty() {
                            String::new()
                        } else {
                            format!(" suggested={}", link.suggested_task_ids.join(","))
                        };
                        let state = if link.pending {
                            "pending"
                        } else if link.kind == hodei_boards_backlog::git_events::GitLinkKind::Merge
                            && !link.integrated
                        {
                            "unresolved"
                        } else {
                            "linked"
                        };
                        println!(
                            "  {} {} {} branch={} commit={} task={}{} source={} state={}",
                            link.kind.as_str(),
                            link.hook.as_deref().unwrap_or("-"),
                            link.id.get(..8).unwrap_or(&link.id),
                            link.branch.as_deref().unwrap_or("-"),
                            link.commit.as_deref().unwrap_or("-"),
                            task,
                            suggested,
                            link.source.as_str(),
                            state,
                        );
                        for diagnostic in &link.diagnostics {
                            println!("    diagnostic: {diagnostic}");
                        }
                    }
                    if !report.rewrites.is_empty() {
                        println!("Rewrites captured: {}", report.rewrites.len());
                        for pair in &report.rewrites {
                            println!("  rewrite {} -> {}", pair.old_commit, pair.new_commit);
                        }
                    }
                    if report.links.is_empty() {
                        println!("  No Git links recorded.");
                    }
                    if report.pushes.is_empty() {
                        println!("  No push attempts recorded.");
                    } else {
                        print_push_publications(&report.pushes);
                    }
                    for diagnostic in &report.diagnostics {
                        println!("Diagnostic: {diagnostic}");
                    }
                }
                ExitCode::SUCCESS
            }
            Err(error) => fail(&error.to_string()),
        },
        "verify-pushes" => match hodei_boards_backlog::git_events::verify_git_pushes(&start) {
            Ok(report) => {
                if json {
                    println!(
                        "{}",
                        serde_json::json!({
                            "version": 1,
                            "registry_path": report.registry_path,
                            "queries_run": report.queries_run,
                            "transitions": report.transitions,
                            "pushes": report
                                .pushes
                                .iter()
                                .map(|push| serde_json::to_value(push).unwrap_or(serde_json::Value::Null))
                                .collect::<Vec<_>>(),
                            "diagnostics": report.diagnostics,
                        })
                    );
                } else {
                    println!("Git push registry: {}", report.registry_path);
                    println!(
                        "Remote queries: {} ({} transitions, {} attempts)",
                        report.queries_run,
                        report.transitions,
                        report.pushes.len()
                    );
                    print_push_publications(&report.pushes);
                    if report.pushes.is_empty() {
                        println!("  No push attempts recorded.");
                    }
                    for diagnostic in &report.diagnostics {
                        println!("Diagnostic: {diagnostic}");
                    }
                }
                ExitCode::SUCCESS
            }
            Err(error) => fail(&error.to_string()),
        },
        _ => fail("error: unknown hooks command"),
    }
}
const WORKTREE_HELP: &str = "Usage: hodei-boards worktree <command> [options]\n       hodei-boards start --worktree <taskId> [options]\n\nPrepare, verify and clean up the linked worktrees of one task across\nseveral repositories (HDB-86 / DIST-WT1). The start binds the task, one\ndeclared session and every affected repository through the existing\nnative claim (source + task scope): the manifest is durable before the\nfirst tree is created, so a failure on a later repository leaves the\nearlier trees and the reservation standing and the same start resumes\nwithout duplicating them. Inspect verifies the pinned checkout identity\n(HDB-69) from any prepared folder and changes nothing. Cleanup previews\nevery decision first and, only with --yes, removes registered, clean,\nidentity-matching trees through `git worktree remove` without --force:\ndirty, moved, foreign, locked or other-session trees are preserved,\nforeign files are never deleted, and a lease timeout never releases a\nsession. The own reservation is released only when every tree is gone.\n\nCommands:\n  start <taskId> --session <id> --actor <name> --repo <path> ...\n  inspect <taskId> [--session <id>]\n  cleanup <taskId> --session <id> --actor <name> [--yes]\n\nOptions:\n  --json          Versioned JSON output\n  --plain         Plain text output (default)\n  --cwd <path>    Directory to resolve the binding from (inspect/cleanup)\n  -h, --help      Display this help\n";

const WORKTREE_START_HELP: &str = "Usage: hodei-boards worktree start <taskId> --session <id> --actor <name> --repo <path> [--repo <path> ...] [options]\n       hodei-boards start --worktree <taskId> --session <id> --actor <name> --repo <path> [...] [options]\n\nPrepare one linked worktree per affected repository for a task held by\nthe declared actor in the declared session. The task must exist in the\nprimary project opened from the working directory. Re-running the same\nstart resumes a partial preparation: registered trees of this session\nare reused, never duplicated, and a contended reservation or another\nsession's binding creates and changes nothing.\n\nOptions:\n  --session <id>        Declared session identifier (required)\n  --actor <name>        Declared local actor (required)\n  --repo <path>         Affected Git repository (repeatable, required)\n  --worktrees-dir <p>   Parent directory for the new trees\n  --branch <name>       Branch for every tree (default hodei/<task>)\n  --ttl <seconds>       Reservation lease time-to-live (default 3600)\n  --json                Versioned JSON output\n  --plain               Plain text output (default)\n  -h, --help            Display this help\n\nExit 1 when the reservation is contended, a destination is foreign, or\npreparation stops partway (the report then names the trees that are\nready and the failure that stopped the start).\n";

const WORKTREE_INSPECT_HELP: &str = "Usage: hodei-boards worktree inspect <taskId> [--session <id>] [options]\n\nVerify the binding of a task from any prepared folder without changing\nanything: per repository it reports the pinned checkout identity\n(common Git directory, worktree root, branch), registration, dirtiness\nand classification, plus the live reservation. A lease past its expiry\nis reported as expired-unconfirmed: expiry never proves a stop.\n\nOptions:\n  --session <id>    Session to inspect (required when several bind the task)\n  --cwd <path>      Directory to resolve the binding from\n  --json            Versioned JSON output\n  --plain           Plain text output (default)\n  -h, --help        Display this help\n";

const WORKTREE_CLEANUP_HELP: &str = "Usage: hodei-boards worktree cleanup <taskId> --session <id> --actor <name> [--yes] [options]\n\nPreview or remove the worktrees bound to one task session. Without\n--yes this only previews: nothing is removed and the reservation is\nnever released. With --yes, only registered, identity-matching, clean\ntrees are removed through `git worktree remove` without --force;\ndirty, moved, foreign, locked or other-session trees are preserved\nuntouched and foreign files are never deleted. The reservation is\nreleased only when every tree is gone; a preserved tree keeps the\nbinding so the session can resume.\n\nOptions:\n  --session <id>    Owning session identifier (required)\n  --actor <name>    Owning declared actor (required)\n  --yes             Confirm the previewed removals\n  --cwd <path>      Directory to resolve the binding from\n  --json            Versioned JSON output\n  --plain           Plain text output (default)\n  -h, --help        Display this help\n\nExit 1 on a confirmed cleanup that preserves any tree.\n";

fn worktree_absolute(path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut result = PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                result.pop();
            }
            other => result.push(other.as_os_str()),
        }
    }
    result
}

fn resolve_task_worktree_binding(
    start_dir: &Path,
    task_id: &str,
    session_id: Option<&str>,
) -> Result<(ProjectContext, hodei_boards_backlog::TaskWorktreeManifest), String> {
    use hodei_boards_backlog::workspace as wt;
    // Discovery needs only the checkout identity of the folder:
    // opening a project here could rewrite its configuration and
    // dirty the very tree being inspected.
    let mut commons: Vec<PathBuf> = Vec::new();
    if let Some(identity) = hodei_boards_backlog::project::checkout_identity_at(start_dir) {
        if let Some(common) = identity.common_dir {
            if !commons.contains(&common) {
                commons.push(common);
            }
        }
    }
    let mut found: Vec<hodei_boards_backlog::TaskWorktreeManifest> = Vec::new();
    for common in &commons {
        for manifest in
            wt::list_task_worktree_manifests(common, task_id).map_err(|error| error.to_string())?
        {
            if session_id.is_some_and(|session| session != manifest.session_id) {
                continue;
            }
            if !found
                .iter()
                .any(|seen: &hodei_boards_backlog::TaskWorktreeManifest| {
                    seen.task_id == manifest.task_id && seen.session_id == manifest.session_id
                })
            {
                found.push(manifest);
            }
        }
    }
    let manifest = match found.len() {
        0 => {
            return Err(hodei_boards_backlog::TaskWorktreeError::ManifestNotFound {
                task_id: task_id.to_string(),
                session_id: session_id.map(str::to_string),
            }
            .to_string());
        }
        1 => match found.pop() {
            Some(manifest) => manifest,
            None => {
                return Err(hodei_boards_backlog::TaskWorktreeError::ManifestNotFound {
                    task_id: task_id.to_string(),
                    session_id: session_id.map(str::to_string),
                }
                .to_string());
            }
        },
        _ => {
            let mut sessions: Vec<String> = found.iter().map(|m| m.session_id.clone()).collect();
            sessions.sort();
            return Err(hodei_boards_backlog::TaskWorktreeError::AmbiguousSessions {
                task_id: task_id.to_string(),
                sessions,
            }
            .to_string());
        }
    };
    let project =
        ProjectContext::open(&manifest.primary_root).map_err(|error| error.to_string())?;
    Ok((project, manifest))
}

fn run_worktree_start(args: &[String]) -> ExitCode {
    use hodei_boards_backlog::workspace as wt;
    let mut task_id: Option<String> = None;
    let mut session_id: Option<String> = None;
    let mut actor: Option<String> = None;
    let mut repos: Vec<PathBuf> = Vec::new();
    let mut worktrees_dir: Option<PathBuf> = None;
    let mut branch: Option<String> = None;
    let mut ttl_secs: i64 = 3_600;
    let mut json = false;
    let mut index = 0;
    while index < args.len() {
        let arg = &args[index];
        match arg.as_str() {
            "-h" | "--help" => return print_help(WORKTREE_START_HELP),
            "--json" => json = true,
            "--plain" => json = false,
            "--session" => match next_value(args, &mut index, "--session") {
                Ok(value) => session_id = Some(value),
                Err(code) => return code,
            },
            "--actor" => match next_value(args, &mut index, "--actor") {
                Ok(value) => actor = Some(value),
                Err(code) => return code,
            },
            "--repo" => match next_value(args, &mut index, "--repo") {
                Ok(value) => repos.push(PathBuf::from(value)),
                Err(code) => return code,
            },
            "--worktrees-dir" => match next_value(args, &mut index, "--worktrees-dir") {
                Ok(value) => worktrees_dir = Some(PathBuf::from(value)),
                Err(code) => return code,
            },
            "--branch" => match next_value(args, &mut index, "--branch") {
                Ok(value) => branch = Some(value),
                Err(code) => return code,
            },
            "--ttl" => match next_value(args, &mut index, "--ttl") {
                Ok(value) => match value.trim().parse::<i64>() {
                    Ok(parsed) => ttl_secs = parsed,
                    Err(_) => {
                        return fail(&format!(
                            "error: invalid --ttl value '{value}' for 'worktree start'"
                        ));
                    }
                },
                Err(code) => return code,
            },
            other if other.starts_with('-') => {
                return fail(&format!(
                    "error: unexpected argument '{other}' for 'worktree start'"
                ));
            }
            other => {
                if task_id.is_some() {
                    return fail(&format!(
                        "error: unexpected argument '{other}' for 'worktree start'"
                    ));
                }
                task_id = Some(other.to_string());
            }
        }
        index += 1;
    }
    let (Some(task_id), Some(session_id), Some(actor)) = (task_id, session_id, actor) else {
        return fail(&format!(
            "error: 'worktree start' requires <taskId>, --session <id> and --actor <name>\n\n{WORKTREE_START_HELP}"
        ));
    };
    if repos.is_empty() {
        return fail("error: 'worktree start' requires at least one --repo <path>");
    }
    let project = match ProjectContext::open_runtime(None) {
        Ok(project) => project,
        Err(error) => return fail(&error.to_string()),
    };
    let request = wt::TaskWorktreeStartRequest {
        task_id,
        session_id,
        actor,
        repos: repos
            .iter()
            .map(|source| wt::TaskWorktreeRepoRequest {
                source: worktree_absolute(source),
                branch: None,
            })
            .collect(),
        worktrees_dir: worktrees_dir.map(|dir| worktree_absolute(&dir)),
        branch,
        ttl_secs,
        now_unix: hodei_boards_backlog::claims::now_unix(),
    };
    match wt::start_task_worktrees(&project, &request) {
        Ok(report) => {
            if json {
                println!("{}", wt::task_worktree_start_json(&report));
            } else {
                print!("{}", wt::render_task_worktree_start_plain(&report));
            }
            ExitCode::SUCCESS
        }
        Err(hodei_boards_backlog::TaskWorktreeError::PartialFailure(report)) => {
            if json {
                println!("{}", wt::task_worktree_start_json(&report));
            } else {
                print!("{}", wt::render_task_worktree_start_plain(&report));
            }
            eprintln!(
                "error: {}",
                hodei_boards_backlog::TaskWorktreeError::PartialFailure(report)
            );
            ExitCode::from(1)
        }
        Err(error) => fail(&error.to_string()),
    }
}

fn run_worktree_start_alias(args: &[String]) -> ExitCode {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
        && !args.iter().any(|arg| arg == "--worktree")
    {
        return print_help(WORKTREE_START_HELP);
    }
    if !args.iter().any(|arg| arg == "--worktree") {
        return fail(
            "error: 'start' requires --worktree to prepare task worktrees; use 'hodei-boards worktree --help'",
        );
    }
    let rest: Vec<String> = args
        .iter()
        .filter(|arg| arg.as_str() != "--worktree")
        .cloned()
        .collect();
    run_worktree_start(&rest)
}

fn run_worktree(args: &[String]) -> ExitCode {
    use hodei_boards_backlog::workspace as wt;
    let Some(command) = args.first() else {
        return print_help(WORKTREE_HELP);
    };
    if matches!(command.as_str(), "-h" | "--help" | "help") {
        return print_help(WORKTREE_HELP);
    }
    match command.as_str() {
        "start" => run_worktree_start(&args[1..]),
        "inspect" => {
            let mut task_id: Option<String> = None;
            let mut session_id: Option<String> = None;
            let mut cwd: Option<PathBuf> = None;
            let mut json = false;
            let mut index = 1;
            while index < args.len() {
                let arg = &args[index];
                match arg.as_str() {
                    "-h" | "--help" => return print_help(WORKTREE_INSPECT_HELP),
                    "--json" => json = true,
                    "--plain" => json = false,
                    "--session" => match next_value(args, &mut index, "--session") {
                        Ok(value) => session_id = Some(value),
                        Err(code) => return code,
                    },
                    "--cwd" => match next_value(args, &mut index, "--cwd") {
                        Ok(value) => cwd = Some(PathBuf::from(value)),
                        Err(code) => return code,
                    },
                    other if other.starts_with('-') => {
                        return fail(&format!(
                            "error: unexpected argument '{other}' for 'worktree inspect'"
                        ));
                    }
                    other => {
                        if task_id.is_some() {
                            return fail(&format!(
                                "error: unexpected argument '{other}' for 'worktree inspect'"
                            ));
                        }
                        task_id = Some(other.to_string());
                    }
                }
                index += 1;
            }
            let Some(task_id) = task_id else {
                return fail("error: 'worktree inspect' requires <taskId>");
            };
            let start_dir = cwd.unwrap_or_else(|| {
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
            });
            let (project, manifest) = match resolve_task_worktree_binding(
                &start_dir,
                &task_id,
                session_id.as_deref(),
            ) {
                Ok(pair) => pair,
                Err(message) => return fail(&message),
            };
            match wt::inspect_task_worktree_manifest(
                &project,
                &manifest,
                hodei_boards_backlog::claims::now_unix(),
            ) {
                Ok(report) => {
                    if json {
                        println!("{}", wt::task_worktree_inspect_json(&report));
                    } else {
                        print!("{}", wt::render_task_worktree_inspect_plain(&report));
                    }
                    ExitCode::SUCCESS
                }
                Err(error) => fail(&error.to_string()),
            }
        }
        "cleanup" => {
            let mut task_id: Option<String> = None;
            let mut session_id: Option<String> = None;
            let mut actor: Option<String> = None;
            let mut cwd: Option<PathBuf> = None;
            let mut confirm = false;
            let mut json = false;
            let mut index = 1;
            while index < args.len() {
                let arg = &args[index];
                match arg.as_str() {
                    "-h" | "--help" => return print_help(WORKTREE_CLEANUP_HELP),
                    "--json" => json = true,
                    "--plain" => json = false,
                    "--yes" => confirm = true,
                    "--session" => match next_value(args, &mut index, "--session") {
                        Ok(value) => session_id = Some(value),
                        Err(code) => return code,
                    },
                    "--actor" => match next_value(args, &mut index, "--actor") {
                        Ok(value) => actor = Some(value),
                        Err(code) => return code,
                    },
                    "--cwd" => match next_value(args, &mut index, "--cwd") {
                        Ok(value) => cwd = Some(PathBuf::from(value)),
                        Err(code) => return code,
                    },
                    other if other.starts_with('-') => {
                        return fail(&format!(
                            "error: unexpected argument '{other}' for 'worktree cleanup'"
                        ));
                    }
                    other => {
                        if task_id.is_some() {
                            return fail(&format!(
                                "error: unexpected argument '{other}' for 'worktree cleanup'"
                            ));
                        }
                        task_id = Some(other.to_string());
                    }
                }
                index += 1;
            }
            let (Some(task_id), Some(session_id), Some(actor)) =
                (task_id, session_id, actor)
            else {
                return fail(
                    "error: 'worktree cleanup' requires <taskId>, --session <id> and --actor <name>",
                );
            };
            let start_dir = cwd.unwrap_or_else(|| {
                std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
            });
            let (project, manifest) = match resolve_task_worktree_binding(
                &start_dir,
                &task_id,
                Some(&session_id),
            ) {
                Ok(pair) => pair,
                Err(message) => return fail(&message),
            };
            let request = wt::TaskWorktreeCleanupRequest {
                task_id: manifest.task_id.clone(),
                session_id,
                actor,
                confirm,
                now_unix: hodei_boards_backlog::claims::now_unix(),
            };
            match wt::cleanup_task_worktree_manifest(&project, &manifest, &request) {
                Ok(report) => {
                    if json {
                        println!("{}", wt::task_worktree_cleanup_json(&report));
                    } else {
                        print!("{}", wt::render_task_worktree_cleanup_plain(&report));
                    }
                    if !report.confirmed || report.is_complete() {
                        ExitCode::SUCCESS
                    } else {
                        ExitCode::from(1)
                    }
                }
                Err(error) => fail(&error.to_string()),
            }
        }
        other => fail(&format!(
            "error: unknown worktree command '{other}'\nRun 'hodei-boards worktree --help' for usage."
        )),
    }
}
const DOCTOR_HELP: &str = "Usage: hodei-boards doctor [--fix] [--yes] [--support] [--metrics] [--json]\n\nDiagnose duplicate task, document and decision identities, self-referential and cyclic\ndependencies, archived task files stored outside the archive folder, and task files that\ncannot be read.\n\nOptions:\n  --fix   Apply the displayed duplicate task ID repair and archived task move\n  --yes   Confirm --fix without an interactive prompt\n  --support  Print a redacted support bundle for an issue report (HDB-302): versions,\n        platform/glibc, project and config paths, record counts, corpus finding\n        counts and local channel health. Task titles, task bodies, file names inside\n        the corpus and secrets are never included. Cannot combine with --fix/--yes.\n  --metrics  Print board-index measurements for this corpus (HDB-370): corpus size,\n        cold build time, cache hits/misses/opens, warm p50/p95 per board endpoint,\n        process RSS and the declared budgets. Numbers only: no task titles, bodies\n        or file names. Cannot combine with --fix/--yes/--support.\n  --json  With --support, print the bundle as JSON (HDB-422): the same redacted\n        content plus per-check codes, causes and actions for PATH, port,\n        directory write bits and the task cache, and the effective\n        configuration with each value origin. Cannot be used without --support.\n  -h, --help  Display this help\n\nEffects:\n  Without --fix the command only reads the corpus. With --fix and --yes it renames the\n  duplicate task files that the preview named, rewrites their identity and moves the\n  archived task files into the archive folder, creating that folder when the corpus\n  does not have it. Records that are not named by the preview are never rewritten,\n  and a corpus that changed after the preview is left untouched and reported.\n  Exit 1 when the corpus holds findings that make lookups unreliable.\n  With --support the bundle is printed and the command exits 0 when a project was\n  resolved (corpus findings are reported as counts, not as failure), or 1 when no\n  project resolves (the bundle still prints what could be collected).\n  The support bundle also reports local environment checks (HDB-422): PATH, the\n  configured port, write bits on the backlog, tasks and cache directories, and\n  the task cache file validated with the real decoder. Each check carries a\n  stable code, a cause and an action, and diagnosis writes nothing. With\n  --fix --yes the classic doctor additionally moves a damaged cache file into\n  a doctor-backup directory beside it (reversible, never deleted); PATH and\n  port findings are informative in --support only and do not change the\n  classic exit code.\n  With --metrics the measurements are printed and the command exits 0 when the corpus\n  and warm p95 values are within the declared budgets, or 1 when a budget is exceeded\n  (the printed verdict names the breach; no page is claimed as served).\n";

const CLEANUP_HELP: &str = "Usage: hodei-boards cleanup [--age <days>] [--yes] [--dry-run]\n\nArchive the tasks that are in the terminal status, optionally filtered by age.\n\nOptions:\n  --age <days>  Minimum age in days (0 accepts any age, default 0)\n  --yes         Confirm the selection and archive it\n  --dry-run     Show the selection without archiving anything\n  -h, --help    Display this help\n\nEffects:\n  Without --yes nothing is archived: the run is cancelled before any write, so a\n  routine cleanup never empties the board.\n";

/// Runs the doctor command over the local corpus.
fn run_doctor(args: &[String]) -> ExitCode {
    let mut fix = false;
    let mut yes = false;
    let mut support = false;
    let mut metrics = false;
    let mut json = false;
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return print_help(DOCTOR_HELP),
            "--fix" => fix = true,
            "--yes" => yes = true,
            "--support" => support = true,
            "--metrics" => metrics = true,
            "--json" => json = true,
            other => return fail(&format!("error: unexpected argument '{other}'")),
        }
    }
    if support && (fix || yes) {
        eprintln!("--support cannot be combined with --fix or --yes.");
        return ExitCode::from(1);
    }
    if metrics && (fix || yes || support) {
        eprintln!("--metrics cannot be combined with --fix, --yes or --support.");
        return ExitCode::from(1);
    }
    if json && !support {
        eprintln!("--json can only be used together with --support.");
        return ExitCode::from(1);
    }
    if support {
        return run_doctor_support(json);
    }
    if metrics {
        return run_doctor_metrics();
    }
    if yes && !fix {
        eprintln!("--yes can only be used together with --fix.");
        return ExitCode::from(1);
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    // HDB-422: snapshot the environment (above all the cache file)
    // before any task load can rebuild it.
    let env_snapshot = doctor_env::collect(Some(&project));
    let cache_plan = doctor_env::cache_repair_plan(&env_snapshot, &project.tasks_dir());
    let has_env_findings = env_snapshot.checks.iter().any(doctor_env::is_blocking);
    let handlers = DoctorHandlers::new(project);
    let report = match handlers.diagnose() {
        Ok(report) => report,
        Err(error) => return fail(&support_redact(&error.to_string())),
    };
    let plan = match handlers.preview_repair() {
        Ok(plan) => plan,
        Err(error) => return fail(&support_redact(&error.to_string())),
    };
    if let Some(prefix) = report.reserved_task_prefix.as_deref() {
        eprintln!(
            "Task prefix \"{prefix}\" collides with a reserved prefix (draft, doc, decision); tasks are misrouted as that entity type."
        );
        eprintln!(
            "There is no automated migration. Rename the affected task files and IDs to a non-reserved prefix, then set task_prefix in the project config file to match."
        );
        if fix {
            eprintln!("Resolve the reserved task prefix before running --fix.");
            return ExitCode::from(1);
        }
    }
    let archive_directory = archive_directory(&handlers);
    let has_findings = report.has_findings();
    let archived_outside = report.archived_outside.len() + report.blocked_archived.len();
    if !has_findings && report.reserved_task_prefix.is_none() {
        println!("No duplicate IDs, self-referential dependencies, or dependency cycles found.");
    }
    if !has_findings && archived_outside == 0 && !has_env_findings {
        return ExitCode::SUCCESS;
    }
    print_duplicate_repair_plan(&report, &plan);
    print_unreadable_task_report(&report);
    print_content_identity_report(&report);
    print_draft_identity_report(&report);
    print_dependency_defects_report(&report);
    print_archived_task_move_plan(&report, &archive_directory, !plan.changes.is_empty());
    if has_env_findings {
        println!("\nEnvironment findings (diagnosis wrote nothing):");
        for line in doctor_env::render_check_lines(&env_snapshot, doctor_env::is_blocking) {
            println!("{line}");
        }
        if let Some(cache_plan) = &cache_plan {
            println!("\nDamaged cache repair preview (no files changed):");
            println!(
                "  {} -> {}",
                support_redact(&support_collapse_home(&cache_plan.cache_file)),
                support_redact(&support_collapse_home(&cache_plan.backup_file))
            );
        }
    }
    if !fix {
        if !plan.changes.is_empty() {
            if plan.repairable() {
                println!("\nRun 'backlog doctor --fix' to apply this repair after reviewing the preview.");
            } else {
                println!("\nResolve the blocked reasons above, then run 'backlog doctor' again.");
            }
        }
        if cache_plan.is_some() {
            println!("\nRun 'hodei-boards doctor --fix --yes' to move the damaged cache file into its reversible doctor-backup directory.");
        }
        if has_findings || has_env_findings {
            return ExitCode::from(1);
        }
        return ExitCode::SUCCESS;
    }
    let repairs_duplicates = !plan.changes.is_empty();
    let moves_archived_tasks = if repairs_duplicates {
        archived_outside > 0
    } else {
        !report.archived_outside.is_empty()
    };
    if !repairs_duplicates && !moves_archived_tasks && cache_plan.is_none() {
        eprintln!("The reported findings cannot be repaired automatically; resolve them by hand.");
        return ExitCode::from(1);
    }
    if repairs_duplicates && !plan.repairable() {
        return ExitCode::from(1);
    }
    if !yes {
        eprintln!(
            "Interactive confirmation is unavailable. Review the preview, then use --fix --yes."
        );
        return ExitCode::from(1);
    }
    let outcome = if repairs_duplicates || moves_archived_tasks {
        match handlers.apply_repair(&plan) {
            Ok(outcome) => outcome,
            Err(error) => return fail(&support_redact(&error.to_string())),
        }
    } else {
        // HDB-422: cache-only repair must not touch the corpus.
        RepairOutcome::default()
    };
    let repair_failed = !outcome.failures.is_empty();
    for failure in &outcome.failures {
        eprintln!(
            "Repair of {} failed: {}",
            failure.path,
            support_redact(&failure.reason)
        );
    }
    if !outcome.repaired.is_empty() {
        println!(
            "\nRepaired {}.",
            pluralize_files(outcome.repaired.len(), "duplicate task")
        );
        for change in &outcome.repaired {
            println!(
                "  {} -> {} ({} -> {})",
                change.source_path, change.target_path, change.old_id, change.new_id
            );
        }
        if !plan.references.is_empty() {
            println!(
                "Review the {} reported reference {}; they were intentionally not changed.",
                plan.references.len(),
                if plan.references.len() == 1 {
                    "line"
                } else {
                    "lines"
                }
            );
        }
        // The claim is only made over the corpus as it is after the repair:
        // a candidate that failed leaves its duplicate in place.
        let remaining = handlers
            .diagnose()
            .map(|report| report.duplicate_tasks.len())
            .unwrap_or(0);
        if remaining == 0 {
            println!("Verification passed: no duplicate task IDs remain.");
        } else {
            println!(
                "Verification found {} duplicate task ID {} still to repair; run 'backlog doctor' again.",
                remaining,
                if remaining == 1 { "group" } else { "groups" }
            );
        }
    }
    if !outcome.moved.is_empty() {
        let destination = outcome
            .moved
            .first()
            .map(|movement| {
                movement
                    .target_path
                    .rsplit_once('/')
                    .map(|(directory, _)| directory.to_string())
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        println!(
            "\nMoved {} into {}.",
            pluralize_files(outcome.moved.len(), "archived task"),
            destination
        );
    }
    let mut cache_failed = false;
    if let Some(cache_plan) = &cache_plan {
        match doctor_env::apply_cache_repair(cache_plan) {
            Ok(doctor_env::CacheRepairOutcome::Moved) => println!(
                "\nMoved damaged cache file to {} (reversible; the reader rebuilds the cache on the next large load).",
                support_redact(&support_collapse_home(&cache_plan.backup_file))
            ),
            Ok(doctor_env::CacheRepairOutcome::AlreadyValid) => println!(
                "\nThe damaged cache file was already rebuilt by the reader; nothing to move."
            ),
            Ok(doctor_env::CacheRepairOutcome::AlreadyGone) => println!(
                "\nThe damaged cache file is already gone; nothing to move."
            ),
            Err(error) => {
                eprintln!("Cache repair failed: {}", support_redact(&error));
                cache_failed = true;
            }
        }
    }
    if !report.duplicate_documents.is_empty()
        || !report.missing_document_ids.is_empty()
        || !report.unreadable_documents.is_empty()
        || !report.duplicate_decisions.is_empty()
        || !report.missing_decision_ids.is_empty()
        || !report.unreadable_decisions.is_empty()
    {
        println!("Document and decision findings remain diagnostic-only and still require manual review.");
        return ExitCode::from(1);
    }
    if !report.duplicate_drafts.is_empty()
        || !report.drifted_drafts.is_empty()
        || !report.unreadable_drafts.is_empty()
    {
        println!("Draft identity findings remain diagnostic-only and still require manual review.");
        return ExitCode::from(1);
    }
    if !report.unreadable_tasks.is_empty() {
        println!("Unreadable task files remain diagnostic-only and still require manual repair.");
        return ExitCode::from(1);
    }
    if repair_failed || cache_failed {
        return ExitCode::from(1);
    }
    ExitCode::SUCCESS
}

/// Counts files with the noun the upstream contract uses.
fn pluralize_files(count: usize, noun: &str) -> String {
    format!(
        "{count} {noun} {}",
        if count == 1 { "file" } else { "files" }
    )
}
/// Prints the duplicate identity warning and the repair preview.
fn print_duplicate_repair_plan(report: &DoctorReport, plan: &RepairPlan) {
    if report.duplicate_tasks.is_empty() {
        return;
    }
    let files: usize = report
        .duplicate_tasks
        .iter()
        .map(|group| group.paths.len())
        .sum();
    println!(
        "WARNING: {} duplicate task ID {} {} files.",
        report.duplicate_tasks.len(),
        if report.duplicate_tasks.len() == 1 {
            "group affects"
        } else {
            "groups affect"
        },
        files
    );
    println!("Until the duplicates are repaired, 'backlog task list', 'backlog search' and 'backlog board export' exit with an error, and their output may be incomplete.");
    println!("A command that names an ID listed below is refused as ambiguous; commands that name other task IDs keep working.");
    for group in &report.duplicate_tasks {
        println!("  {}:", group.id);
        for path in &group.paths {
            println!("    - {path}");
        }
    }
    println!("Run 'backlog doctor' to preview a safe, human-readable repair.");
    println!("\nRepair preview (no files changed):");
    for change in &plan.changes {
        println!("  {}", change.source_path);
        println!("    {} -> {}", change.old_id, change.new_id);
        println!("    new path: {}", change.target_path);
    }
    if !plan.references.is_empty() {
        println!("\nReferences requiring human review after repair:");
        for reference in &plan.references {
            println!(
                "  {}:{} [{}]",
                reference.path,
                reference.line,
                reference.ids.join(", ")
            );
            if !reference.text.is_empty() {
                // HDB-302: reference lines come from corpus files and may
                // carry secrets; redact credential-looking values before
                // printing. Ordinary review text passes through unchanged.
                println!("    {}", support_redact(&reference.text));
            }
        }
        println!(
            "These references are not changed automatically because the original ID is ambiguous."
        );
    } else {
        println!(
            "\nNo textual references to the duplicate IDs were found in backlog Markdown files."
        );
    }
    if !plan.blocked_reasons.is_empty() {
        println!("\nRepair is blocked:");
        for reason in &plan.blocked_reasons {
            println!("  - {}", support_redact(reason));
        }
    }
}

/// Prints the task files the doctor could not read.
fn print_unreadable_task_report(report: &DoctorReport) {
    if report.unreadable_tasks.is_empty() {
        return;
    }
    println!("\nUnreadable task files or directories:");
    for record in &report.unreadable_tasks {
        println!(
            "  - {} ({})",
            record.path,
            support_redact(&record.reason)
        );
    }
    println!("Repair the file contents or its permissions; identity could not be checked for these tasks.");
}

/// Prints the document and decision identity findings.
fn print_content_identity_report(report: &DoctorReport) {
    let sections: [(&str, &[DuplicateIdGroup], &[String], &[UnreadableRecord]); 2] = [
        (
            "document",
            &report.duplicate_documents,
            &report.missing_document_ids,
            &report.unreadable_documents,
        ),
        (
            "decision",
            &report.duplicate_decisions,
            &report.missing_decision_ids,
            &report.unreadable_decisions,
        ),
    ];
    for (label, duplicates, missing, unreadable) in sections {
        if !duplicates.is_empty() {
            println!("\nDuplicate {label} IDs (diagnostic only):");
            for group in duplicates {
                println!("  {}:", group.id);
                for path in &group.paths {
                    println!("    - {path}");
                }
            }
            println!("Give each file a unique id; {label} lookups for these IDs stay blocked until then.");
        }
        if !missing.is_empty() {
            println!("\nMalformed {label} files without an id in frontmatter:");
            for path in missing {
                println!("  - {path}");
            }
            println!("Add an id to each file; these {label}s cannot be addressed until then.");
        }
        if !unreadable.is_empty() {
            println!("\nUnreadable {label} files or directories:");
            for record in unreadable {
                println!("  - {}", record.path);
            }
            println!("Repair the frontmatter or file permissions; identity could not be checked for these {label}s.");
        }
    }
}

/// Prints the draft identity findings.
fn print_draft_identity_report(report: &DoctorReport) {
    if !report.duplicate_drafts.is_empty() {
        println!("\nDuplicate draft IDs (diagnostic only):");
        for group in &report.duplicate_drafts {
            println!("  {}:", group.id);
            for path in &group.paths {
                println!("    - {path}");
            }
        }
        println!("Rename one file to a distinct numeric id, then make its frontmatter agree.");
    }
    if !report.drifted_drafts.is_empty() {
        println!("\nDrifted draft files (frontmatter id does not match filename):");
        for drift in &report.drifted_drafts {
            println!(
                "  - {}: frontmatter declares {}, filename declares {}",
                drift.path, drift.frontmatter_id, drift.filename_id
            );
        }
        println!("Fix the frontmatter id or rename each file so they agree.");
    }
    if !report.unreadable_drafts.is_empty() {
        println!("\nUnreadable draft files or directories:");
        for record in &report.unreadable_drafts {
            println!("  - {}", record.path);
        }
        println!("Repair the YAML/frontmatter or file permissions; identity could not be checked for these drafts.");
    }
}

/// Prints the self-referential and cyclic dependency findings.
fn print_dependency_defects_report(report: &DoctorReport) {
    if !report.self_dependencies.is_empty() {
        println!("\nSelf-referential dependencies (diagnostic only):");
        for finding in &report.self_dependencies {
            let spelling = if finding.dependency == finding.task_id {
                String::new()
            } else {
                format!(" (recorded as \"{}\")", finding.dependency)
            };
            println!("  - {} depends on itself{spelling}", finding.task_id);
        }
        println!("Rewrite the task's dependencies without its own ID: 'backlog task edit <id> --dep <ids>' (or --clear-deps). Restore an archived task first: 'backlog task restore <id>'.");
    }
    if !report.dependency_cycles.is_empty() {
        println!("\nDependency cycles (diagnostic only):");
        for cycle in &report.dependency_cycles {
            println!("  - {}", cycle.join(" -> "));
        }
        println!("Break each cycle by rewriting one task's dependencies: 'backlog task edit <id> --dep <ids>' (or --clear-deps). Restore an archived task first: 'backlog task restore <id>'.");
    }
    if !report.missing_dependencies.is_empty() {
        println!("\nMissing dependencies (diagnostic only):");
        for finding in &report.missing_dependencies {
            println!(
                "  - {} depends on missing {}",
                finding.task_id, finding.dependency
            );
        }
        println!("Update the task's dependencies to reference existing tasks: 'backlog task edit <id> --dep <ids>' (or --clear-deps).");
    }
}

/// Prints the archived task files stored outside the archive folder.
fn print_archived_task_move_plan(
    report: &DoctorReport,
    archive_directory: &str,
    duplicate_ids_pending: bool,
) {
    if !report.archived_outside.is_empty() {
        println!(
            "\n{} stored outside {archive_directory}:",
            pluralize_files(report.archived_outside.len(), "archived task")
        );
        for movement in report.archived_outside.iter().take(5) {
            println!("  {}", movement.source_path);
        }
        if report.archived_outside.len() > 5 {
            println!("  ... and {} more", report.archived_outside.len() - 5);
        }
        if duplicate_ids_pending {
            println!("They are moved into {archive_directory} once the duplicate task IDs above are repaired. File names and task IDs stay the same.");
        } else {
            println!("'backlog doctor --fix' moves them into {archive_directory}. File names and task IDs stay the same.");
        }
    }
    if !report.blocked_archived.is_empty() {
        println!(
            "\n{} cannot be moved because {archive_directory} already has a file with the same name:",
            pluralize_files(report.blocked_archived.len(), "archived task")
        );
        for path in &report.blocked_archived {
            println!("  {path}");
        }
        if !duplicate_ids_pending {
            println!("Rename or remove one file of each pair by hand.");
        }
    }
}

/// The project-relative archive folder of the task records.
fn archive_directory(handlers: &DoctorHandlers) -> String {
    let project = handlers.project();
    let path = project.archived_tasks_dir();
    path.strip_prefix(&project.root)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| path.to_string_lossy().to_string())
}

/// Runs `doctor --metrics` (HDB-370, AC4): a one-shot, numbers-only
/// measurement of the shared board index over this corpus — cold
/// build time and load split (entries scanned, Markdown opens,
/// cache hits), then warm first-page serves of the board and
/// history endpoints timed in-process (summary timed as its
/// counter read). Prints p50/p95 per endpoint, corpus size,
/// generation, process RSS and the declared budgets to measure
/// against; never task titles, bodies or file names. Exit 1 when
/// the corpus exceeds the budget cap or a warm p95 exceeds the
/// warm validation budget, 0 otherwise.
fn run_doctor_metrics() -> ExitCode {
    use crate::interfaces::local_api::board_index::{
        BoardIndex, BoardIndexError,
    };
    use crate::query_core::{
        board_cards_page_ordered, configured_statuses, history_tasks_page_indexed,
        BoardCardsRequest, HistoryScope, HistoryTasksRequest, QueryIdentity,
    };

    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let configured = configured_statuses(&project.config);
    let index = BoardIndex::new();
    let budgets = *index.budgets();
    let rss_before = crate::interfaces::local_api::board_index::process_rss_bytes();
    let started = Instant::now();
    let outcome = match index.ensure_fresh(&project, &configured, &project.config) {
        Ok(outcome) => outcome,
        Err(BoardIndexError::Budget(exceeded)) => {
            println!("hodei-boards doctor metrics (HDB-370; numbers only, no task content)");
            println!("budget.exceeded: true");
            println!("budget.kind: {}", exceeded.kind);
            println!("budget.corpus_entries: {}", exceeded.corpus_entries);
            println!("budget.max_corpus_entries: {}", exceeded.max_entries);
            println!("budget.warm_validation_ms: {}", exceeded.warm_validation_ms);
            println!("budget.retry_after_seconds: {}", exceeded.retry_after_secs);
            println!("verdict: BUDGET_EXCEEDED");
            return ExitCode::from(1);
        }
    };
    let cold_ms = started.elapsed().as_secs_f64() * 1000.0;
    let rss_after_cold =
        crate::interfaces::local_api::board_index::process_rss_bytes();

    let canonical = std::fs::canonicalize(&project.root)
        .unwrap_or_else(|_| project.root.clone())
        .to_string_lossy()
        .into_owned();
    let identity = QueryIdentity {
        project_id: crate::query_core::workspace_project_id_for_root(&project.root),
        root: canonical,
        source: "local".to_string(),
        principal: "local".to_string(),
    };
    let board_request = BoardCardsRequest {
        status_id: None,
        limit: 20,
        after: None,
    };
    let history_request = HistoryTasksRequest {
        scope: HistoryScope::All,
        from: None,
        until: None,
        q: None,
        assignee: None,
        tag: None,
        milestone: None,
        unknown_date: false,
        tz_offset_minutes: 0,
        limit: 20,
        after: None,
    };
    const SAMPLES: usize = 20;
    let mut board_samples: Vec<f64> = Vec::with_capacity(SAMPLES);
    let mut history_samples: Vec<f64> = Vec::with_capacity(SAMPLES);
    let mut summary_samples: Vec<f64> = Vec::with_capacity(SAMPLES);
    // Warm serves reuse the revision cache exactly like the
    // server handlers: the first serve per endpoint hashes the
    // corpus revision, the rest page against the cached value.
    let mut board_revision: Option<String> = None;
    let mut history_revision: Option<String> = None;
    for _ in 0..SAMPLES {
        let started = Instant::now();
        let served = index.with_read(|data| {
            let universe = data.board_universe(None, false);
            let stamp_of = |task: &hodei_boards_backlog::task::Task| data.stamp_of(task);
            board_cards_page_ordered(
                &universe,
                &configured,
                &project.config,
                &identity,
                &board_request,
                &stamp_of,
                board_revision.as_deref(),
            )
            .map(|page| page.snapshot_revision)
        });
        board_samples.push(started.elapsed().as_secs_f64() * 1000.0);
        match served {
            Ok(revision) => board_revision = Some(revision),
            Err(_) => debug_assert!(false, "board serve failed"),
        }

        let started = Instant::now();
        let served = index.with_read(|data| {
            let (active, active_events, archived, archived_events) = data.history_slices();
            let stamp_of = |task: &hodei_boards_backlog::task::Task| data.stamp_of(task);
            history_tasks_page_indexed(
                &active,
                &active_events,
                &archived,
                &archived_events,
                &configured,
                &project.config,
                &identity,
                &history_request,
                &stamp_of,
                history_revision.as_deref(),
            )
            .map(|page| page.snapshot_revision)
        });
        history_samples.push(started.elapsed().as_secs_f64() * 1000.0);
        match served {
            Ok(revision) => history_revision = Some(revision),
            Err(_) => debug_assert!(false, "history serve failed"),
        }

        let started = Instant::now();
        let counted = index.with_read(|data| data.counters().active_count);
        summary_samples.push(started.elapsed().as_secs_f64() * 1000.0);
        debug_assert_eq!(counted, index.with_read(|data| data.counters().active_count));
    }
    let rss_after = crate::interfaces::local_api::board_index::process_rss_bytes();
    let (corpus_entries, generation, active_count, archived_count) = index.with_read(|data| {
        (
            data.corpus_entries(),
            data.generation(),
            data.counters().active_count,
            data.archived_count(),
        )
    });
    let totals = index.metrics().load_totals();
    let percentile = |samples: &[f64], fraction: f64| -> f64 {
        let mut ordered: Vec<f64> = samples.to_vec();
        ordered.sort_by(|left, right| {
            left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal)
        });
        let index = ((fraction * ordered.len() as f64).ceil() as usize)
            .saturating_sub(1)
            .min(ordered.len().saturating_sub(1));
        ordered.get(index).copied().unwrap_or(0.0)
    };
    let board_p95 = percentile(&board_samples, 0.95);
    let history_p95 = percentile(&history_samples, 0.95);
    let summary_p95 = percentile(&summary_samples, 0.95);
    let within = board_p95 <= budgets.warm_validation_ms as f64
        && history_p95 <= budgets.warm_validation_ms as f64
        && summary_p95 <= budgets.warm_validation_ms as f64
        && corpus_entries <= budgets.max_entries;

    println!("hodei-boards doctor metrics (HDB-370; numbers only, no task content)");
    println!("latency.mode: in-process serves after one validation; server handlers also stamp-validate per read");
    println!("corpus.entries: {corpus_entries}");
    println!("corpus.active: {active_count}");
    println!("corpus.archived: {archived_count}");
    println!("index.generation: {generation}");
    println!("cache.entries_scanned: {}", totals.entries_scanned);
    println!("cache.opens_misses: {}", totals.markdown_opens);
    println!("cache.hits: {}", totals.cache_hits);
    println!("cold.build_ms: {cold_ms:.3}");
    println!("cold.build_generation: {}", outcome.generation);
    println!(
        "latency.board_cards_p50_ms: {:.3}",
        percentile(&board_samples, 0.50)
    );
    println!("latency.board_cards_p95_ms: {board_p95:.3}");
    println!(
        "latency.history_tasks_p50_ms: {:.3}",
        percentile(&history_samples, 0.50)
    );
    println!("latency.history_tasks_p95_ms: {history_p95:.3}");
    println!(
        "latency.board_summary_counters_p50_ms: {:.3}",
        percentile(&summary_samples, 0.50)
    );
    println!("latency.board_summary_counters_p95_ms: {summary_p95:.3}");
    println!(
        "rss.before_bytes: {}",
        rss_before.map_or_else(|| "unavailable".to_string(), |value| value.to_string())
    );
    println!(
        "rss.after_cold_bytes: {}",
        rss_after_cold
            .map_or_else(|| "unavailable".to_string(), |value| value.to_string())
    );
    println!(
        "rss.after_bytes: {}",
        rss_after.map_or_else(|| "unavailable".to_string(), |value| value.to_string())
    );
    println!("budget.max_corpus_entries: {}", budgets.max_entries);
    println!("budget.warm_validation_ms: {}", budgets.warm_validation_ms);
    println!("budget.exceeded: {}", !within);
    println!("verdict: {}", if within { "WITHIN_BUDGET" } else { "OVER_BUDGET" });
    if within {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// Runs `doctor --support` (HDB-302): a redacted bundle safe to attach to an
/// issue. It reports versions, platform/glibc, project/config paths and
/// record counts, corpus finding counts and local channel health. It never
/// prints task titles or bodies, corpus file names, credential contents or
/// secret values: dynamic strings pass through [`support_redact`], paths
/// collapse `$HOME` to `~`, and corpus findings are counts only.
fn run_doctor_support(json: bool) -> ExitCode {
    if json {
        return run_doctor_support_json();
    }
    println!("hodei-boards support bundle (redacted; safe to attach to an issue)");
    println!("version: {}", crate::build_info::version_line());
    println!(
        "platform: os={} arch={} target={} glibc={}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        support_target_triple(),
        support_glibc()
    );
    match project_context_for_support() {
        Ok(project) => {
            // HDB-422: snapshot before the project print loads tasks.
            let env_snapshot = doctor_env::collect(Some(&project));
            print_support_project(&project, &env_snapshot);
            ExitCode::SUCCESS
        }
        Err(code) => {
            // project_context_for_support already reported the failure
            // on stderr, redacted; the bundle still carries
            // versions/platform/channels.
            println!("project: unavailable (see stderr; no project resolved)");
            print_support_channels();
            print_support_env();
            let env_snapshot = doctor_env::collect(None);
            print_support_env_snapshot(&env_snapshot);
            println!(
                "note: task titles, task bodies, corpus file names and secrets are never included; $HOME collapses to ~."
            );
            let _ = code;
            ExitCode::from(1)
        }
    }
}

fn print_support_project(
    project: &hodei_boards_backlog::project::ProjectContext,
    env_snapshot: &doctor_env::EnvSnapshot,
) {
    println!(
        "project.root: {}",
        support_redact(&support_collapse_home(&project.root))
    );
    println!(
        "project.backlog: {}",
        support_redact(&support_collapse_home(&project.backlog_path))
    );
    println!(
        "project.config: {}",
        support_redact(&support_collapse_home(&project.config_path))
    );
    println!(
        "project.task_prefix: {}",
        support_redact(project.config.task_prefix.as_deref().unwrap_or("<unset>"))
    );
    println!(
        "project.filesystem_only: {}",
        support_bool(project.config.filesystem_only)
    );
    println!(
        "project.auto_commit: {}",
        support_bool(project.config.auto_commit)
    );
    println!(
        "project.default_port: {}",
        project
            .config
            .default_port
            .as_ref()
            .map(|value| value.to_string())
            .unwrap_or_else(|| "<unset>".to_string())
    );
    println!("counts.tasks: {}", support_count_markdown(&project.tasks_dir()));
    println!(
        "counts.archived_tasks: {}",
        support_count_markdown(&project.archived_tasks_dir())
    );
    println!(
        "counts.drafts: {}",
        support_count_markdown(&project.drafts_dir())
    );
    println!(
        "counts.docs: {}",
        support_count_markdown(&project.backlog_path.join("docs"))
    );
    println!(
        "counts.decisions: {}",
        support_count_markdown(&project.backlog_path.join("decisions"))
    );
    println!(
        "counts.milestones: {}",
        support_count_markdown(&project.backlog_path.join("milestones"))
    );
    let handlers = DoctorHandlers::new(project.clone());
    match handlers.diagnose() {
        Ok(report) => {
            println!("corpus.healthy: {}", report.is_healthy());
            println!(
                "corpus.findings.duplicate_tasks: {}",
                report.duplicate_tasks.len()
            );
            println!(
                "corpus.findings.unreadable_tasks: {}",
                report.unreadable_tasks.len()
            );
            println!(
                "corpus.findings.self_dependencies: {}",
                report.self_dependencies.len()
            );
            println!(
                "corpus.findings.dependency_cycles: {}",
                report.dependency_cycles.len()
            );
            println!(
                "corpus.findings.missing_dependencies: {}",
                report.missing_dependencies.len()
            );
            println!(
                "corpus.findings.duplicate_documents: {}",
                report.duplicate_documents.len()
            );
            println!(
                "corpus.findings.unreadable_documents: {}",
                report.unreadable_documents.len()
            );
            println!(
                "corpus.findings.duplicate_decisions: {}",
                report.duplicate_decisions.len()
            );
            println!(
                "corpus.findings.unreadable_decisions: {}",
                report.unreadable_decisions.len()
            );
            println!(
                "corpus.findings.duplicate_drafts: {}",
                report.duplicate_drafts.len()
            );
            println!(
                "corpus.findings.archived_outside: {}",
                report.archived_outside.len() + report.blocked_archived.len()
            );
        }
        Err(error) => {
            println!(
                "corpus.healthy: false (diagnose failed: {})",
                support_redact(&error.to_string())
            );
        }
    }
    print_support_channels();
    print_support_env();
    print_support_env_snapshot(env_snapshot);
    println!(
        "note: task titles, task bodies, corpus file names and secrets are never included; $HOME collapses to ~."
    );
}

fn print_support_channels() {
    let (active, installed) = support_installed_channels();
    match active {
        Some(label) => println!(
            "channels.installed: current -> versions/{} (versioned prefix install)",
            support_redact(&label)
        ),
        None => println!(
            "channels.installed: source build (binary not under a versions/<label>/ prefix)"
        ),
    }
    if installed.is_empty() {
        println!("channels.installed_versions: none detected beside this binary");
    } else {
        println!(
            "channels.installed_versions: {}",
            installed
                .iter()
                .map(|label| support_redact(label))
                .collect::<Vec<String>>()
                .join(", ")
        );
    }
    println!("channels.external_releases: pending (not published; no download link is offered)");
    println!("channels.npm: pending (not published; no download link is offered)");
    println!("channels.staging_rc_stable: not queried by this bundle (operator registry; see docs/perfiles.md)");
}

fn print_support_env() {
    match std::env::var("BACKLOG_CWD") {
        Ok(value) if !value.trim().is_empty() => println!(
            "env.BACKLOG_CWD: set ({})",
            support_redact(&support_collapse_home(Path::new(value.trim())))
        ),
        _ => println!("env.BACKLOG_CWD: unset"),
    }
    println!(
        "env.HODEI_BOARDS_HOSTED_MODE: {}",
        if std::env::var_os("HODEI_BOARDS_HOSTED_MODE").is_some() {
            "set"
        } else {
            "unset"
        }
    );
}

fn print_support_env_snapshot(snapshot: &doctor_env::EnvSnapshot) {
    for line in doctor_env::render_check_lines(snapshot, |_| true) {
        println!("{line}");
    }
    for line in doctor_env::render_config_lines(snapshot) {
        println!("{line}");
    }
}

fn support_channels_json() -> serde_json::Value {
    let (active, installed) = support_installed_channels();
    serde_json::json!({
        "current": match &active {
            Some(label) => format!(
                "current -> versions/{} (versioned prefix install)",
                support_redact(label)
            ),
            None => "source build (binary not under a versions/<label>/ prefix)".to_string(),
        },
        "installed_versions": installed
            .iter()
            .map(|label| support_redact(label))
            .collect::<Vec<_>>(),
        "external_releases": "pending (not published; no download link is offered)",
        "npm": "pending (not published; no download link is offered)",
        "staging_rc_stable": "not queried by this bundle (operator registry; see docs/perfiles.md)",
    })
}

/// Runs `doctor --support --json` (HDB-422): the same redacted
/// bundle as text, as one JSON document. Environment checks are
/// snapshotted before any task load, exactly as in text mode.
fn run_doctor_support_json() -> ExitCode {
    let mut bundle = serde_json::json!({
        "bundle": "hodei-boards support bundle (redacted; safe to attach to an issue)",
        "version": crate::build_info::version_line(),
        "platform": {
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "target": support_target_triple(),
            "glibc": support_glibc(),
        },
        "channels": support_channels_json(),
        "note": "task titles, task bodies, corpus file names and secrets are never included; $HOME collapses to ~.",
    });
    let Some(object) = bundle.as_object_mut() else {
        return ExitCode::from(1);
    };
    match project_context_for_support() {
        Ok(project) => {
            let env_snapshot = doctor_env::collect(Some(&project));
            object.insert(
                "project".to_string(),
                serde_json::json!({
                    "root": support_redact(&support_collapse_home(&project.root)),
                    "backlog": support_redact(&support_collapse_home(&project.backlog_path)),
                    "config": support_redact(&support_collapse_home(&project.config_path)),
                    "task_prefix": support_redact(project.config.task_prefix.as_deref().unwrap_or("<unset>")),
                    "filesystem_only": project.config.filesystem_only,
                    "auto_commit": project.config.auto_commit,
                    "default_port": match &project.config.default_port {
                        Some(ConfigNumber::Int(value)) => serde_json::json!(value),
                        Some(ConfigNumber::NotANumber) => serde_json::json!("<not-a-number>"),
                        None => serde_json::Value::Null,
                    },
                    "counts": {
                        "tasks": support_count_markdown(&project.tasks_dir()),
                        "archived_tasks": support_count_markdown(&project.archived_tasks_dir()),
                        "drafts": support_count_markdown(&project.drafts_dir()),
                        "docs": support_count_markdown(&project.backlog_path.join("docs")),
                        "decisions": support_count_markdown(&project.backlog_path.join("decisions")),
                        "milestones": support_count_markdown(&project.backlog_path.join("milestones")),
                    },
                }),
            );
            let handlers = DoctorHandlers::new(project.clone());
            let corpus = match handlers.diagnose() {
                Ok(report) => serde_json::json!({
                    "healthy": report.is_healthy(),
                    "findings": {
                        "duplicate_tasks": report.duplicate_tasks.len(),
                        "unreadable_tasks": report.unreadable_tasks.len(),
                        "self_dependencies": report.self_dependencies.len(),
                        "dependency_cycles": report.dependency_cycles.len(),
                        "missing_dependencies": report.missing_dependencies.len(),
                        "duplicate_documents": report.duplicate_documents.len(),
                        "unreadable_documents": report.unreadable_documents.len(),
                        "duplicate_decisions": report.duplicate_decisions.len(),
                        "unreadable_decisions": report.unreadable_decisions.len(),
                        "duplicate_drafts": report.duplicate_drafts.len(),
                        "archived_outside": report.archived_outside.len() + report.blocked_archived.len(),
                    },
                }),
                Err(error) => serde_json::json!({
                    "healthy": false,
                    "error": support_redact(&error.to_string()),
                }),
            };
            object.insert("corpus".to_string(), corpus);
            object.insert(
                "environment".to_string(),
                doctor_env::checks_json_value(&env_snapshot),
            );
            println!(
                "{}",
                serde_json::to_string_pretty(&bundle).unwrap_or_else(|_| "{}".to_string())
            );
            ExitCode::SUCCESS
        }
        Err(code) => {
            let env_snapshot = doctor_env::collect(None);
            object.insert("project".to_string(), serde_json::Value::Null);
            object.insert(
                "environment".to_string(),
                doctor_env::checks_json_value(&env_snapshot),
            );
            println!(
                "{}",
                serde_json::to_string_pretty(&bundle).unwrap_or_else(|_| "{}".to_string())
            );
            let _ = code;
            ExitCode::from(1)
        }
    }
}

fn support_bool(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "<unset>",
    }
}

/// `<arch>-unknown-<os>` in the packaging triple vocabulary.
fn support_target_triple() -> String {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x86_64",
        "aarch64" => "aarch64",
        other => other,
    };
    let os = match std::env::consts::OS {
        "linux" => "linux",
        "macos" => "apple-darwin",
        other => other,
    };
    if os == "apple-darwin" {
        format!("{arch}-apple-darwin")
    } else {
        format!("{arch}-unknown-{os}")
    }
}

/// Host glibc version from `ldd --version`, or `unknown` off Linux.
fn support_glibc() -> String {
    let Ok(output) = std::process::Command::new("ldd")
        .arg("--version")
        .output()
    else {
        return "unknown".to_string();
    };
    if !output.status.success() {
        return "unknown".to_string();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let first = text.lines().next().unwrap_or_default();
    let mut digits = String::new();
    for ch in first.chars() {
        if ch.is_ascii_digit() || ch == '.' {
            digits.push(ch);
        } else if !digits.is_empty() {
            break;
        }
    }
    let digits = digits.trim_matches('.');
    if digits.is_empty() {
        "unknown".to_string()
    } else {
        digits.to_string()
    }
}

/// Collapses a leading `$HOME` prefix to `~` so bundles do not publish the
/// account name embedded in absolute home paths.
fn support_collapse_home(path: &Path) -> String {
    support_collapse_home_text(&path.to_string_lossy().replace('\\', "/"))
}

/// Collapses every `$HOME/` occurrence inside arbitrary diagnostic text
/// to `~/`, so error messages that embed absolute paths do not publish
/// the account name either.
fn support_collapse_home_text(text: &str) -> String {
    let Ok(home) = std::env::var("HOME") else {
        return text.to_string();
    };
    let home = home.replace('\\', "/");
    let home = home.trim_end_matches('/');
    if home.is_empty() {
        return text.to_string();
    }
    if text == home {
        return "~".to_string();
    }
    text.replace(&format!("{home}/"), "~/")
}

/// Counts Markdown records in one directory without naming any file.
fn support_count_markdown(directory: &Path) -> usize {
    let Ok(entries) = fs::read_dir(directory) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|extension| extension == "md")
        })
        .count()
}

/// Active version label and installed labels beside this binary, when it
/// runs from the versioned prefix layout of `packaging/install.sh`
/// (`<prefix>/versions/<label>/bin/hodei-boards`).
fn support_installed_channels() -> (Option<String>, Vec<String>) {
    let Ok(exe) = std::env::current_exe() else {
        return (None, Vec::new());
    };
    let components: Vec<String> = exe
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_string())
        .collect();
    let Some(position) = components.iter().position(|part| part == "versions") else {
        return (None, Vec::new());
    };
    let Some(label) = components.get(position + 1) else {
        return (None, Vec::new());
    };
    let mut versions_dir = PathBuf::new();
    for component in exe.components().take(position + 1) {
        versions_dir.push(component.as_os_str());
    }
    let mut installed = Vec::new();
    if let Ok(entries) = fs::read_dir(&versions_dir) {
        for entry in entries.flatten() {
            if entry.path().is_dir() {
                if let Some(name) = entry.file_name().to_str() {
                    installed.push(name.to_string());
                }
            }
        }
    }
    installed.sort();
    (Some(label.clone()), installed)
}

/// Redacts credential-looking values from diagnostic text (HDB-302).
///
/// Key recognition is by meaning, in one place: a candidate key is
/// normalized (lowercased, surrounding quotes and brackets trimmed,
/// and `-`/`_`/`.` separators removed; two-word keys such as
/// `api key` are joined) and counts as a credential key when the
/// normalized form contains a credential stem (see
/// `SUPPORT_CREDENTIAL_STEMS`). The same classifier drives every
/// branch — one-word (`api.key=x`), spaced (`access_token = x`),
/// JSON (`"token": "x"`) and two-word keys — with `=` or `:`
/// separators, so `access_token`, `api.key`, `my_password_hint` and
/// `X-Api-Key` redact in all of them.
///
/// Value handling is fail-closed: a colon form masks to the end of
/// the line, and so does the bare form with no separator
/// (`password abc def`); legitimate text after a credential key on
/// the same diagnostic line is sacrificed rather than risk leaking
/// part of the value. An `=` form masks its single value (a quoted
/// value may span words, attached or spaced; an unclosed quote
/// masks to the end of the line). URL userinfo passwords and PEM blocks are
/// also masked. Ordinary prose without a credential stem passes
/// through unchanged, so the corpus doctor keeps its review output.
/// When a form looks like a credential the redactor masks more;
/// words that merely contain a stem (for example `secretary`) are
/// over-masked as a consequence. Names without a credential stem
/// and without the `auth` suffix are not recognized (`pwd=`,
/// `session=`): a value under such a name passes through intact
/// (verified with `pwd=SECRET`). That is a declared limit of the
/// stem classifier, not a closure.
fn support_redact(text: &str) -> String {
    let without_pem = redact_pem_blocks(text);
    let cleaned = redact_url_userinfo(&without_pem);
    cleaned
        .split('\n')
        .map(redact_support_line)
        .collect::<Vec<String>>()
        .join("\n")
}

/// Normalized key form of one word: lowercased, surrounding quotes and
/// brackets trimmed, and `-`/`_`/`.` separators removed, so `api-key`,
/// `api_key` and `apikey` all normalize to `apikey`.
fn support_key_norm(word: &str) -> String {
    let lower = word.to_ascii_lowercase();
    let trimmed = lower
        .trim_start_matches(['"', '\'', '(', '[', '{'])
        .trim_end_matches([':', '=', ',', ';', '"', '\'', ')', ']', '}']);
    trimmed
        .chars()
        .filter(|ch| !matches!(ch, '-' | '_' | '.'))
        .collect()
}

/// Credential stems: a normalized key counts as a credential key
/// when it contains one of these. This is the single list every
/// redaction branch uses; add new credential names here only.
const SUPPORT_CREDENTIAL_STEMS: [&str; 10] = [
    "authorization",
    "apikey",
    "accesskey",
    "privatekey",
    "password",
    "passwd",
    "secret",
    "token",
    "bearer",
    "credential",
];

/// Whether a normalized key form names a credential: it contains a
/// credential stem, or ends with `auth` (`auth`, `x-auth`, `oauth`;
/// `author` does not end with it and stays prose).
fn support_norm_is_credential(norm: &str) -> bool {
    !norm.is_empty()
        && (SUPPORT_CREDENTIAL_STEMS
            .iter()
            .any(|stem| norm.contains(stem))
            || norm.ends_with("auth"))
}

/// The single credential-key classifier: normalize the candidate
/// (a whole word, or the part before a separator) and test it.
fn support_is_credential_key(candidate: &str) -> bool {
    support_norm_is_credential(&support_key_norm(candidate))
}

/// Punctuation a masked one-word value keeps at its end (a JSON
/// closing quote or comma).
fn support_value_suffix(word: &str) -> &'static str {
    if word.ends_with("\",") {
        "\","
    } else if word.ends_with('"') {
        "\""
    } else if word.ends_with(',') {
        ","
    } else {
        ""
    }
}

/// Whether the word carries a value attached after its first `=` or
/// `:` separator (`api.key=x`, `"token":"x"`), as opposed to being a
/// standalone key word (`password:`, `token=`, `"password"`). Such
/// words belong to the one-word branch, which masks the value in
/// place instead of treating following words as the value.
fn support_word_has_attached_value(word: &str) -> bool {
    let Some((pos, separator)) = word.char_indices().find(|(_, ch)| *ch == '=' || *ch == ':')
    else {
        return false;
    };
    let rest = &word[pos + separator.len_utf8()..];
    let rest = rest.trim_end_matches([',', ';', ')', ']', '}']);
    !rest.trim_matches(['"', '\'']).is_empty()
}

/// A word that is only a separator (`=`, `:`, possibly quoted), as in
/// `token = value` or `"password" : "value"`.
fn support_is_separator_word(word: &str) -> bool {
    let trimmed = word.trim_matches(['"', '\'', ',', ';', '(', ')', '[', ']', '{', '}']);
    trimmed == "=" || trimmed == ":"
}

/// Redacts one line word by word; see [`support_redact`] for the forms.
fn redact_support_line(line: &str) -> String {
    let words: Vec<&str> = line.split_whitespace().collect();
    let mut out: Vec<String> = Vec::with_capacity(words.len());
    let mut index = 0usize;
    while index < words.len() {
        let word = words[index];
        let norm = support_key_norm(word);
        // A word carrying its value (`api.key=x`) is not a standalone
        // key: the one-word branch below masks it in place.
        let standalone = !support_word_has_attached_value(word);
        let single_key = standalone && support_norm_is_credential(&norm);
        // Two-word keys split by a space: `api key`, `proxy authorization`.
        let is_pair_key = !single_key
            && standalone
            && index + 1 < words.len()
            && support_norm_is_credential(&format!(
                "{}{}",
                norm,
                support_key_norm(
                    words[index + 1]
                        .split(['=', ':'])
                        .next()
                        .unwrap_or(words[index + 1])
                )
            ));
        if single_key || is_pair_key {
            let key_words = if is_pair_key { 2 } else { 1 };
            // Two-word key whose second word carries the value
            // (`api key=SECRET`): mask that value in place.
            if is_pair_key && support_word_has_attached_value(words[index + 1]) {
                out.push(word.to_string());
                let second = words[index + 1];
                let (pos, separator) = second
                    .char_indices()
                    .find(|(_, ch)| *ch == '=' || *ch == ':')
                    .expect("attached value implies a separator");
                let value_start = pos + separator.len_utf8();
                out.push(format!(
                    "{}<redacted>{}",
                    &second[..value_start],
                    support_value_suffix(second)
                ));
                index += key_words;
                if separator == ':' && index < words.len() {
                    out.push("<redacted>".to_string());
                    break;
                }
                // An attached quoted value may span words
                // (`api key="abc def"`): consume its continuation
                // to the closing quote, or to the end of the line
                // when the quote never closes, fail-closed.
                if separator == '=' {
                    if let Some(quote) = support_open_quote(&second[value_start..]) {
                        support_consume_quoted_continuation(&words, &mut index, quote);
                    }
                }
                continue;
            }
            let mut had_colon = words[index..index + key_words]
                .iter()
                .any(|key_word| key_word.contains(':'));
            let mut had_equals = words[index..index + key_words]
                .iter()
                .any(|key_word| key_word.contains('='));
            for key_word in &words[index..index + key_words] {
                out.push(key_word.to_string());
            }
            index += key_words;
            // Separator words between key and value (`token = x`,
            // `"password" : "x"`): consume them, never as the value.
            while index < words.len() && support_is_separator_word(words[index]) {
                if words[index].contains(':') {
                    had_colon = true;
                }
                if words[index].contains('=') {
                    had_equals = true;
                }
                out.push(words[index].to_string());
                index += 1;
            }
            // Bearer scheme word after Authorization, with its own
            // optional separator (`Authorization: Bearer x`).
            if index < words.len() && support_key_norm(words[index]) == "bearer" {
                out.push(words[index].to_string());
                index += 1;
                while index < words.len() && support_is_separator_word(words[index]) {
                    if words[index].contains(':') {
                        had_colon = true;
                    }
                    if words[index].contains('=') {
                        had_equals = true;
                    }
                    out.push(words[index].to_string());
                    index += 1;
                }
            }
            if index >= words.len() {
                break;
            }
            if had_colon || !had_equals {
                // A colon-form value may span several words
                // (`password: two words`), and the bare form names
                // its value as the rest of the line (`password abc
                // def`): mask to the end of the line either way,
                // fail-closed.
                out.push("<redacted>".to_string());
                break;
            }
            // The `=` form carries a single value, except a quoted
            // value, which may itself contain spaces.
            let quote = if words[index].starts_with('"') {
                '"'
            } else if words[index].starts_with('\'') {
                '\''
            } else {
                '\0'
            };
            out.push("<redacted>".to_string());
            let mut previous = words[index];
            index += 1;
            if quote != '\0' {
                while index < words.len() && !previous.ends_with(quote) {
                    previous = words[index];
                    index += 1;
                }
            }
            continue;
        }
        // `key=value`, `key:value` and `Bearer:value` inside one word.
        if let Some((masked, colon_form, open_quote)) = redact_word_value(word) {
            out.push(masked);
            index += 1;
            if colon_form && index < words.len() {
                // Multi-word value after an in-word colon form.
                out.push("<redacted>".to_string());
                break;
            }
            // An attached quoted value may span words
            // (`access_token="abc def"`): consume its continuation
            // to the closing quote, or to the end of the line when
            // the quote never closes, fail-closed.
            if let Some(quote) = open_quote {
                support_consume_quoted_continuation(&words, &mut index, quote);
            }
            continue;
        }
        out.push(word.to_string());
        index += 1;
    }
    out.join(" ")
}

/// Opening quote of an attached value that does not close within
/// the same word (`"abc` in `access_token="abc def"`), or `None`
/// when the value does not open a quote or closes it in-word.
fn support_open_quote(value: &str) -> Option<char> {
    let mut chars = value.chars();
    let quote = chars.next()?;
    if (quote == '"' || quote == '\'') && !chars.any(|ch| ch == quote) {
        Some(quote)
    } else {
        None
    }
}

/// Consumes the words following an attached value whose quote did
/// not close in its own word, up to and including the word ending
/// with the closing quote. When no word closes it, consumes to
/// the end of the line: after a credential key with an open
/// quoted value, no word of the value survives (fail-closed).
fn support_consume_quoted_continuation(words: &[&str], index: &mut usize, quote: char) {
    while *index < words.len() {
        let word = words[*index];
        *index += 1;
        if word.ends_with(quote) {
            break;
        }
    }
}

/// Masks the value inside one word such as `token=abc`,
/// `password:abc`, `api.key=abc` or `"token":"abc"`; returns the
/// masked word, whether the separator was a colon, and the value's
/// opening quote when it does not close within the word. The key part
/// before the separator goes through the same credential classifier
/// as every other branch ([`support_is_credential_key`]); an
/// optional JSON closing quote may sit between key and separator.
/// `None` when no separator follows a credential key.
fn redact_word_value(word: &str) -> Option<(String, bool, Option<char>)> {
    for (pos, separator) in word.char_indices() {
        if separator != '=' && separator != ':' {
            continue;
        }
        if !support_is_credential_key(&word[..pos]) {
            continue;
        }
        let value_start = pos + separator.len_utf8();
        if value_start >= word.len() {
            continue;
        }
        return Some((
            format!(
                "{}<redacted>{}",
                &word[..value_start],
                support_value_suffix(word)
            ),
            separator == ':',
            support_open_quote(&word[value_start..]),
        ));
    }
    None
}

fn redact_pem_blocks(text: &str) -> String {
    const BEGIN: &str = "-----BEGIN";
    if !text.contains(BEGIN) {
        return text.to_string();
    }
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(BEGIN) {
        out.push_str(&rest[..start]);
        out.push_str("<redacted>");
        match rest[start..].find("-----END") {
            Some(end) => {
                let after = &rest[start + end..];
                match after.find("-----") {
                    Some(close) => rest = &after[close + 5..],
                    None => {
                        rest = "";
                        break;
                    }
                }
            }
            None => {
                rest = "";
                break;
            }
        }
    }
    out.push_str(rest);
    out
}

fn redact_url_userinfo(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    // Every `://` in the text is visited: a URL without userinfo (no
    // `@` before the first `/`) is copied through and the scan
    // continues with the next URL on the same line instead of stopping.
    while let Some(scheme_end) = rest.find("://") {
        let after = &rest[scheme_end + 3..];
        let at = after.find('@');
        let slash = after.find('/');
        match at {
            Some(at) if slash.is_none_or(|slash| at < slash) => {
                out.push_str(&rest[..scheme_end + 3]);
                out.push_str("<redacted>@");
                rest = &after[at + 1..];
            }
            _ => {
                out.push_str(&rest[..scheme_end + 3]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Runs the cleanup command over the local corpus.
fn run_cleanup(args: &[String]) -> ExitCode {
    let mut age_days = 0u32;
    let mut yes = false;
    let mut dry_run = false;
    let mut index = 0usize;
    while index < args.len() {
        let arg = &args[index];
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) if name.starts_with('-') => (name, Some(value.to_string())),
            _ => (arg.as_str(), None),
        };
        match name {
            "-h" | "--help" => return print_help(CLEANUP_HELP),
            "--yes" => yes = true,
            "--dry-run" => dry_run = true,
            "--age" => {
                let value = match inline_value {
                    Some(value) => value,
                    None => {
                        index += 1;
                        match args.get(index) {
                            Some(value) => value.clone(),
                            None => return fail("error: option '--age' argument missing"),
                        }
                    }
                };
                match value.trim().parse::<u32>() {
                    Ok(days) => age_days = days,
                    Err(_) => {
                        return fail(&format!(
                            "error: '--age' must be a number of days, got '{value}'"
                        ))
                    }
                }
            }
            other => return fail(&format!("error: unexpected argument '{other}'")),
        }
        index += 1;
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let handlers = DoctorHandlers::new(project);
    if !yes {
        // The upstream command asks which tasks to archive and cannot answer
        // without a terminal, so it cancels before touching the board. The
        // port keeps that contract: without an explicit confirmation the
        // selection is never written.
        print!("\u{1b}[90m└\u{1b}[39m  \u{1b}[31mCleanup needs an interactive terminal for both its input and its output, because it asks which tasks to archive. Nothing was archived.\u{1b}[39m\n\n");
        return ExitCode::from(1);
    }
    let request = CleanupRequest {
        age_days,
        confirmed: true,
        dry_run,
    };
    let outcome = match handlers.cleanup(request) {
        Ok(outcome) => outcome,
        Err(error) => return fail(&error.to_string()),
    };
    println!("Found {} tasks to archive.", outcome.candidates.len());
    for candidate in &outcome.candidates {
        println!("  - {candidate}");
    }
    if dry_run {
        println!("Nothing was archived.");
        return ExitCode::SUCCESS;
    }
    println!("Archiving tasks...");
    for (id, reason) in &outcome.skipped {
        println!("  {id} was not archived: {reason}");
    }
    for (id, reason) in &outcome.failed {
        eprintln!("  {id} could not be archived: {reason}");
    }
    println!("Archived {} tasks.", outcome.archived.len());
    ExitCode::SUCCESS
}

const TASK_EXECUTION_HELP: &str = "Usage: hodei-boards task execution <operation> <id> [options]\n\
\n\
Emit a typed ExecutionRequest (HDB-35 / INT-01) through the durable\n\
operational outbox (journal HST-02), deliver it to the deterministic\n\
reference executor and read back the delivery projection. Delivery is\n\
at-least-once; the reference consumer deduplicates by request identity.\n\
Receiving a result never changes the task status and never accredits a\n\
criterion by itself. No LLM, no Factory and no scheduler participate:\n\
a Factory-route request is rejected explicitly by the reference harness.\n\
\n\
Operations:\n\
  request <id>               Issue the request for a criterion (idempotent)\n\
  deliver <id>               Deliver once to a fresh reference harness*\n\
  reconcile <id>             Reconcile a lost response via harness lookup*\n\
  state <id>                 Show the delivery projection (read-only)\n\
  demo <id>                  Run the full in-process reference demo\n\
\n\
  *Each CLI invocation is its own consumer process: across invocations\n\
  Boards still deduplicates receipts, but harness effect counts are\n\
  per-process. The demo command keeps one harness for the whole run.\n\
\n\
Options:\n\
  --criterion <n>            Criterion by current number (default 1)\n\
  --actor <name>             Declared local actor (default local)\n\
  --route <route>            reference-harness|factory|external-runner\n\
  --request <request-id>     Target an issued request (deliver/reconcile/state)\n\
  --request-id <id>          Request identity to mint (request/demo derived)\n\
  --max-deliveries <n>       Authorized delivery budget (default 3)\n\
  --lose-response            Simulate a lost consumer response (deliver)\n\
  --now <unix-seconds>       Explicit instant for deterministic runs\n\
  --plain | --json           Output format\n\
  -h, --help                 Display this help\n\
\n\
Exit 1 on validation, binding, deadline, budget or store failures.\n\
Task files are never modified by these commands.\n";

struct TaskExecutionArgs {
    operation: String,
    id: String,
    criterion: u32,
    actor: String,
    route: Option<String>,
    request: Option<String>,
    request_id: Option<String>,
    max_deliveries: u32,
    lose_response: bool,
    now: Option<i64>,
    json: bool,
}

fn parse_task_execution_args(args: &[String]) -> Result<TaskExecutionArgs, ExitCode> {
    let mut parsed = TaskExecutionArgs {
        operation: String::new(),
        id: String::new(),
        criterion: 1,
        actor: "local".to_string(),
        route: None,
        request: None,
        request_id: None,
        max_deliveries: 3,
        lose_response: false,
        now: None,
        json: false,
    };
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "-h" | "--help" => return Err(print_help(TASK_EXECUTION_HELP)),
            "--plain" => {}
            "--json" => parsed.json = true,
            "--lose-response" => parsed.lose_response = true,
            "--criterion" => {
                let value = next_value(args, &mut index, "--criterion")?;
                parsed.criterion = value.parse().map_err(|_| {
                    task_usage_error("error: --criterion must be a positive number")
                })?;
            }
            "--actor" => parsed.actor = next_value(args, &mut index, "--actor")?,
            "--route" => parsed.route = Some(next_value(args, &mut index, "--route")?),
            "--request" => parsed.request = Some(next_value(args, &mut index, "--request")?),
            "--request-id" => {
                parsed.request_id = Some(next_value(args, &mut index, "--request-id")?)
            }
            "--max-deliveries" => {
                let value = next_value(args, &mut index, "--max-deliveries")?;
                parsed.max_deliveries = value.parse().map_err(|_| {
                    task_usage_error("error: --max-deliveries must be a positive number")
                })?;
            }
            "--now" => {
                let value = next_value(args, &mut index, "--now")?;
                parsed.now = Some(
                    value
                        .parse()
                        .map_err(|_| task_usage_error("error: --now must be unix seconds"))?,
                );
            }
            other if other.starts_with('-') => {
                return Err(task_usage_error(&format!(
                    "error: unknown option '{other}'"
                )));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.len() != 2 {
        return Err(task_usage_error(
            "error: usage: task execution <operation> <id> [options]",
        ));
    }
    parsed.operation = positionals[0].clone();
    parsed.id = positionals[1].clone();
    if parsed.criterion == 0 {
        return Err(task_usage_error(
            "error: --criterion must be a positive number",
        ));
    }
    Ok(parsed)
}

fn print_execution_json(value: &serde_json::Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    );
}

fn task_execution_cmd(args: &[String]) -> ExitCode {
    use hodei_boards_core::ExecutionRoute;
    let parsed = match parse_task_execution_args(args) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let known = ["request", "deliver", "reconcile", "state", "demo"];
    if !known.contains(&parsed.operation.as_str()) {
        return task_usage_error(&format!(
            "error: unknown execution operation '{}'",
            parsed.operation
        ));
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let task = match resolve_task_for_claim(&project, &parsed.id) {
        Ok(task) => task,
        Err(code) => return code,
    };
    let now = parsed.now.unwrap_or_else(crate::task_claims::claim_now);
    let route = match parsed.route.as_deref() {
        None => ExecutionRoute::ReferenceHarness,
        Some("reference-harness") => ExecutionRoute::ReferenceHarness,
        Some("factory") => ExecutionRoute::Factory,
        Some("external-runner") => ExecutionRoute::ExternalRunner,
        Some(other) => {
            return task_usage_error(&format!("error: unknown execution route '{other}'"));
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return fail(&error.to_string()),
    };
    let fail_exec =
        |error: &crate::task_execution::ExecutionServiceError| fail(&format!("error: {error}"));
    let work = async {
        let service = crate::task_execution::open_local(&project)?;
        let current = crate::task_execution::current_binding(&project, &task)?;
        match parsed.operation.as_str() {
            "request" => {
                let request = crate::task_execution::build_local_request(
                    &project,
                    &task,
                    parsed.criterion,
                    &parsed.actor,
                    route,
                    None,
                    parsed.request_id.clone(),
                    parsed.max_deliveries,
                    now,
                )?;
                let issued = service.issue(&request, false, now).await?;
                Ok(serde_json::json!({
                    "request": issued.request,
                    "replayed": issued.replayed,
                    "generation": issued.generation,
                }))
            }
            "deliver" | "reconcile" | "state" => {
                let request_id = match &parsed.request {
                    Some(id) => id.clone(),
                    None if parsed.operation == "state" => {
                        // Read-only: derive the deterministic
                        // identity in memory and read it back
                        // without issuing or journaling anything.
                        let built = crate::task_execution::build_local_request(
                            &project,
                            &task,
                            parsed.criterion,
                            &parsed.actor,
                            route,
                            None,
                            parsed.request_id.clone(),
                            parsed.max_deliveries,
                            now,
                        )?;
                        match service.read_request(&built.request_id).await? {
                            Some(_) => built.request_id,
                            None => {
                                return Err(
                                    crate::task_execution::ExecutionServiceError::NoRequestToRead,
                                );
                            }
                        }
                    }
                    None => {
                        let built = crate::task_execution::build_local_request(
                            &project,
                            &task,
                            parsed.criterion,
                            &parsed.actor,
                            route,
                            None,
                            parsed.request_id.clone(),
                            parsed.max_deliveries,
                            now,
                        )?;
                        service.issue(&built, false, now).await?;
                        built.request_id
                    }
                };
                if parsed.operation == "state" {
                    let projection = service
                        .projection(&request_id, &current, false, now)
                        .await?;
                    return Ok(serde_json::to_value(&projection).unwrap_or(serde_json::Value::Null));
                }
                let mut harness = hodei_boards_core::ReferenceExecutor::new();
                let value = if parsed.operation == "deliver" {
                    let report = service
                        .deliver(
                            &request_id,
                            &mut harness,
                            &current,
                            false,
                            now,
                            parsed.lose_response,
                        )
                        .await?;
                    let projection = service
                        .projection(&request_id, &current, false, now)
                        .await?;
                    serde_json::json!({
                        "delivery": report,
                        "projection": projection,
                        "harness": {
                            "deliveries": harness.delivery_count(&request_id),
                            "effects": harness.effect_count(&request_id),
                            "perProcess": true,
                        },
                    })
                } else {
                    // Reconcile first, through the stored receipts
                    // and the consumer lookup. Only when that
                    // lookup confirms absence (nothing stored, this
                    // consumer holds nothing) may one delivery
                    // re-emit; the re-emission is reported openly
                    // instead of hiding behind an empty verdict.
                    let first = service
                        .reconcile(&request_id, &harness, &current, false, now)
                        .await?;
                    let (report, delivery, reemitted) = if first.reconciled {
                        (first, None, false)
                    } else {
                        let delivery = service
                            .deliver(
                                &request_id,
                                &mut harness,
                                &current,
                                false,
                                now,
                                parsed.lose_response,
                            )
                            .await?;
                        let second = service
                            .reconcile(&request_id, &harness, &current, false, now)
                            .await?;
                        let verdicts = if second.verdicts.is_empty() {
                            delivery.verdicts.clone()
                        } else {
                            second.verdicts.clone()
                        };
                        let merged = crate::task_execution::ReconcileReport {
                            request_id: request_id.clone(),
                            reconciled: second.reconciled,
                            verdicts,
                        };
                        (merged, Some(delivery), true)
                    };
                    let projection = service
                        .projection(&request_id, &current, false, now)
                        .await?;
                    serde_json::json!({
                        "reconcile": report,
                        "delivery": delivery,
                        "reemitted": reemitted,
                        "projection": projection,
                        "harness": {
                            "deliveries": harness.delivery_count(&request_id),
                            "effects": harness.effect_count(&request_id),
                            "perProcess": true,
                        },
                    })
                };
                Ok(value)
            }
            _ => {
                crate::task_execution::run_demo(
                    &service,
                    &project,
                    &task,
                    parsed.criterion,
                    &parsed.actor,
                    now,
                )
                .await
            }
        }
    };
    match runtime.block_on(work) {
        Ok(value) => {
            if parsed.json || parsed.operation == "demo" {
                print_execution_json(&value);
            } else {
                match value.get("request") {
                    Some(request) => println!(
                        "Execution request {} route={} replayed={}",
                        request
                            .get("requestId")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("?"),
                        request
                            .get("route")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("?"),
                        value
                            .get("replayed")
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false)
                    ),
                    None => print_execution_json(&value),
                }
            }
            ExitCode::SUCCESS
        }
        Err(error) => fail_exec(&error),
    }
}

const TASK_FABRIC_HELP: &str = "Usage: hodei-boards task fabric <operation> <id> [options]\n\
\n\
Associate Fabric runs and their publications with an issued INT-01
execution request (HDB-38 / INT-02), over the pinned Fabric control
proto: own mapping (command_id/correlation), paginated ObserveRun
with durable cursor, dedup and visible gaps, GetRunStatus, and
ReportPublished as declared references assessed by custody
metadata — never by downloading bytes to list them.\n\
\n\
Operations:\n\
  register <id>              Register the mapping for an issued request\n\
  link <id> --run <run-id>   Link an already-admitted Fabric run (observed)\n\
  start <id>                 Start a run (only with --fixture/endpoint + --authorize; never on the Factory route)\n\
  observe <id>               Observe pages from the stored cursor [--fixture <path>]\n\
  status <id>                Refresh the conditional run status [--fixture <path>]\n\
  custody <id>               Consult custody metadata once [--fixture <path>]\n\
  show <id>                  Show the stored Fabric projection (read-only)\n\
\n\
With --fixture the driver replays a hermetic proto-shaped\n\
document. Otherwise the endpoint comes from\n\
HODEI_BOARDS_FABRIC_ENDPOINT (host:port or http://host:port) and\n\
needs a fabric-wire build; without either, driver operations\n\
fail honest not-run instead of fabricating a receipt.\n\
Observing never authorizes starting; a Factory-route\n\
request is observed, never re-started. Task files are never\n\
modified by these commands.\n\
\n\
Options:\n\
  --request <request-id>     Issued INT-01 request to bind (required)\n\
  --run <run-id>             Fabric run identity to link (link)\n\
  --fixture <path>           JSON fixture driver document (proto-shaped)\n\
  --authorize                Present current start authorization (start only)\n\
  --reexecutable             Use StartReexecutableRun tolerance (start only)\n\
  --pipeline-key <key>       Pipeline key for start (default hodei-boards)\n\
  --limit <n>                ObserveRun page limit (default 100)\n\
  --max-pages <n>            Observation loop bound (default 100)\n\
  --plain | --json           Output format\n\
  -h, --help                 Display this help\n\
\n\
Exit 1 on usage, guard, refusal or store failures. NOT_RUN (no\n\
endpoint) is an error here, never a success exit.\n";

struct TaskFabricArgs {
    operation: String,
    id: String,
    request: Option<String>,
    run: Option<String>,
    fixture: Option<String>,
    pipeline_key: Option<String>,
    authorize: bool,
    reexecutable: bool,
    limit: i32,
    max_pages: u64,
}

fn parse_task_fabric_args(args: &[String]) -> Result<TaskFabricArgs, ExitCode> {
    let mut parsed = TaskFabricArgs {
        operation: String::new(),
        id: String::new(),
        request: None,
        run: None,
        fixture: None,
        pipeline_key: None,
        authorize: false,
        reexecutable: false,
        limit: 100,
        max_pages: 100,
    };
    let mut positionals: Vec<String> = Vec::new();
    let mut index = 0usize;
    while index < args.len() {
        match args[index].as_str() {
            "-h" | "--help" => return Err(print_help(TASK_FABRIC_HELP)),
            "--plain" | "--json" => {}
            "--authorize" => parsed.authorize = true,
            "--reexecutable" => parsed.reexecutable = true,
            "--request" => {
                parsed.request = Some(next_value(args, &mut index, "--request")?);
            }
            "--run" => {
                parsed.run = Some(next_value(args, &mut index, "--run")?);
            }
            "--fixture" => {
                parsed.fixture = Some(next_value(args, &mut index, "--fixture")?);
            }
            "--pipeline-key" => {
                parsed.pipeline_key = Some(next_value(args, &mut index, "--pipeline-key")?);
            }
            "--limit" => {
                let value = next_value(args, &mut index, "--limit")?;
                parsed.limit = value
                    .parse()
                    .map_err(|_| task_usage_error("error: --limit must be an integer"))?;
            }
            "--max-pages" => {
                let value = next_value(args, &mut index, "--max-pages")?;
                parsed.max_pages = value.parse().map_err(|_| {
                    task_usage_error("error: --max-pages must be a positive number")
                })?;
            }
            other if other.starts_with('-') => {
                return Err(task_usage_error(&format!(
                    "error: unknown option '{other}'"
                )));
            }
            positional => positionals.push(positional.to_string()),
        }
        index += 1;
    }
    if positionals.len() != 2 {
        return Err(task_usage_error(
            "error: usage: task fabric <operation> <id> [options]",
        ));
    }
    parsed.operation = positionals[0].clone();
    parsed.id = positionals[1].clone();
    Ok(parsed)
}

fn fabric_endpoint_env() -> Option<String> {
    std::env::var("HODEI_BOARDS_FABRIC_ENDPOINT")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Driver selection for `task fabric`: an explicit `--fixture`
/// always wins (hermetic exercise); otherwise a configured
/// endpoint uses the real wire transport in `fabric-wire`
/// builds. With neither, driver operations are honest not-run
/// failures — never a fabricated receipt (AC5).
fn fabric_driver(
    parsed: &TaskFabricArgs,
) -> Result<Box<dyn crate::fabric_adapter::FabricDriver>, crate::fabric_adapter::FabricServiceError>
{
    use crate::fabric_adapter::{FabricDriver, FabricServiceError, JsonFixtureFabricDriver};
    if let Some(path) = &parsed.fixture {
        let driver = JsonFixtureFabricDriver::from_file(std::path::Path::new(path))?;
        return Ok(Box::new(driver) as Box<dyn FabricDriver>);
    }
    match fabric_endpoint_env() {
        Some(endpoint) => {
            #[cfg(feature = "fabric-wire")]
            {
                let driver = crate::fabric_wire::WireFabricDriver::connect_lazy(&endpoint)?;
                Ok(Box::new(driver) as Box<dyn FabricDriver>)
            }
            #[cfg(not(feature = "fabric-wire"))]
            {
                let _ = endpoint;
                Err(FabricServiceError::Transport(
                    "fabric endpoint configured but no wire transport in this build (not-run)"
                        .to_string(),
                ))
            }
        }
        None => Err(FabricServiceError::Transport(
            "no fabric endpoint configured (not-run): pass --fixture for hermetic exercise"
                .to_string(),
        )),
    }
}

fn task_fabric_cmd(args: &[String]) -> ExitCode {
    let parsed = match parse_task_fabric_args(args) {
        Ok(parsed) => parsed,
        Err(code) => return code,
    };
    let known = [
        "register", "link", "start", "observe", "status", "custody", "show",
    ];
    if !known.contains(&parsed.operation.as_str()) {
        return task_usage_error(&format!(
            "error: unknown fabric operation '{}'",
            parsed.operation
        ));
    }
    let request_id = match &parsed.request {
        Some(id) => id.clone(),
        None => {
            return task_usage_error("error: --request <request-id> is required");
        }
    };
    if parsed.operation == "link" && parsed.run.is_none() {
        return task_usage_error("error: --run <run-id> is required for link");
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    if let Err(code) = resolve_task_for_claim(&project, &parsed.id) {
        return code;
    }
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => return fail(&error.to_string()),
    };
    let work = async {
        let service = crate::fabric_adapter::open_local(&project)?;
        match parsed.operation.as_str() {
            "register" => {
                let report = service.register(&request_id).await?;
                Ok::<serde_json::Value, crate::fabric_adapter::FabricServiceError>(
                    serde_json::to_value(&report).unwrap_or(serde_json::Value::Null),
                )
            }
            "link" => {
                service.register(&request_id).await?;
                let link = service
                    .link_run(
                        &request_id,
                        parsed.run.as_deref().expect("checked above"),
                        "observed",
                    )
                    .await?;
                Ok::<serde_json::Value, crate::fabric_adapter::FabricServiceError>(
                    serde_json::to_value(&link).unwrap_or(serde_json::Value::Null),
                )
            }
            "show" => {
                let projection = service.projection(&request_id).await?;
                Ok::<serde_json::Value, crate::fabric_adapter::FabricServiceError>(
                    serde_json::to_value(&projection).unwrap_or(serde_json::Value::Null),
                )
            }
            "start" => {
                let spec = hodei_boards_core::FabricStartSpec {
                    pipeline_key: parsed
                        .pipeline_key
                        .clone()
                        .unwrap_or_else(|| "hodei-boards".to_string()),
                    display_name: "Hodei Boards execution".to_string(),
                    parameters: Vec::new(),
                    job_id: None,
                    reexecution: if parsed.reexecutable {
                        hodei_boards_core::FabricReexecution::Tolerated
                    } else {
                        hodei_boards_core::FabricReexecution::NotTolerated
                    },
                };
                // Guards first (Factory route, endpoint,
                // authorization): the reported failure is the
                // real cause, never a transport not-run (AC6).
                let authorization = hodei_boards_core::FabricStartAuthorization {
                    endpoint_configured: parsed.fixture.is_some()
                        || fabric_endpoint_env().is_some(),
                    authorized: parsed.authorize,
                };
                service
                    .check_start_guards(&request_id, &authorization, &spec)
                    .await?;
                let driver = fabric_driver(&parsed)?;
                let report = service
                    .start_run(&request_id, &authorization, spec, driver.as_ref())
                    .await?;
                Ok::<serde_json::Value, crate::fabric_adapter::FabricServiceError>(
                    serde_json::to_value(&report).unwrap_or(serde_json::Value::Null),
                )
            }
            "observe" => {
                let driver = fabric_driver(&parsed)?;
                let report = service
                    .observe_all(&request_id, driver.as_ref(), parsed.limit, parsed.max_pages)
                    .await?;
                let projection = service.projection(&request_id).await?;
                Ok::<serde_json::Value, crate::fabric_adapter::FabricServiceError>(
                    serde_json::json!({
                        "observation": report,
                        "projection": projection,
                    }),
                )
            }
            "status" => {
                let driver = fabric_driver(&parsed)?;
                let report = service.refresh_status(&request_id, driver.as_ref()).await?;
                let projection = service.projection(&request_id).await?;
                Ok::<serde_json::Value, crate::fabric_adapter::FabricServiceError>(
                    serde_json::json!({
                        "status": report,
                        "projection": projection,
                    }),
                )
            }
            _ => {
                let driver = fabric_driver(&parsed)?;
                let report = service
                    .refresh_custody(&request_id, driver.as_ref())
                    .await?;
                let projection = service.projection(&request_id).await?;
                Ok::<serde_json::Value, crate::fabric_adapter::FabricServiceError>(
                    serde_json::json!({
                        "custody": report,
                        "projection": projection,
                    }),
                )
            }
        }
    };
    match runtime.block_on(work) {
        Ok(value) => {
            print_execution_json(&value);
            ExitCode::SUCCESS
        }
        Err(error) => fail(&format!("error: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::{cli_actor_scope, cli_has_personal_selection, render_active_project_plain};
    use hodei_boards_backlog::workspace::{
        ActiveProjectExplanation, ACTIVE_PROJECT_SCHEMA_VERSION,
    };

    fn explanation(truncated: bool) -> ActiveProjectExplanation {
        ActiveProjectExplanation {
            schema_version: ACTIVE_PROJECT_SCHEMA_VERSION,
            start: "/tmp/somewhere".to_string(),
            source: None,
            selected: None,
            ambiguous: false,
            conflict: None,
            candidates: Vec::new(),
            truncated,
        }
    }

    #[test]
    fn cli_actor_scope_covers_producer_and_inline_forms() {
        let owned =
            |args: &[&str]| -> Vec<String> { args.iter().map(|arg| (*arg).to_string()).collect() };
        assert_eq!(
            cli_actor_scope(&owned(&["task", "claim", "TASK-1", "--actor", "Alice"])),
            "alice"
        );
        assert_eq!(cli_actor_scope(&owned(&["--actor=@Alice"])), "alice");
        assert_eq!(cli_actor_scope(&owned(&["--accept-by", "Bob"])), "bob");
        assert_eq!(cli_actor_scope(&owned(&["--accept-by=Bob"])), "bob");
        assert_eq!(cli_actor_scope(&owned(&["--producer", "Probe"])), "probe");
        assert_eq!(cli_actor_scope(&owned(&["--producer=Probe"])), "probe");
        assert_eq!(cli_actor_scope(&owned(&["task", "create", "T"])), "");
    }

    #[test]
    fn personal_selection_detection_covers_both_spellings() {
        let owned =
            |args: &[&str]| -> Vec<String> { args.iter().map(|arg| (*arg).to_string()).collect() };
        assert!(cli_has_personal_selection(&owned(&[
            "create",
            "T",
            "--personal",
            "slug",
        ])));
        assert!(cli_has_personal_selection(&owned(&[
            "create",
            "T",
            "--personal=slug",
        ])));
        assert!(!cli_has_personal_selection(&owned(&[
            "create",
            "T",
            "--personalized",
        ])));
        assert!(!cli_has_personal_selection(&owned(&["create", "T"])));
    }

    #[test]
    fn active_project_plain_warns_when_discovery_is_truncated() {
        let text = render_active_project_plain(&explanation(true));
        assert!(
            text.contains("discoveryTruncated: true\n"),
            "truncated discovery must be marked, never shown as complete:\n{text}"
        );
        assert!(
            text.contains(
                "warning: project discovery was truncated; the candidate list may be incomplete\n"
            ),
            "truncated discovery must warn that the list may be incomplete:\n{text}"
        );

        let complete = render_active_project_plain(&explanation(false));
        assert!(
            !complete.contains("discoveryTruncated"),
            "complete discovery stays quiet:\n{complete}"
        );
        assert!(
            !complete.contains("warning: project discovery was truncated"),
            "complete discovery stays quiet:\n{complete}"
        );
    }
}
