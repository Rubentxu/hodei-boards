//! Contract tests for the bootstrap binary output.

use std::process::Command;

fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
}

#[test]
fn version_reports_name_version_revision_and_profile() {
    let output = binary().arg("--version").output().expect("run --version");
    assert!(output.status.success());
    let line = String::from_utf8(output.stdout).expect("utf8");
    let line = line.trim();

    let prefix = format!(
        "{} {} (revision ",
        env!("CARGO_PKG_NAME"),
        env!("CARGO_PKG_VERSION")
    );
    assert!(line.starts_with(&prefix), "unexpected version line: {line}");
    let rest = line.strip_prefix(&prefix).expect("prefix");
    let (revision, profile_part) = rest.split_once(", profile ").expect("profile field");
    let profile = profile_part.strip_suffix(')').expect("closing paren");

    let clean_revision = revision.strip_suffix("-dirty").unwrap_or(revision);
    assert!(
        (clean_revision == "unknown" && revision == "unknown")
            || (clean_revision.len() == 12
                && clean_revision.bytes().all(|b| b.is_ascii_hexdigit())),
        "revision must be a 12-char hex SHA with optional -dirty suffix or unknown: {revision}"
    );
    assert!(
        profile == "debug" || profile == "release",
        "unexpected profile: {profile}"
    );
}

#[test]
fn version_line_matches_library_identity() {
    let output = binary().arg("-V").output().expect("run -V");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert_eq!(stdout.trim(), hodei_boards::build_info::version_line());
}

#[test]
fn help_prints_identity_and_usage() {
    let output = binary().arg("--help").output().expect("run --help");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(stdout.starts_with(&hodei_boards::build_info::version_line()));
    assert!(stdout.contains("Usage: hodei-boards [OPTIONS]"));
    assert!(stdout.contains("--version"));
    assert!(stdout.contains("--help"));
}

#[test]
fn no_args_prints_usage() {
    let output = binary().output().expect("run with no args");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(stdout.contains("Usage: hodei-boards [OPTIONS]"));
}

#[test]
fn unknown_argument_fails_with_usage_on_stderr() {
    let output = binary().arg("--nope").output().expect("run --nope");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8(output.stderr).expect("utf8");
    assert!(stderr.contains("unexpected argument '--nope'"));
    assert!(stderr.contains("Usage: hodei-boards [OPTIONS]"));
}

#[test]
fn help_lists_agent_instructions_and_mcp_commands() {
    let output = binary().arg("--help").output().expect("run --help");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(stdout.contains("instructions"));
    assert!(stdout.contains("agents --update-instructions"));
    assert!(stdout.contains("mcp start"));
}

#[test]
fn instructions_and_agents_commands_match_the_contract() {
    let listed = binary()
        .args(["instructions", "--list"])
        .output()
        .expect("list guides");
    assert!(listed.status.success());
    let listed = String::from_utf8(listed.stdout).expect("utf8");
    assert!(listed.contains("'backlog instructions overview'"));
    assert!(listed.contains("init-required"));

    let overview = binary()
        .args(["instructions", "overview"])
        .output()
        .expect("overview guide");
    assert!(overview.status.success());
    let overview = String::from_utf8(overview.stdout).expect("utf8");
    assert!(overview.contains("Backlog.md Overview"));

    let agents = binary()
        .args(["agents", "--help"])
        .output()
        .expect("agents help");
    assert!(agents.status.success());
    let agents = String::from_utf8(agents.stdout).expect("utf8");
    assert!(agents.contains("--update-instructions"));
}

fn scratch_project(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-cli-test-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let init = binary()
        .current_dir(&dir)
        .args([
            "init",
            "Probe",
            "--defaults",
            "--agent-instructions",
            "none",
            "--no-git",
        ])
        .output()
        .expect("init probe project");
    assert!(init.status.success(), "init failed: {init:?}");
    dir
}

fn run_agents_with_keys(dir: &std::path::Path, keys: &[u8]) -> std::process::Output {
    use std::io::Write as _;
    let mut child = binary()
        .current_dir(dir)
        .args(["agents", "--update-instructions"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn agents");
    child
        .stdin
        .as_mut()
        .expect("piped stdin")
        .write_all(keys)
        .expect("write keys");
    child.wait_with_output().expect("agents output")
}

#[test]
fn agents_update_writes_selected_files_through_the_selector() {
    let dir = scratch_project("select");
    // Space selects CLAUDE.md, Down + Space selects AGENTS.md, Enter confirms.
    let output = run_agents_with_keys(&dir, b" \x1b[B \r");
    assert!(output.status.success(), "agents failed: {output:?}");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("Select agent instruction files to update"),
        "prompt missing: {stdout}"
    );
    assert!(
        stdout.contains("Updated 2 agent instruction file(s): CLAUDE.md, AGENTS.md"),
        "summary missing: {stdout}"
    );
    for name in ["CLAUDE.md", "AGENTS.md"] {
        let content = std::fs::read_to_string(dir.join(name)).expect("written file");
        assert!(
            content.contains("<!-- BACKLOG.MD GUIDELINES START -->"),
            "{name}"
        );
        assert!(
            content.contains("backlog.md-instructions-version:"),
            "{name}"
        );
    }
    assert!(!dir.join("GEMINI.md").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn agents_update_without_selection_and_on_eof_writes_nothing() {
    let dir = scratch_project("none");
    let output = run_agents_with_keys(&dir, b"\r");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("No files selected for update."), "{stdout}");
    assert!(!dir.join("CLAUDE.md").exists());

    let eof = run_agents_with_keys(&dir, b"");
    assert!(eof.status.success());
    let stdout = String::from_utf8_lossy(&eof.stdout);
    assert!(
        stdout.contains("Select agent instruction files to update"),
        "prompt missing on EOF: {stdout}"
    );
    assert!(
        !stdout.contains("Updated"),
        "EOF must not summarize: {stdout}"
    );
    assert!(!dir.join("CLAUDE.md").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn agents_update_outside_a_project_fails() {
    let dir =
        std::env::temp_dir().join(format!("hodei-boards-cli-test-{}-bare", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("bare dir");
    let output = run_agents_with_keys(&dir, b"");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("Failed to update agent instructions"),
        "{stderr}"
    );
    assert!(
        stderr.contains("No Backlog project or workspace found."),
        "{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn task_view_with_hot_cache_stays_fresh_across_cli_mutations() {
    let dir = scratch_project("cache-view");
    let cache_dir =
        std::env::temp_dir().join(format!("hodei-boards-cache-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&cache_dir);
    std::fs::create_dir_all(&cache_dir).expect("cache dir");
    let tasks_dir = dir.join("backlog").join("tasks");
    let task_content = |number: u32, title: &str| {
        format!(
            "---\nid: TASK-{number}\ntitle: {title}\nstatus: To Do\ncreated_date: '2026-01-02T00:00:00Z'\n---\n\n## Description\n\nBody {number}\n"
        )
    };
    for number in 1..=70u32 {
        std::fs::write(
            tasks_dir.join(format!("task-{number} - Title {number}.md")),
            task_content(number, &format!("Title {number}")),
        )
        .expect("write task file");
    }
    let view = |id: &str| {
        let output = binary()
            .current_dir(&dir)
            .env("HODEI_BOARDS_CACHE_DIR", &cache_dir)
            .args(["task", "view", id, "--plain"])
            .output()
            .expect("run task view");
        assert!(output.status.success(), "view {id} failed: {output:?}");
        String::from_utf8(output.stdout).expect("utf8 view")
    };

    let first = view("TASK-70");
    assert!(first.contains("Title 70"), "{first}");
    let second = view("TASK-70");
    assert_eq!(second, first, "hot-cache view must be byte-identical");
    let cache_files: Vec<_> = std::fs::read_dir(&cache_dir)
        .expect("read cache dir")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".bin"))
        .collect();
    assert_eq!(
        cache_files.len(),
        1,
        "one cache file expected: {cache_files:?}"
    );
    assert!(
        std::fs::read_dir(&tasks_dir)
            .expect("read tasks dir")
            .filter_map(Result::ok)
            .all(|entry| entry.file_name().to_string_lossy().ends_with(".md")),
        "the cache must never live inside the canonical tasks tree"
    );

    // External one-file mutation: the mutated task is fresh, a sibling is
    // untouched.
    let sibling_before = view("TASK-69");
    std::fs::write(
        tasks_dir.join("task-70 - Title 70.md"),
        task_content(70, "Title 70 mutated externally"),
    )
    .expect("mutate task file");
    let mutated = view("TASK-70");
    assert!(mutated.contains("Title 70 mutated externally"), "{mutated}");
    assert_eq!(view("TASK-69"), sibling_before);

    // Mutations made by the CLI itself are visible right away too.
    let created = binary()
        .current_dir(&dir)
        .env("HODEI_BOARDS_CACHE_DIR", &cache_dir)
        .args(["task", "create", "Brand new task", "--plain"])
        .output()
        .expect("run task create");
    assert!(created.status.success(), "create failed: {created:?}");
    let created_entry = std::fs::read_dir(&tasks_dir)
        .expect("read tasks dir")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .find(|name| name.contains("Brand"))
        .expect("created task file");
    let created_id = created_entry
        .strip_prefix("task-")
        .and_then(|rest| rest.split(" -").next())
        .map(|number| format!("TASK-{number}"))
        .expect("created id from filename");
    assert!(view(&created_id).contains("Brand new task"));

    let edited = binary()
        .current_dir(&dir)
        .env("HODEI_BOARDS_CACHE_DIR", &cache_dir)
        .args([
            "task",
            "edit",
            "TASK-70",
            "--title",
            "Title 70 edited by CLI",
            "--plain",
        ])
        .output()
        .expect("run task edit");
    assert!(edited.status.success(), "edit failed: {edited:?}");
    assert!(view("TASK-70").contains("Title 70 edited by CLI"));

    let _ = std::fs::remove_dir_all(&cache_dir);
    let _ = std::fs::remove_dir_all(&dir);
}
