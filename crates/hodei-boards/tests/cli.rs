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
