//! Command-line interface for local project initialization, configuration and
//! read-only task inspection.
//!
//! This entry point implements the local, filesystem-only surface:
//! init (with/without Git), config get/set/list, task list and task view in
//! plain and versioned JSON modes. Task writing, HTTP/MCP servers, tenants and
//! authorization decisions are deliberately out of this surface.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use hodei_boards_backlog::config::{
    decision_status_values, priority_options, project_values, task_type_values, BacklogConfig,
    ConfigNumber,
};
use hodei_boards_backlog::project::{
    has_git_repository, initialize_project, normalize_project_backlog_directory,
    resolve_runtime_cwd, ConfigLocation, InitOptions, ProjectContext, ProjectError,
};
use hodei_boards_backlog::render::{
    render_task_list_json, render_task_list_plain, render_task_view_json, render_task_view_plain,
    sort_for_list,
};
use hodei_boards_backlog::task::{
    load_all_tasks, resolve_task_for_view, task_readiness, Task, TaskError,
};
use hodei_boards_backlog::write_agent_instruction_file;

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

fn top_usage() -> String {
    format!(
        "{}\n\nhodei-boards — Hodei Boards local CLI\n\nUsage: hodei-boards [OPTIONS] [COMMAND]\n\nOptions:\n  -h, --help     Print this help and exit\n  -V, --version  Print version and build identity and exit\n\nCommands:\n  init [projectName] [options]   Initialize a local Backlog.md-compatible project\n  config get|set|list            Read or update project configuration\n  task list|view                 Read tasks as plain text or versioned JSON\n\nEnvironment:\n  BACKLOG_CWD   Directory used to resolve the project root (invalid paths fail with exit 1)\n\nInteractive TUI, task writes and server interfaces are not part of this build.\n",
        version_line()
    )
}

fn print_help(text: &str) -> ExitCode {
    print!("{text}");
    ExitCode::SUCCESS
}

fn fail(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::from(1)
}

fn fail_exit2(message: &str) -> ExitCode {
    eprintln!("{message}");
    ExitCode::from(2)
}

fn project_context() -> Result<ProjectContext, ExitCode> {
    ProjectContext::open_runtime(None).map_err(|error| fail(&error.to_string()))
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
pub fn run<I: IntoIterator<Item = String>>(args: I) -> ExitCode {
    let args: Vec<String> = args.into_iter().collect();
    let Some(first) = args.first() else {
        print!("{}", top_usage());
        return ExitCode::SUCCESS;
    };
    match first.as_str() {
        "-h" | "--help" => print!("{}", top_usage()),
        "-V" | "--version" => println!("{}", version_line()),
        "init" => return run_init(&args[1..]),
        "config" => return run_config(&args[1..]),
        "task" | "tasks" => return run_task(&args[1..]),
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

const INIT_HELP: &str = "Usage: hodei-boards init [options] [projectName]\n\nInitialize a local Backlog.md-compatible project layout and configuration.\nNon-interactive: a project name is required.\n\nOptions:\n  --no-git                      Initialize without Git integration (filesystem-only)\n  --defaults                    Use default values for all prompts\n  --backlog-dir <path>          backlog, .backlog, or a project-relative path\n  --config-location <location>  folder or root (backlog.config.yml)\n  --task-prefix <prefix>        Task ID prefix (letters only, default task)\n  --agent-instructions <list>   claude, agents, gemini, copilot, cursor, none\n  --integration-mode <mode>     cli, mcp, or none (default cli)\n  --check-branches <boolean>    Check task states across active branches\n  --include-remote <boolean>    Include remote branches\n  --branch-days <number>        Days a branch stays active (default 30)\n  --bypass-git-hooks <boolean>  Bypass git hooks on commits\n  --zero-padded-ids <number>    Zero-padding digits for task IDs\n  --default-editor <editor>     Default editor command\n  --web-port <number>           Web UI port (default 6420)\n  --auto-open-browser <boolean> Open browser automatically\n  -h, --help                    Display this help\n\nEffects:\n  Creates the backlog directory layout (tasks, drafts, docs, decisions, milestones, archive/*)\n  and writes config.yml or backlog.config.yml. --no-git never invokes Git.\n  Exit 1 on invalid options, missing project name, or missing Git repository without --no-git.\n";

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

fn run_init(args: &[String]) -> ExitCode {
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

const TASK_HELP: &str = "Usage: hodei-boards task <command> [options]\n\nRead tasks from the local working copy.\n\nCommands:\n  list [options]        List tasks grouped by status\n  view <id> [options]   Show one task\n\nUse --plain for text output or --json for versioned machine-readable output.\n";

const TASK_LIST_HELP: &str = "Usage: hodei-boards task list [options]\n\nList tasks grouped by status.\n\nOptions:\n  -s, --status <status>         Filter by status (repeatable or comma-separated)\n  --exclude-status <status>     Exclude status (repeatable or comma-separated)\n  -a, --assignee <assignee>     Filter by assignee\n  --unassigned                  Filter tasks without an assignee\n  -m, --milestone <milestone>   Filter by milestone\n  -p, --parent <taskId>         Filter by parent task ID\n  --priority <priority>         Filter by configured priority\n  --type <type>                 Filter by configured task type\n  --project <project>           Filter by configured project\n  -l, --labels <labels>         Require every comma-separated label\n  --search <query>              Search title, description, notes and metadata\n  --needs-feedback              Only tasks with unanswered questions\n  --ready                       Only ready tasks in the initial status\n  --limit <number>              Limit tasks displayed after sorting\n  --sort <field>                priority, id, or ordinal\n  --max-count <n>               Print at most n items\n  --skip <n>                    Skip n items\n  --count                       Print only the number of matching tasks\n  --plain                       Plain text output\n  --json                        Versioned JSON output (schemaVersion 1)\n  -h, --help                    Display this help\n\nRead-only: this command never writes task files. Exit 1 when config is invalid,\nno project is found, or a priority/type filter is not configured.\n";

const TASK_VIEW_HELP: &str = "Usage: hodei-boards task view <id> [options]\n\nShow one task from the local working copy.\n\nOptions:\n  --plain   Plain text output\n  --json    Versioned JSON output (schemaVersion 1)\n  -h, --help Display this help\n\nExit 1 with a lookup hint when the task does not exist.\n";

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

fn parse_list_positive(value: &str, option: &str) -> Result<usize, String> {
    match value.trim().parse::<usize>() {
        Ok(number) if number >= 1 => Ok(number),
        _ => Err(format!(
            "{option} must be a positive integer (1 or greater). Try 'backlog task list --help' for options."
        )),
    }
}

fn parse_list_skip(value: &str) -> Result<usize, String> {
    match value.trim().parse::<usize>() {
        Ok(number) => Ok(number),
        _ => Err(
            "--skip must be a non-negative integer (0 or greater). Try 'backlog task list --help' for options."
                .to_string(),
        ),
    }
}

fn task_usage_error(message: &str) -> ExitCode {
    fail(&format!(
        "{message}\nRun with --help to see accepted fields and examples."
    ))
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
    if cursor < args.len() && matches!(args[cursor].as_str(), "list" | "view") {
        let subcommand = args[cursor].as_str();
        let mut rest: Vec<String> = Vec::new();
        if plain {
            rest.push("--plain".to_string());
        }
        if json {
            rest.push("--json".to_string());
        }
        rest.extend(args[cursor + 1..].iter().cloned());
        return match subcommand {
            "list" => task_list(&rest),
            _ => task_view(&rest),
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

fn task_list(args: &[String]) -> ExitCode {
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
                Ok(value) => options.status.extend(split_values(&value)),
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
                .and_then(|value| parse_list_positive(&value, "--limit"))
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
                .and_then(|value| parse_list_positive(&value, "--max-count"))
            {
                Ok(value) => options.max_count = Some(value),
                Err(message) => return fail(&message),
            },
            "--skip" => match take_value("--skip <n>", &mut index)
                .and_then(|value| parse_list_skip(&value))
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
        return fail("--watch is not supported by this build; use --json for a snapshot.");
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let all_tasks = match load_all_tasks(&project) {
        Ok(tasks) => tasks,
        Err(error) => return fail(&error.to_string()),
    };
    let active_tasks: Vec<Task> = all_tasks
        .iter()
        .filter(|task| !task.archived)
        .cloned()
        .collect();
    let config = &project.config;
    let mut filtered = active_tasks;
    if !options.status.is_empty() {
        filtered.retain(|task| {
            options
                .status
                .iter()
                .any(|status| task.status.trim().eq_ignore_ascii_case(status.trim()))
        });
    }
    if !options.exclude_status.is_empty() {
        filtered.retain(|task| {
            !options
                .exclude_status
                .iter()
                .any(|status| task.status.trim().eq_ignore_ascii_case(status.trim()))
        });
    }
    if options.unassigned {
        filtered.retain(|task| task.assignee.is_empty());
    }
    if let Some(assignee) = &options.assignee {
        let needle = assignee.trim().trim_start_matches('@').to_lowercase();
        filtered.retain(|task| {
            task.assignee
                .iter()
                .any(|existing| existing.trim().trim_start_matches('@').to_lowercase() == needle)
        });
    }
    if let Some(milestone) = &options.milestone {
        let needle = milestone.trim().to_lowercase();
        filtered.retain(|task| {
            task.milestone
                .as_ref()
                .is_some_and(|existing| existing.to_lowercase().contains(&needle))
        });
    }
    if let Some(parent) = &options.parent {
        let prefix = config
            .task_prefix
            .clone()
            .unwrap_or_else(|| "task".to_string());
        filtered.retain(|task| {
            task.parent_task_id.as_ref().is_some_and(|existing| {
                hodei_boards_backlog::task_ids_equal(parent, existing, &prefix)
            })
        });
    }
    if let Some(priority) = &options.priority {
        let options_list = priority_options(config);
        let normalized = priority.trim().to_lowercase();
        let Some((_, canonical)) = options_list
            .iter()
            .find(|(label, value)| label.to_lowercase() == normalized || *value == normalized)
        else {
            let labels = options_list
                .iter()
                .map(|(label, _)| label.clone())
                .collect::<Vec<_>>()
                .join(", ");
            return fail(&format!(
                "Invalid priority: {priority}. Valid values are: {labels}"
            ));
        };
        filtered.retain(|task| task.priority.as_deref() == Some(canonical.as_str()));
    }
    if !options.task_type.is_empty() {
        let configured = task_type_values(config);
        let mut canonical_types = Vec::new();
        for requested in &options.task_type {
            match configured
                .iter()
                .find(|candidate| candidate.to_lowercase() == requested.trim().to_lowercase())
            {
                Some(found) => canonical_types.push(found.to_lowercase()),
                None => {
                    return fail(&format!(
                        "Invalid type: {requested}. Valid types are: {}",
                        configured.join(", ")
                    ));
                }
            }
        }
        filtered.retain(|task| {
            task.task_type
                .as_ref()
                .is_some_and(|task_type| canonical_types.contains(&task_type.to_lowercase()))
        });
    }
    if !options.project.is_empty() {
        let configured = project_values(config);
        let mut canonical_projects = Vec::new();
        for requested in &options.project {
            match configured
                .iter()
                .find(|candidate| candidate.to_lowercase() == requested.trim().to_lowercase())
            {
                Some(found) => canonical_projects.push(found.to_lowercase()),
                None => {
                    if configured.is_empty() {
                        return fail(&format!(
                            "No projects are configured. Add a 'projects:' list to {}.",
                            project.config_path.display()
                        ));
                    }
                    return fail(&format!(
                        "Invalid project: {requested}. Valid projects are: {}",
                        configured.join(", ")
                    ));
                }
            }
        }
        filtered.retain(|task| {
            task.project.as_ref().is_some_and(|project_value| {
                canonical_projects.contains(&project_value.to_lowercase())
            })
        });
    }
    if !options.labels.is_empty() {
        filtered.retain(|task| {
            options.labels.iter().all(|required| {
                task.labels
                    .iter()
                    .any(|label| label.to_lowercase() == required.to_lowercase())
            })
        });
    }
    if let Some(search) = &options.search {
        let needle = search.to_lowercase();
        filtered.retain(|task| {
            let haystack = format!(
                "{} {} {} {} {}",
                task.id,
                task.title,
                task.description,
                task.raw_content,
                task.labels.join(" ")
            )
            .to_lowercase();
            haystack.contains(&needle)
        });
    }
    if options.needs_feedback {
        filtered.retain(|_| false);
    }
    if options.ready {
        filtered.retain(|task| task_readiness(task, &all_tasks, config).is_ready);
    }
    let sorted = sort_for_list(&filtered, options.sort.as_deref(), config);
    let total = sorted.len();
    let mut windowed = sorted;
    if let Some(skip) = options.skip {
        if skip >= windowed.len() {
            windowed.clear();
        } else {
            windowed.drain(..skip);
        }
    }
    if let Some(limit) = options.max_count.or(options.limit) {
        windowed.truncate(limit);
    }
    if options.count {
        println!("{}", total);
        return ExitCode::SUCCESS;
    }
    if options.json {
        print!("{}", render_task_list_json(&windowed, &all_tasks, config));
    } else {
        print!(
            "{}",
            render_task_list_plain(&windowed, options.sort.as_deref(), config)
        );
    }
    let _ = options.plain;
    ExitCode::SUCCESS
}

fn task_view(args: &[String]) -> ExitCode {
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
    let all_tasks = match load_all_tasks(&project) {
        Ok(tasks) => tasks,
        Err(error) => return fail(&error.to_string()),
    };
    let task = match resolve_task_for_view(&project, &all_tasks, &id) {
        Ok(Some(task)) => task,
        Ok(None) => {
            return fail(&format!(
                "Task {id} not found. Task lookups read only the local working copy; use 'backlog browser' to see tasks from other branches."
            ));
        }
        Err(error) => return fail(&error.to_string()),
    };
    if json {
        print!(
            "{}",
            render_task_view_json(&task, &all_tasks, &project.config, &project.root)
        );
    } else {
        let rendered = render_task_view_plain(&task, &all_tasks, &project.config, &project.root);
        println!("{rendered}");
    }
    ExitCode::SUCCESS
}

#[allow(dead_code)]
fn _keep_task_error() -> Option<TaskError> {
    None
}
