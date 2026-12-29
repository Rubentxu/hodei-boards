//! Integration tests for the redacted support bundle (HDB-302).
//!
//! `hodei-boards doctor --support` prints versions, platform, project
//! paths, counts and channel health for an issue report. It must never
//! leak task titles or bodies, corpus file names, or secret values, even
//! when the corpus itself contains credential-looking lines. The plain
//! corpus doctor keeps its review output, but credential values inside
//! reference lines are redacted there too.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const CONFIG: &str = "project_name: \"Support Fixture\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\ndefault_editor: '/usr/bin/msedit'\nauto_open_browser: true\ndefault_port: 6420\nbrowser_hostname: \"127.0.0.1\"\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n";

struct TempProject {
    path: PathBuf,
}

impl TempProject {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("hodei-boards-{label}-{nanos}-{unique}"));
        fs::create_dir_all(&path).expect("create temp dir");
        let project = Self { path };
        project.write("backlog/config.yml", CONFIG);
        for directory in [
            "backlog/tasks",
            "backlog/docs",
            "backlog/decisions",
            "backlog/drafts",
            "backlog/archive/tasks",
        ] {
            fs::create_dir_all(project.path.join(directory)).expect("create project directory");
        }
        project
    }

    fn path(&self) -> &Path {
        &self.path
    }

    fn write(&self, relative: &str, content: &str) {
        let target = self.path.join(relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(target, content).expect("write fixture file");
    }
}

impl Drop for TempProject {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn run_in(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .args(args)
        .current_dir(root)
        .env_remove("BACKLOG_CWD")
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env_remove("HODEI_BOARDS_WORKSPACE_FILE")
        .output()
        .expect("run hodei-boards")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf8 stdout")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("utf8 stderr")
}

fn task_markdown(id: &str, title: &str, body: &str) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\ncreated_date: '2026-01-01T00:00:00Z'\ndependencies: []\n---\n\n## Description\n\n{body}\n"
    )
}

#[test]
fn support_bundle_redacts_secrets_and_task_content() {
    let project = TempProject::new("support-redaction");
    let body = "Authorization: Bearer SUPPORT-TOKEN-MARKER\n\
                token=SUPPORT-ASSIGN-MARKER password: SUPPORT-PASS-MARKER\n\
                https://user:SUPPORT-URLPASS-MARKER@example.invalid/hook\n\
                -----BEGIN PRIVATE KEY-----\nSUPPORT-PEM-MARKER\n-----END PRIVATE KEY-----\n\
                Ordinary task prose that must stay inside the task file.";
    project.write(
        "backlog/tasks/task-1 - SUPPORT-TITLE-MARKER.md",
        &task_markdown("task-1", "SUPPORT-TITLE-MARKER", body),
    );

    let output = run_in(project.path(), &["doctor", "--support"]);
    assert_eq!(
        output.status.code(),
        Some(0),
        "support bundle succeeds on a healthy project: {}",
        stderr(&output)
    );
    let text = stdout(&output);
    for expected in [
        "support bundle (redacted",
        "version: hodei-boards ",
        "platform: os=",
        "counts.tasks: 1",
        "corpus.healthy: true",
        "channels.external_releases: pending",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    for marker in [
        "SUPPORT-TOKEN-MARKER",
        "SUPPORT-ASSIGN-MARKER",
        "SUPPORT-PASS-MARKER",
        "SUPPORT-URLPASS-MARKER",
        "SUPPORT-PEM-MARKER",
        "SUPPORT-TITLE-MARKER",
        "Ordinary task prose",
        "task-1 - SUPPORT",
    ] {
        assert!(
            !text.contains(marker) && !stderr(&output).contains(marker),
            "support output leaked {marker:?}:\n{text}"
        );
    }
}

#[test]
fn support_bundle_without_project_exits_1_without_leaking() {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let empty = std::env::temp_dir().join(format!("hodei-boards-no-project-{nanos}-{unique}"));
    fs::create_dir_all(&empty).expect("create temp dir");

    let output = run_in(&empty, &["doctor", "--support"]);
    assert_eq!(output.status.code(), Some(1), "no project resolves");
    let text = stdout(&output);
    assert!(text.contains("support bundle (redacted"), "{text}");
    assert!(text.contains("project: unavailable"), "{text}");
    assert!(text.contains("channels.npm: pending"), "{text}");

    let _ = fs::remove_dir_all(&empty);
}

#[test]
fn doctor_preview_redacts_secrets_in_reference_lines() {
    let project = TempProject::new("doctor-reference-redaction");
    project.write(
        "backlog/tasks/task-1 - First.md",
        &task_markdown("task-1", "First", "First body."),
    );
    project.write(
        "backlog/tasks/task-1 - Second.md",
        &task_markdown("task-1", "Second", "Second body."),
    );
    project.write(
        "backlog/tasks/task-3 - Reviewer.md",
        &task_markdown(
            "task-3",
            "Reviewer",
            "See task-1 for details. Authorization: Bearer SUPPORT-DOCTOR-TOKEN",
        ),
    );

    let output = run_in(project.path(), &["doctor"]);
    assert_eq!(output.status.code(), Some(1), "doctor fails on duplicates");
    let text = stdout(&output);
    assert!(
        !text.contains("SUPPORT-DOCTOR-TOKEN"),
        "doctor leaked a bearer token:\n{text}"
    );
    assert!(text.contains("<redacted>"), "redaction marker missing:\n{text}");
    assert!(
        text.contains("See task-1"),
        "ordinary reference text must survive:\n{text}"
    );
}

/// Plants duplicate `task-1` files plus one reviewer task per given
/// reference line, runs the classic doctor, and asserts every planted
/// marker is absent from stdout while the redaction marker and the
/// ordinary `task-1` reference survive. The reference lines are the
/// observable surface of `support_redact` in the classic doctor.
fn assert_reference_lines_redacted(label: &str, lines: &[(&str, &str)], markers: &[&str]) {
    let project = TempProject::new(label);
    project.write(
        "backlog/tasks/task-1 - First.md",
        &task_markdown("task-1", "First", "First body."),
    );
    project.write(
        "backlog/tasks/task-1 - Second.md",
        &task_markdown("task-1", "Second", "Second body."),
    );
    for (id, body) in lines {
        project.write(
            &format!("backlog/tasks/{id} - Reviewer.md"),
            &task_markdown(id, "Reviewer", body),
        );
    }

    let output = run_in(project.path(), &["doctor"]);
    assert_eq!(output.status.code(), Some(1), "doctor fails on duplicates");
    let text = stdout(&output);
    for marker in markers {
        assert!(
            !text.contains(marker),
            "doctor leaked planted marker {marker:?}:\n{text}"
        );
    }
    assert!(text.contains("<redacted>"), "redaction marker missing:\n{text}");
    assert!(
        text.contains("task-1"),
        "ordinary reference must survive:\n{text}"
    );
}

#[test]
fn doctor_redacts_spaced_equals_assignment() {
    // Gap (a): `token = SECRET` — the separator word must not be
    // consumed as the value.
    assert_reference_lines_redacted(
        "doctor-spaced-equals",
        &[(
            "task-3",
            "See task-1 token = SUPPORT-SPACE-EQUALS-MARKER other token= SUPPORT-SPACE-EQUALS-B",
        )],
        &[
            "SUPPORT-SPACE-EQUALS-MARKER",
            "SUPPORT-SPACE-EQUALS-B",
        ],
    );
}

#[test]
fn doctor_redacts_json_spaced_credentials() {
    // Gap (b): JSON spellings with quotes and spaces around the colon.
    assert_reference_lines_redacted(
        "doctor-json-spaced",
        &[
            (
                "task-3",
                "See task-1 {\"token\": \"SUPPORT-JSON-TOKEN\"}",
            ),
            (
                "task-4",
                "See task-1 \"password\" : \"SUPPORT-JSON-PASS\"",
            ),
        ],
        &["SUPPORT-JSON-TOKEN", "SUPPORT-JSON-PASS"],
    );
}

#[test]
fn doctor_redacts_hyphenated_and_spaced_keys() {
    // Gap (c): hyphen/underscore/space are the same key separator.
    assert_reference_lines_redacted(
        "doctor-hyphen-key",
        &[
            ("task-3", "See task-1 api-key=SUPPORT-HYPHEN-KEY"),
            (
                "task-4",
                "See task-1 Api-Key: SUPPORT-HYPHEN-KEY2",
            ),
            ("task-5", "See task-1 api key: SUPPORT-SPACE-KEY"),
        ],
        &[
            "SUPPORT-HYPHEN-KEY",
            "SUPPORT-HYPHEN-KEY2",
            "SUPPORT-SPACE-KEY",
        ],
    );
}

#[test]
fn doctor_redacts_multiword_password_values() {
    // Gap (d): a colon-form value spanning several words masks to the
    // end of the line, in both spaced and in-word spellings.
    assert_reference_lines_redacted(
        "doctor-multiword-password",
        &[
            (
                "task-3",
                "See task-1 password: SUPPORT-MULTIWORD-A SUPPORT-MULTIWORD-B tail",
            ),
            (
                "task-4",
                "See task-1 password:SUPPORT-MULTIWORD-C SUPPORT-MULTIWORD-D",
            ),
        ],
        &[
            "SUPPORT-MULTIWORD-A",
            "SUPPORT-MULTIWORD-B",
            "SUPPORT-MULTIWORD-C",
            "SUPPORT-MULTIWORD-D",
        ],
    );
}

#[test]
fn doctor_redacts_every_url_in_line() {
    // Gap (e): a URL without userinfo first must not stop the scan;
    // userinfo in every later URL of the line is masked.
    assert_reference_lines_redacted(
        "doctor-multiple-urls",
        &[(
            "task-3",
            "See task-1 https://example.invalid/plain \
             https://user:SUPPORT-SECOND-URL@example.invalid/a \
             https://admin:SUPPORT-THIRD-URL@example.invalid/b end",
        )],
        &["SUPPORT-SECOND-URL", "SUPPORT-THIRD-URL"],
    );
}

#[test]
fn doctor_redacts_dotted_and_token_keys_all_forms() {
    // Reviewer counterexamples (HDB-302 re-review): dotted keys and
    // `*_token` keys must redact in every form — one-word, spaced
    // equals and JSON — through the single stem classifier.
    assert_reference_lines_redacted(
        "doctor-dotted-token-keys",
        &[
            ("task-3", "See task-1 api.key=SUPPORT-DOT-EQ"),
            ("task-4", "See task-1 \"api.key\":\"SUPPORT-DOT-JSON\""),
            ("task-5", "See task-1 api.key = SUPPORT-DOT-SPACED"),
            ("task-6", "See task-1 access_token = SUPPORT-ACC-SPACED"),
            (
                "task-7",
                "See task-1 {\"access_token\": \"SUPPORT-ACC-JSON\"}",
            ),
            (
                "task-8",
                "See task-1 \"access_token\" : \"SUPPORT-ACC-JSPACE\"",
            ),
            ("task-9", "See task-1 access_token=SUPPORT-ACC-CONTROL"),
        ],
        &[
            "SUPPORT-DOT-EQ",
            "SUPPORT-DOT-JSON",
            "SUPPORT-DOT-SPACED",
            "SUPPORT-ACC-SPACED",
            "SUPPORT-ACC-JSON",
            "SUPPORT-ACC-JSPACE",
            "SUPPORT-ACC-CONTROL",
        ],
    );
}

#[test]
fn doctor_redacts_bare_password_to_end_of_line() {
    // Reviewer counterexample: the bare form with no separator
    // (`password abc def`) masks to the end of the line, fail-closed;
    // nothing after the credential key survives.
    let project = TempProject::new("doctor-bare-password");
    project.write(
        "backlog/tasks/task-1 - First.md",
        &task_markdown("task-1", "First", "First body."),
    );
    project.write(
        "backlog/tasks/task-1 - Second.md",
        &task_markdown("task-1", "Second", "Second body."),
    );
    project.write(
        "backlog/tasks/task-3 - Reviewer.md",
        &task_markdown(
            "task-3",
            "Reviewer",
            "See task-1 password SUPPORT-BARE-A SUPPORT-BARE-B tailword",
        ),
    );

    let output = run_in(project.path(), &["doctor"]);
    assert_eq!(output.status.code(), Some(1), "doctor fails on duplicates");
    let text = stdout(&output);
    for marker in ["SUPPORT-BARE-A", "SUPPORT-BARE-B", "tailword"] {
        assert!(
            !text.contains(marker),
            "doctor leaked {marker:?} after bare password:\n{text}"
        );
    }
    assert!(
        text.contains("<redacted>"),
        "redaction marker missing:\n{text}"
    );
    assert!(
        text.contains("See task-1"),
        "text before the credential key must survive:\n{text}"
    );
}

#[test]
fn doctor_redacts_stem_variant_credentials() {
    // Own adversarial probes of the same class, not enumerated by
    // the reviewer: suffixed/prefixed credential keys redact in
    // every form through the shared stem classifier.
    assert_reference_lines_redacted(
        "doctor-stem-variants",
        &[
            ("task-3", "See task-1 refresh-token: SUPPORT-ADV-REFRESH"),
            ("task-4", "See task-1 client_secret = SUPPORT-ADV-CLIENT"),
            (
                "task-5",
                "See task-1 Authorization: Bearer SUPPORT-ADV-BEARER extra",
            ),
            ("task-6", "See task-1 my_password_hint=SUPPORT-ADV-HINT"),
            ("task-7", "See task-1 X-Api-Key: SUPPORT-ADV-XAPI"),
            ("task-8", "See task-1 api key=SUPPORT-ADV-SPACEKEY"),
        ],
        &[
            "SUPPORT-ADV-REFRESH",
            "SUPPORT-ADV-CLIENT",
            "SUPPORT-ADV-BEARER",
            "SUPPORT-ADV-HINT",
            "SUPPORT-ADV-XAPI",
            "SUPPORT-ADV-SPACEKEY",
        ],
    );
}

#[test]
fn doctor_redacts_attached_quoted_values_spanning_words() {
    // Reviewer probe (HDB-302 re-review): an attached quoted value
    // (`access_token="abc def"`) spans words in the one-word and
    // pair branches too, not only in the spaced branch; no word of
    // the value may survive. An unclosed quote masks to the end of
    // the line, fail-closed.
    assert_reference_lines_redacted(
        "doctor-attached-quoted",
        &[
            (
                "task-3",
                "See task-1 access_token=\"SUPPORT-QUOTED-ACC-A SUPPORT-QUOTED-ACC-B\"",
            ),
            (
                "task-4",
                "See task-1 api.key=\"SUPPORT-QUOTED-DOT-A SUPPORT-QUOTED-DOT-B\"",
            ),
            (
                "task-5",
                "See task-1 api key=\"SUPPORT-QUOTED-PAIR-A SUPPORT-QUOTED-PAIR-B\"",
            ),
            (
                "task-6",
                "See task-1 access_token='SUPPORT-QUOTED-SQ-A SUPPORT-QUOTED-SQ-B'",
            ),
            (
                "task-7",
                "See task-1 api key='SUPPORT-QUOTED-PAIRSQ-A SUPPORT-QUOTED-PAIRSQ-B'",
            ),
            (
                "task-8",
                "See task-1 access_token=\"SUPPORT-UNCLOSED-A SUPPORT-UNCLOSED-B SUPPORT-UNCLOSED-TAIL",
            ),
        ],
        &[
            "SUPPORT-QUOTED-ACC-A",
            "SUPPORT-QUOTED-ACC-B",
            "SUPPORT-QUOTED-DOT-A",
            "SUPPORT-QUOTED-DOT-B",
            "SUPPORT-QUOTED-PAIR-A",
            "SUPPORT-QUOTED-PAIR-B",
            "SUPPORT-QUOTED-SQ-A",
            "SUPPORT-QUOTED-SQ-B",
            "SUPPORT-QUOTED-PAIRSQ-A",
            "SUPPORT-QUOTED-PAIRSQ-B",
            "SUPPORT-UNCLOSED-A",
            "SUPPORT-UNCLOSED-B",
            "SUPPORT-UNCLOSED-TAIL",
        ],
    );
}

#[test]
fn support_without_project_redacts_stderr() {
    // `doctor --support` with no resolvable project: stderr goes
    // through the redactor with $HOME collapsed, never raw.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let fake_home = std::env::temp_dir()
        .join(format!("hodei-boards-stderr-home-{nanos}-{unique}"));
    let empty = fake_home.join("empty");
    fs::create_dir_all(&empty).expect("create temp dir");
    let bogus_cwd = fake_home
        .join("token=SUPPORT-STDERR-MARKER")
        .join("missing")
        .to_string_lossy()
        .to_string();

    let output = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
        .args(["doctor", "--support"])
        .current_dir(&empty)
        .env("HOME", &fake_home)
        .env("BACKLOG_CWD", &bogus_cwd)
        .env_remove("HODEI_BOARDS_HOSTED_MODE")
        .env_remove("HODEI_BOARDS_WORKSPACE_FILE")
        .output()
        .expect("run hodei-boards");
    assert_eq!(output.status.code(), Some(1), "no project resolves");
    let text = stdout(&output);
    assert!(text.contains("project: unavailable"), "{text}");
    let err = stderr(&output);
    assert!(
        !err.contains("SUPPORT-STDERR-MARKER"),
        "support stderr leaked the planted marker:\n{err}"
    );
    assert!(
        !err.contains(&fake_home.to_string_lossy().to_string()),
        "support stderr leaked the raw HOME path:\n{err}"
    );
    assert!(
        err.contains("<redacted>") || err.contains('~'),
        "support stderr shows no redaction/collapse:\n{err}"
    );
    assert!(
        !text.contains("SUPPORT-STDERR-MARKER"),
        "support stdout leaked the planted marker:\n{text}"
    );

    let _ = fs::remove_dir_all(&fake_home);
}

#[test]
fn support_rejects_combination_with_fix() {
    let project = TempProject::new("support-conflict");
    let output = run_in(project.path(), &["doctor", "--support", "--fix", "--yes"]);
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("cannot be combined"),
        "{}",
        stderr(&output)
    );
    assert!(stdout(&output).is_empty(), "nothing is printed on refusal");
}
