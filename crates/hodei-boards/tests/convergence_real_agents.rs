//! HDB-109 [Boards][REV1-QA1] real-agent phase, separated from
//! the fast suite (`convergence_dist_qa2.rs`, default tier) and
//! from the full scheduled scenario
//! (`convergence_dist_qa1.rs`, opt-in tier).
//!
//! Tier map (HDB-109):
//!
//! - Fast (default `cargo test`): identity, reservation and
//!   cursor-adjacent journeys with no agent harness and no
//!   fifty-client matrix (`convergence_dist_qa2.rs`).
//! - Full (scheduled / coordination-change tier, opt-in):
//!   twenty worktrees and fifty simulated clients, base plus
//!   repeated fault passes with per-phase timing and p95 under
//!   failure (`convergence_dist_qa1.rs`, `#[ignore]`d).
//! - Real agents (this file, opt-in): two real harness sessions
//!   must reserve tasks, register verified evidence and recover
//!   the other session's work with identity and receipts
//!   contrasted against authoritative re-reads through the real
//!   binary. `#[ignore]`d so the default suite never claims
//!   this coverage silently.
//!
//! Harness contract:
//!
//! - Configure exactly one deterministic harness command with
//!   `HDB109_REAL_AGENT_CMD` (preferred) or the legacy
//!   `HDB98_REAL_AGENT_CMD`. It is a shell command run twice
//!   with `sh -c`, sequentially, with the session checkout as
//!   working directory.
//! - Per session the test exports: `HDB109_AGENT_SESSION`
//!   (`1` or `2`), `HDB109_AGENT_ACTOR`, `HDB109_AGENT_TASK`,
//!   `HDB109_AGENT_BINARY` (absolute path of the built binary),
//!   `HDB109_AGENT_RECEIPT` (absolute path the receipt JSON
//!   must be written to) and, for session 2,
//!   `HDB109_AGENT_RECOVER_TASK` plus
//!   `HDB109_AGENT_RECOVER_RECEIPT` (session 1 receipt path).
//! - Session 1 (actor `hdb109-agent-a`, task `TASK-1`) and
//!   session 2 (actor `hdb109-agent-b`, task `TASK-2`) must
//!   each: claim their task with the binary as their actor,
//!   register verified evidence (`task evidence add <task>
//!   --criterion 1 --producer <actor> --run <real command>`),
//!   and write a receipt JSON with `session`, `actor`,
//!   `taskId`, `generation`, `holderSubject`,
//!   `evidenceRecordId` and `criterionHash`. Session 2 must
//!   additionally recover session 1's work: list the evidence
//!   of `HDB109_AGENT_RECOVER_TASK` and include
//!   `recoveredEvidenceRecordId` in its receipt.
//! - Optional bound: `HDB109_AGENT_TIMEOUT_SECS` (default
//!   300, clamped to 1..=3600) per session; on timeout the
//!   child is killed and reaped and the phase fails.
//!
//! Outcomes are distinguishable by design:
//!
//! - No harness configured: the test fails with
//!   `HDB109_REAL_AGENTS=NOT_RUN` and its reason. A scheduled
//!   CI job running this tier sees a red, legible NOT_RUN,
//!   never a silent green.
//! - Harness configured but a session times out, exits
//!   non-zero, or produces a missing/mismatched receipt: the
//!   test fails with `HDB109_REAL_AGENTS=FAIL`. In
//!   particular, marker files alone (`hdb98-agent-marker` or
//!   any other) never accredit the journey: only receipts
//!   contrasted against `task explain` and `task evidence
//!   list` re-reads (holder identity and generation,
//!   verified evidence record identity and producer, rival
//!   contention on both tasks, session 2 recovery of session
//!   1's record) do.
//! - Both sessions contrasted: `HDB109_REAL_AGENTS=PASS`.
//!
//! A deterministic reference harness implementing this
//! contract with the real binary ships next to this file as
//! `hdb109_agent_harness.sh`; production harnesses may point
//! the same env vars at a real agent runner. Example runs:
//!
//! ```text
//! cargo test --offline -p hodei-boards --test convergence_real_agents -- --ignored --nocapture
//! HDB109_REAL_AGENT_CMD='sh /abs/path/hdb109_agent_harness.sh' cargo test --offline -p hodei-boards --test convergence_real_agents -- --ignored --nocapture
//! ```
//!
//! All temporaries live under one guarded directory removed
//! on drop; every harness child is waited for or killed and
//! reaped, so no ephemeral process outlives the test.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

const ACTOR_A: &str = "hdb109-agent-a";
const ACTOR_B: &str = "hdb109-agent-b";
const TASK_A: &str = "TASK-1";
const TASK_B: &str = "TASK-2";

/// Temporary scenario directory, removed on drop even on panic.
struct TempGuard {
    path: PathBuf,
}

impl TempGuard {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |delta| delta.as_nanos());
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "hodei-boards-hdb109-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("scenario dir");
        Self { path }
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn binary() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_hodei-boards"));
    for var in [
        "BACKLOG_CWD",
        "HODEI_BOARDS_ASSOCIATION_FILE",
        "HODEI_BOARDS_WORKSPACE_FILE",
        "HODEI_BOARDS_CACHE_DIR",
        "HODEI_BOARDS_NO_CACHE",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
    ] {
        command.env_remove(var);
    }
    command
}

fn run(cwd: &Path, args: &[&str]) -> Output {
    binary()
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run hodei-boards binary")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn combined(output: &Output) -> String {
    format!("{}{}", stdout(output), stderr(output))
}

fn parse_json(output: &Output) -> Value {
    let text = stdout(output);
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {text}\n{}", stderr(output)))
}

fn git_command(cwd: &Path, args: &[&str]) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args);
    command
}

fn git(cwd: &Path, args: &[&str]) {
    let output = git_command(cwd, args).output().expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Creates one Git project carrying `TASK-1` and `TASK-2`, each
/// with a single acceptance criterion so a real agent session
/// can register verified evidence against criterion 1.
fn make_project(root: &Path) {
    fs::create_dir_all(root.join("backlog/tasks")).expect("tasks dir");
    fs::create_dir_all(root.join("backlog/drafts")).expect("drafts dir");
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"HDB109 Real Agents\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nfilesystem_only: false\nauto_commit: false\nremote_operations: false\ncheck_active_branches: false\n",
    )
    .expect("config");
    for (number, task_id) in [(1, TASK_A), (2, TASK_B)] {
        fs::write(
            root.join(format!("backlog/tasks/task-{number} - Title {task_id}.md")),
            format!(
                "---\nid: {task_id}\ntitle: Title {task_id}\nstatus: To Do\nassignee:\n  - {ACTOR_A}\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody.\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Criterion one for {task_id} is verified by a real agent session\n<!-- AC:END -->\n"
            ),
        )
        .expect("task file");
    }
    git(root, &["init", "-q", "-b", "main"]);
    git(root, &["config", "user.email", "t@example.invalid"]);
    git(root, &["config", "user.name", "Tester"]);
    git(root, &["add", "-A"]);
    git(root, &["commit", "-q", "--no-verify", "-m", "chore: seed"]);
}

/// The configured harness command, if any. The HDB-109 name
/// wins; the HDB-98 name stays accepted for existing CI
/// wiring. Empty values count as not configured.
fn harness_command() -> Option<String> {
    for var in ["HDB109_REAL_AGENT_CMD", "HDB98_REAL_AGENT_CMD"] {
        if let Ok(value) = std::env::var(var) {
            if !value.trim().is_empty() {
                return Some(value);
            }
        }
    }
    None
}

/// Per-session timeout in seconds (`HDB109_AGENT_TIMEOUT_SECS`,
/// default 300, clamped to 1..=3600; unparsable values fall
/// back to the default instead of panicking on user input).
fn session_timeout() -> Duration {
    let seconds = std::env::var("HDB109_AGENT_TIMEOUT_SECS")
        .ok()
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .unwrap_or(300)
        .clamp(1, 3600);
    Duration::from_secs(seconds)
}

/// Receipt a harness session must leave behind. Extra fields
/// are ignored; the fields below are contrasted verbatim
/// against authoritative binary re-reads.
struct AgentReceipt {
    session: u64,
    actor: String,
    task_id: String,
    generation: u64,
    holder_subject: String,
    evidence_record_id: String,
    criterion_hash: String,
    recovered_evidence_record_id: Option<String>,
}

fn receipt_string(value: &Value, field: &str, session: u64) -> Result<String, String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            format!(
                "session {session}: receipt field `{field}` is missing or not a non-empty string"
            )
        })
}

fn receipt_u64(value: &Value, field: &str, session: u64) -> Result<u64, String> {
    value.get(field).and_then(Value::as_u64).ok_or_else(|| {
        format!("session {session}: receipt field `{field}` is missing or not an unsigned integer")
    })
}

fn read_receipt(path: &Path, session: u64) -> Result<AgentReceipt, String> {
    let text = fs::read_to_string(path).map_err(|error| {
        format!(
            "session {session}: receipt not readable at {}: {error} \
             (a harness that only creates marker files does not accredit this phase)",
            path.display()
        )
    })?;
    let value: Value = serde_json::from_str(&text)
        .map_err(|error| format!("session {session}: receipt is not JSON: {error}"))?;
    let recovered = match value.get("recoveredEvidenceRecordId") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) if !text.trim().is_empty() => Some(text.clone()),
        Some(_) => {
            return Err(format!(
                "session {session}: receipt field `recoveredEvidenceRecordId` is not a non-empty string"
            ));
        }
    };
    Ok(AgentReceipt {
        session: receipt_u64(&value, "session", session)?,
        actor: receipt_string(&value, "actor", session)?,
        task_id: receipt_string(&value, "taskId", session)?,
        generation: receipt_u64(&value, "generation", session)?,
        holder_subject: receipt_string(&value, "holderSubject", session)?,
        evidence_record_id: receipt_string(&value, "evidenceRecordId", session)?,
        criterion_hash: receipt_string(&value, "criterionHash", session)?,
        recovered_evidence_record_id: recovered,
    })
}

fn tail_text(path: &Path, max_chars: usize) -> String {
    fs::read_to_string(path).map_or_else(
        |_| String::new(),
        |text| {
            let chars: Vec<char> = text.chars().collect();
            if chars.len() > max_chars {
                chars[chars.len() - max_chars..].iter().collect()
            } else {
                text
            }
        },
    )
}

/// Runs one harness session in the shared checkout and
/// returns its wall-clock duration. The child inherits the
/// test environment plus the `HDB109_AGENT_*` contract
/// variables; its output goes to per-session log files whose
/// tail is quoted on failure. The child is always waited
/// for, or killed and reaped on timeout/error.
fn run_agent_session(
    guard: &TempGuard,
    repo: &Path,
    command_line: &str,
    session: u64,
    actor: &str,
    task_id: &str,
    receipt_path: &Path,
    recover_receipt: Option<&Path>,
) -> Result<Duration, String> {
    let logs = guard.path.join("logs");
    fs::create_dir_all(&logs).expect("logs dir");
    let stdout_file =
        fs::File::create(logs.join(format!("session-{session}.out"))).expect("session stdout log");
    let stderr_file =
        fs::File::create(logs.join(format!("session-{session}.err"))).expect("session stderr log");
    let binary_path = PathBuf::from(env!("CARGO_BIN_EXE_hodei-boards"));
    let mut command = Command::new("sh");
    command
        .args(["-c", command_line])
        .current_dir(repo)
        .stdin(Stdio::null())
        .stdout(Stdio::from(stdout_file))
        .stderr(Stdio::from(stderr_file))
        .env("HDB109_AGENT_SESSION", session.to_string())
        .env("HDB109_AGENT_ACTOR", actor)
        .env("HDB109_AGENT_TASK", task_id)
        .env("HDB109_AGENT_BINARY", &binary_path)
        .env("HDB109_AGENT_RECEIPT", receipt_path);
    if let Some(recover) = recover_receipt {
        command
            .env("HDB109_AGENT_RECOVER_TASK", TASK_A)
            .env("HDB109_AGENT_RECOVER_RECEIPT", recover);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("session {session}: cannot spawn harness: {error}"))?;
    let started = Instant::now();
    let deadline = started + session_timeout();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let elapsed = started.elapsed();
                if status.success() {
                    return Ok(elapsed);
                }
                return Err(format!(
                    "session {session}: harness exited with {status}; \
                     stdout tail: {}; stderr tail: {}",
                    tail_text(&logs.join(format!("session-{session}.out")), 1000),
                    tail_text(&logs.join(format!("session-{session}.err")), 1000)
                ));
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "session {session}: harness exceeded its timeout; \
                         stderr tail: {}",
                        tail_text(&logs.join(format!("session-{session}.err")), 1000)
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("session {session}: cannot poll harness: {error}"));
            }
        }
    }
}

fn explain(repo: &Path, task_id: &str, actor: &str) -> Value {
    let output = run(
        repo,
        &["task", "explain", task_id, "--actor", actor, "--json"],
    );
    assert!(
        output.status.success(),
        "explain {task_id} as {actor} failed: {}",
        combined(&output)
    );
    parse_json(&output)
}

fn evidence_list(repo: &Path, task_id: &str) -> Value {
    let output = run(repo, &["task", "evidence", "list", task_id, "--json"]);
    assert!(
        output.status.success(),
        "evidence list {task_id} failed: {}",
        combined(&output)
    );
    parse_json(&output)
}

/// Contrasts one session receipt against authoritative
/// re-reads: reservation identity and generation through
/// `explain`, verified evidence identity, hash and producer
/// through `evidence list`.
fn contrast_session(repo: &Path, receipt: &AgentReceipt) {
    let tag = format!("session {} task {}", receipt.session, receipt.task_id);
    assert_eq!(
        receipt.actor, receipt.holder_subject,
        "{tag}: receipt actor and holderSubject diverge"
    );
    let report = explain(repo, &receipt.task_id, &receipt.actor);
    assert_eq!(
        report["claimState"],
        serde_json::json!("held-by-you"),
        "{tag}: explain must show the session holding its task: {report}"
    );
    assert_eq!(
        report["claimHolderSubject"].as_str(),
        Some(receipt.holder_subject.as_str()),
        "{tag}: holder identity mismatch: {report}"
    );
    assert_eq!(
        report["claimGeneration"].as_u64(),
        Some(receipt.generation),
        "{tag}: generation mismatch: {report}"
    );

    let list = evidence_list(repo, &receipt.task_id);
    let criteria = list["criteria"]
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: evidence list has no criteria: {list}"));
    let fulfilled = criteria
        .iter()
        .find(|criterion| criterion["fulfilledByVerifiedSupport"] == serde_json::json!(true))
        .unwrap_or_else(|| panic!("{tag}: no criterion is fulfilled by verified support: {list}"));
    let supports = fulfilled["supports"]
        .as_array()
        .unwrap_or_else(|| panic!("{tag}: fulfilled criterion has no supports: {list}"));
    let matched = supports.iter().find(|support| {
        support["derivedState"] == serde_json::json!("verified")
            && support["record"]["id"].as_str() == Some(receipt.evidence_record_id.as_str())
    });
    let matched = matched.unwrap_or_else(|| {
        panic!(
            "{tag}: receipt evidence record {} is not verified support in the authoritative list: {list}",
            receipt.evidence_record_id
        )
    });
    assert_eq!(
        matched["record"]["criterionHash"].as_str(),
        Some(receipt.criterion_hash.as_str()),
        "{tag}: criterion hash mismatch: {matched}"
    );
    assert_eq!(
        matched["record"]["producer"].as_str(),
        Some(receipt.actor.as_str()),
        "{tag}: evidence producer is not the session actor: {matched}"
    );
}

/// A rival claim on a held task must fail with typed
/// contention text, from the same checkout.
fn assert_rival_contends(repo: &Path, task_id: &str, rival_actor: &str) {
    let output = run(
        repo,
        &[
            "task",
            "claim",
            task_id,
            "--actor",
            rival_actor,
            "--ttl",
            "3600",
            "--json",
        ],
    );
    assert!(
        !output.status.success(),
        "rival {rival_actor} must not claim held {task_id}: {}",
        combined(&output)
    );
    assert!(
        combined(&output).contains("held by another actor"),
        "rival claim on {task_id} must report contention: {}",
        combined(&output)
    );
}

#[test]
#[ignore = "HDB-109 real-agent tier: opt-in; run with --ignored and HDB109_REAL_AGENT_CMD set (see file header). Without a harness it fails legibly as NOT_RUN instead of passing silently."]
fn real_agent_sessions_reserve_record_and_recover() {
    let Some(command_line) = harness_command() else {
        let reason = "no deterministic real-agent harness configured \
                      (set HDB109_REAL_AGENT_CMD; see file header)";
        eprintln!("HDB109_REAL_AGENTS=NOT_RUN reason={reason}");
        panic!("HDB109_REAL_AGENTS=NOT_RUN reason={reason}");
    };
    let guard = TempGuard::new("real-agents");
    let repo = guard.path.join("repo");
    make_project(&repo);
    let receipts_dir = guard.path.join("receipts");
    fs::create_dir_all(&receipts_dir).expect("receipts dir");
    let receipt_1_path = receipts_dir.join("session-1.json");
    let receipt_2_path = receipts_dir.join("session-2.json");

    let wall_1 = run_agent_session(
        &guard,
        &repo,
        &command_line,
        1,
        ACTOR_A,
        TASK_A,
        &receipt_1_path,
        None,
    )
    .unwrap_or_else(|error| panic!("HDB109_REAL_AGENTS=FAIL {error}"));
    println!(
        "HDB109_REAL_AGENT_METRIC session=1 actor={ACTOR_A} task={TASK_A} harness_wall_ms={}",
        wall_1.as_millis()
    );

    let wall_2 = run_agent_session(
        &guard,
        &repo,
        &command_line,
        2,
        ACTOR_B,
        TASK_B,
        &receipt_2_path,
        Some(&receipt_1_path),
    )
    .unwrap_or_else(|error| panic!("HDB109_REAL_AGENTS=FAIL {error}"));
    println!(
        "HDB109_REAL_AGENT_METRIC session=2 actor={ACTOR_B} task={TASK_B} harness_wall_ms={}",
        wall_2.as_millis()
    );

    let receipt_1 = read_receipt(&receipt_1_path, 1)
        .unwrap_or_else(|error| panic!("HDB109_REAL_AGENTS=FAIL {error}"));
    let receipt_2 = read_receipt(&receipt_2_path, 2)
        .unwrap_or_else(|error| panic!("HDB109_REAL_AGENTS=FAIL {error}"));

    // Receipt identities must name the contracted sessions.
    assert_eq!(receipt_1.session, 1, "receipt 1 must name session 1");
    assert_eq!(receipt_1.actor, ACTOR_A, "receipt 1 actor");
    assert_eq!(receipt_1.task_id, TASK_A, "receipt 1 task");
    assert_eq!(receipt_2.session, 2, "receipt 2 must name session 2");
    assert_eq!(receipt_2.actor, ACTOR_B, "receipt 2 actor");
    assert_eq!(receipt_2.task_id, TASK_B, "receipt 2 task");

    // Both reservations and both verified evidences are
    // recovered by authoritative re-reads in this checkout.
    contrast_session(&repo, &receipt_1);
    contrast_session(&repo, &receipt_2);

    // Session 2 recovered session 1's registered work.
    assert_eq!(
        receipt_2.recovered_evidence_record_id.as_deref(),
        Some(receipt_1.evidence_record_id.as_str()),
        "session 2 must recover session 1 evidence record {} in its receipt",
        receipt_1.evidence_record_id
    );

    // Identity fencing: neither session holds the other's task.
    assert_rival_contends(&repo, TASK_A, ACTOR_B);
    assert_rival_contends(&repo, TASK_B, ACTOR_A);

    println!(
        "HDB109_REAL_AGENTS=PASS sessions=2 task_a={TASK_A} holder_a={} evidence_a={} task_b={TASK_B} holder_b={} evidence_b={}",
        receipt_1.holder_subject,
        receipt_1.evidence_record_id,
        receipt_2.holder_subject,
        receipt_2.evidence_record_id
    );
}
