//! CLI `task ask` and `task answer` commands (HDB-144).
//!
//! This module owns the questions family extracted from the `cli.rs`
//! dispatcher: both commands share the `--author` option and the
//! positional-argument parsing, and `task answer` shares its
//! question-number validation with `task promote-answer`, which
//! stays in `cli.rs` and reuses the helpers here. The dispatcher in
//! `cli.rs` remains the single dispatch point and routes `ask` and
//! `answer` to [`task_ask`] and [`task_answer`]; command names, help
//! texts, usage errors, exit codes, plain output and the Markdown
//! question sections written through the backlog mutation are
//! unchanged by the extraction.

use std::io::Write as _;
use std::process::ExitCode;

use hodei_boards_backlog::mutate::{
    edit_task, AnswerQuestionInput, EditTaskInput, MutationError, QuestionInput,
};

use crate::cli::{
    commit_task_edit_result, fail, print_help, project_context, take_option_value, task_usage_error,
};

/// Help text for `task ask`, printed verbatim by `-h` / `--help`.
const TASK_ASK_HELP: &str = "Usage: hodei-boards task ask <taskId> <question> [--author <name>]\n\nAdd a numbered question to a task body.\n\nOptions:\n  --author <name>  Name recorded with the question\n  --plain          Plain text output\n  -h, --help       Display this help\n";
/// Help text for `task answer`, printed verbatim by `-h` / `--help`.
const TASK_ANSWER_HELP: &str = "Usage: hodei-boards task answer <taskId> <number> <answer> [--author <name>]\n\nRecord one answer to an open task question.\n\nOptions:\n  --author <name>  Name recorded with the answer\n  --plain          Plain text output\n  -h, --help       Display this help\n";

/// Prints one success line to stdout, ignoring write failures exactly
/// like the `println!` macro in `cli.rs` does.
fn print_line(text: &str) {
    let _ = writeln!(std::io::stdout(), "{text}");
}

/// True when a token is a negative number: a question number, not an option.
pub(crate) fn looks_like_negative_number(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('-') else {
        return false;
    };
    !rest.is_empty() && rest.chars().any(|ch| ch.is_ascii_digit()) && rest.parse::<f64>().is_ok()
}

/// Parses a question number, rejecting empty, zero-led and non-digit
/// input with the committed diagnostic for `help_command`.
pub(crate) fn parse_positive_question_number(
    raw: &str,
    help_command: &str,
) -> Result<u32, ExitCode> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('0')
        || !trimmed.chars().all(|ch| ch.is_ascii_digit())
    {
        return Err(fail(&format!(
            "Question number must be a positive integer (1 or greater). Try '{help_command}' for options."
        )));
    }
    trimmed.parse::<u32>().map_err(|_| {
        fail(&format!(
            "Question number must be a positive integer (1 or greater). Try '{help_command}' for options."
        ))
    })
}

/// Adds a numbered question to a task body (`task ask`).
pub(crate) fn task_ask(args: &[String]) -> ExitCode {
    let mut author: Option<String> = None;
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
            "-h" | "--help" => return print_help(TASK_ASK_HELP),
            "--plain" => {}
            "--author" => author = Some(value!("--author <name>")),
            other if other.starts_with('-') => {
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
        return task_usage_error("error: missing required argument 'question'");
    }
    if positionals.len() > 2 {
        return task_usage_error(&format!(
            "error: too many arguments for 'ask'. Expected 2 arguments but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let input = EditTaskInput {
        ask_question: Some(QuestionInput {
            body: positionals[1].clone(),
            author,
        }),
        ..EditTaskInput::default()
    };
    match edit_task(&project, &positionals[0], input) {
        Ok(result) => {
            if let Err(message) = commit_task_edit_result(&project, None, &result, false) {
                return fail(&message);
            }
            let number = result
                .task
                .questions
                .last()
                .map(|question| question.index)
                .unwrap_or(0);
            print_line(&format!("Asked Q{number} on {}.", result.task.id));
            ExitCode::SUCCESS
        }
        Err(MutationError::NotFound { id }) => fail(&format!("Task not found: {id}")),
        Err(error) => fail(&error.to_string()),
    }
}

/// Records one answer to an open task question (`task answer`).
pub(crate) fn task_answer(args: &[String]) -> ExitCode {
    let mut author: Option<String> = None;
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
            "-h" | "--help" => return print_help(TASK_ANSWER_HELP),
            "--plain" => {}
            "--author" => author = Some(value!("--author <name>")),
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
    if positionals.len() == 2 {
        return task_usage_error("error: missing required argument 'answer'");
    }
    if positionals.len() > 3 {
        return task_usage_error(&format!(
            "error: too many arguments for 'answer'. Expected 3 arguments but got {}: {}.",
            positionals.len(),
            positionals.join(", ")
        ));
    }
    let number = match parse_positive_question_number(&positionals[1], "backlog task answer --help")
    {
        Ok(number) => number,
        Err(code) => return code,
    };
    let project = match project_context() {
        Ok(project) => project,
        Err(code) => return code,
    };
    let input = EditTaskInput {
        answer_question: Some(AnswerQuestionInput {
            index: number,
            body: positionals[2].clone(),
            author,
        }),
        ..EditTaskInput::default()
    };
    match edit_task(&project, &positionals[0], input) {
        Ok(result) => {
            if let Err(message) = commit_task_edit_result(&project, None, &result, false) {
                return fail(&message);
            }
            print_line(&format!("Answered Q{number} on {}.", result.task.id));
            ExitCode::SUCCESS
        }
        Err(MutationError::NotFound { id }) => fail(&format!("Task not found: {id}")),
        Err(error) => fail(&error.to_string()),
    }
}
