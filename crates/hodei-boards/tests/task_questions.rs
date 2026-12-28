//! Integration tests for the CLI questions family (HDB-144): the
//! extracted `task ask` / `task answer` module behind the `cli.rs`
//! dispatcher. Help texts, usage errors, exit codes, plain output,
//! author and positional parsing (including `--author=<name>`, the
//! `--` separator and repeated `--author`), JSON views and the
//! Markdown question sections match the pre-extraction CLI on
//! 3e20f46 exactly; failures never rewrite the task file. The
//! decisions/questions integration suite (`decisions_questions`)
//! keeps covering promotion and workspace metadata for the family.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Questions Family Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: \"/usr/bin/msedit\"\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

const TASK_CONTENT: &str = "---\nid: TASK-1\ntitle: Fix login\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nordinal: 1000\n---\n\n## Description\n\nDemo.\n";

const TASK_RELATIVE: &str = "backlog/tasks/task-1 - Fix-login.md";

const ASK_HELP: &str = "Usage: hodei-boards task ask <taskId> <question> [--author <name>]\n\nAdd a numbered question to a task body.\n\nOptions:\n  --author <name>  Name recorded with the question\n  --plain          Plain text output\n  -h, --help       Display this help\n";

const ANSWER_HELP: &str = "Usage: hodei-boards task answer <taskId> <number> <answer> [--author <name>]\n\nRecord one answer to an open task question.\n\nOptions:\n  --author <name>  Name recorded with the answer\n  --plain          Plain text output\n  -h, --help       Display this help\n";

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-questions-family-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    fs::create_dir_all(root.join("backlog/tasks")).expect("create tasks dir");
    fs::create_dir_all(root.join("backlog/archive/tasks")).expect("create archive dir");
    fs::write(root.join("backlog/config.yml"), CONFIG).expect("write config");
    fs::write(root.join(TASK_RELATIVE), TASK_CONTENT).expect("write task fixture");
    root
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

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn markdown(project: &Path) -> String {
    fs::read_to_string(project.join(TASK_RELATIVE)).expect("read task markdown")
}

/// Every usage diagnostic ends with the same help hint line.
fn usage(message: &str) -> String {
    format!("{message}\nRun with --help to see accepted fields and examples.\n")
}

fn assert_failure(project: &Path, args: &[&str], expected_stderr: &str) {
    let output = run(project, args);
    assert_eq!(output.status.code(), Some(1), "{args:?}");
    assert_eq!(stdout(&output), "", "{args:?}");
    assert_eq!(stderr(&output), expected_stderr, "{args:?}");
}

#[test]
fn help_texts_are_exact_for_both_commands() {
    let project = unique_project("help");
    for (args, expected) in [
        (vec!["task", "ask", "--help"], ASK_HELP),
        (vec!["task", "ask", "-h"], ASK_HELP),
        (vec!["task", "answer", "--help"], ANSWER_HELP),
        (vec!["task", "answer", "-h"], ANSWER_HELP),
    ] {
        let output = run(&project, &args);
        assert_eq!(output.status.code(), Some(0), "{args:?}");
        assert_eq!(stderr(&output), "", "{args:?}");
        assert_eq!(stdout(&output), expected, "{args:?}");
    }
    assert_eq!(markdown(&project), TASK_CONTENT);
}

#[test]
fn ask_usage_errors_are_exact_and_never_write() {
    let project = unique_project("ask-usage");
    for (args, expected) in [
        (
            vec!["task", "ask"],
            usage("error: missing required argument 'taskId'"),
        ),
        (
            vec!["task", "ask", "TASK-1"],
            usage("error: missing required argument 'question'"),
        ),
        (
            vec!["task", "ask", "--plain", "TASK-1"],
            usage("error: missing required argument 'question'"),
        ),
        (
            vec!["task", "ask", "TASK-1", "q", "extra"],
            usage(
                "error: too many arguments for 'ask'. Expected 2 arguments but got 3: TASK-1, q, extra.",
            ),
        ),
        (
            vec!["task", "ask", "TASK-1", "q", "--bogus"],
            usage("error: unknown option '--bogus'"),
        ),
        (
            vec!["task", "ask", "TASK-1", "q", "--bogus=x"],
            usage("error: unknown option '--bogus'"),
        ),
        (
            vec!["task", "ask", "TASK-1", "q", "--author"],
            usage("error: option '--author <name>' argument missing"),
        ),
        (
            vec!["task", "ask", "TASK-1", "q", "--author", "--plain"],
            usage("error: option '--author <name>' argument missing"),
        ),
        (
            vec!["task", "ask", "TASK-1", "q", "--json"],
            usage("error: unknown option '--json'"),
        ),
        (
            vec!["task", "--json", "ask", "TASK-1", "q"],
            usage("error: unknown option '--json'"),
        ),
    ] {
        assert_failure(&project, &args, &expected);
        assert_eq!(markdown(&project), TASK_CONTENT, "{args:?}");
    }
}

#[test]
fn answer_usage_and_number_errors_are_exact_and_never_write() {
    let project = unique_project("answer-usage");
    let bad_number =
        "Question number must be a positive integer (1 or greater). Try 'backlog task answer --help' for options.\n";
    for (args, expected) in [
        (
            vec!["task", "answer"],
            usage("error: missing required argument 'taskId'"),
        ),
        (
            vec!["task", "answer", "TASK-1"],
            usage("error: missing required argument 'number'"),
        ),
        (
            vec!["task", "answer", "TASK-1", "1"],
            usage("error: missing required argument 'answer'"),
        ),
        (
            vec!["task", "answer", "TASK-1", "1", "ans", "extra"],
            usage(
                "error: too many arguments for 'answer'. Expected 3 arguments but got 4: TASK-1, 1, ans, extra.",
            ),
        ),
        (
            vec!["task", "answer", "TASK-1", "1", "ans", "--bogus"],
            usage("error: unknown option '--bogus'"),
        ),
        (
            vec!["task", "answer", "TASK-1", "1", "ans", "--author"],
            usage("error: option '--author <name>' argument missing"),
        ),
        (
            vec!["task", "answer", "TASK-1", "1", "ans", "--json"],
            usage("error: unknown option '--json'"),
        ),
        (
            vec!["task", "--json", "answer", "TASK-1", "1", "ans"],
            usage("error: unknown option '--json'"),
        ),
    ] {
        assert_failure(&project, &args, &expected);
        assert_eq!(markdown(&project), TASK_CONTENT, "{args:?}");
    }
    for number in [
        "0",
        "01",
        "-1",
        "abc",
        "1.5",
        "99999999999999999999999999",
        "",
    ] {
        assert_failure(
            &project,
            &["task", "answer", "TASK-1", number, "ans"],
            bad_number,
        );
        assert_eq!(markdown(&project), TASK_CONTENT, "number {number:?}");
    }
}

#[test]
fn ask_and_answer_write_markdown_authors_and_json_view() {
    let project = unique_project("mutations");

    let ask_one = run(
        &project,
        &[
            "task",
            "ask",
            "TASK-1",
            "What now?",
            "--author",
            "@sam",
            "--plain",
        ],
    );
    assert!(ask_one.status.success(), "{}", stderr(&ask_one));
    assert_eq!(stdout(&ask_one), "Asked Q1 on TASK-1.\n");
    let after_ask = markdown(&project);
    assert!(
        after_ask.contains("## Questions & answers\n"),
        "{after_ask}"
    );
    assert!(
        after_ask.contains("<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked "),
        "{after_ask}"
    );
    assert!(
        after_ask.contains(" by @sam\n\n> What now?\n"),
        "{after_ask}"
    );
    assert!(after_ask.contains("\nupdated_date: '"), "{after_ask}");

    // `--author=<name>` inline plus the `--` separator keep a leading
    // dash in the question body.
    let ask_two = run(
        &project,
        &[
            "task",
            "ask",
            "TASK-1",
            "--author=@alex",
            "--",
            "-leading question?",
        ],
    );
    assert!(ask_two.status.success(), "{}", stderr(&ask_two));
    assert_eq!(stdout(&ask_two), "Asked Q2 on TASK-1.\n");

    // The number is trimmed; the author keeps single-spacing from the
    // shared mutation, exactly as the pre-extraction CLI recorded it.
    let answer_one = run(
        &project,
        &[
            "task",
            "answer",
            "TASK-1",
            " 1 ",
            "Do it",
            "--author",
            "@alex   smith",
            "--plain",
        ],
    );
    assert!(answer_one.status.success(), "{}", stderr(&answer_one));
    assert_eq!(stdout(&answer_one), "Answered Q1 on TASK-1.\n");

    // A repeated `--author` keeps the last value.
    let answer_two = run(
        &project,
        &[
            "task",
            "answer",
            "TASK-1",
            "2",
            "Use UTC",
            "--author",
            "ignored",
            "--author=jo",
        ],
    );
    assert!(answer_two.status.success(), "{}", stderr(&answer_two));
    assert_eq!(stdout(&answer_two), "Answered Q2 on TASK-1.\n");

    let body = markdown(&project);
    assert!(body.contains("### Q1\n"), "{body}");
    assert!(body.contains("Answered "), "{body}");
    assert!(body.contains(" by @alex smith\n\n> Do it\n"), "{body}");
    assert!(body.contains("> -leading question?\n"), "{body}");
    assert!(body.contains(" by jo\n\n> Use UTC\n"), "{body}");
    assert!(!body.contains("ignored"), "{body}");

    let view = run(&project, &["task", "view", "TASK-1", "--json"]);
    assert!(view.status.success(), "{}", stderr(&view));
    let parsed: serde_json::Value = serde_json::from_str(&stdout(&view)).expect("valid JSON view");
    let task = &parsed["task"];
    assert_eq!(task["needsFeedback"], false);
    let questions = task["questions"].as_array().expect("questions array");
    assert_eq!(questions.len(), 2);
    assert_eq!(questions[0]["index"], 1);
    assert_eq!(questions[0]["body"], "What now?");
    assert_eq!(questions[0]["author"], "@sam");
    assert_eq!(questions[0]["answer"]["body"], "Do it");
    assert_eq!(questions[0]["answer"]["author"], "@alex smith");
    assert_eq!(questions[1]["index"], 2);
    assert_eq!(questions[1]["body"], "-leading question?");
    assert_eq!(questions[1]["answer"]["author"], "jo");

    let needs = run(&project, &["task", "list", "--needs-feedback", "--plain"]);
    assert!(needs.status.success(), "{}", stderr(&needs));
    assert_eq!(stdout(&needs), "No tasks found.\n");
}

#[test]
fn domain_errors_are_exact_and_never_rewrite_the_file() {
    let project = unique_project("domain-errors");

    assert_failure(
        &project,
        &["task", "ask", "TASK-99", "q"],
        "Task not found: TASK-99\n",
    );
    assert_failure(
        &project,
        &["task", "answer", "TASK-99", "1", "ans"],
        "Task not found: TASK-99\n",
    );
    assert_failure(
        &project,
        &["task", "ask", "TASK-1", "   "],
        "A task question or answer cannot be empty.\n",
    );
    assert_failure(
        &project,
        &["task", "answer", "TASK-1", "1", "ans"],
        "Question Q1 not found on TASK-1.\n",
    );
    assert_eq!(markdown(&project), TASK_CONTENT);

    let asked = run(&project, &["task", "ask", "TASK-1", "Open?"]);
    assert!(asked.status.success(), "{}", stderr(&asked));
    let answered = run(&project, &["task", "answer", "TASK-1", "1", "Done"]);
    assert!(answered.status.success(), "{}", stderr(&answered));
    let settled = markdown(&project);

    assert_failure(
        &project,
        &["task", "answer", "TASK-1", "1", "Again"],
        "Question Q1 already has an answer.\n",
    );
    assert_failure(
        &project,
        &["task", "answer", "TASK-1", "9", "Nope"],
        "Question Q9 not found on TASK-1.\n",
    );
    // The shared mutation rejects an empty body before it ever
    // looks at whether the question is already answered.
    assert_failure(
        &project,
        &["task", "answer", "TASK-1", "1", "   "],
        "A task question or answer cannot be empty.\n",
    );
    // `promote-answer` stays in the dispatcher but reuses the moved
    // number validation: its diagnostic must not drift either.
    assert_failure(
        &project,
        &["task", "promote-answer", "TASK-1", "-1"],
        "Question number must be a positive integer (1 or greater). Try 'backlog task promote-answer --help' for options.\n",
    );
    assert_eq!(markdown(&project), settled);
}
