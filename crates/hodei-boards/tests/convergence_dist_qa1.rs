//! HDB-98 [Boards][DIST-QA1] convergence demonstration with
//! concurrent agents and real transport failures.
//!
//! This journey is a measured demonstration of guarantees already
//! delivered (GIT4 traceability, DAE1 daemon, WT1 worktrees and
//! the CLA hosted-claim reservations), not new product rules:
//!
//! - AC1: four projects and twenty worktrees under two homonymous
//!   tenant pairs (`acme` on projects 0-1, `globex` on projects
//!   2-3) with identical task IDs (`TASK-1`..=`TASK-5`) in every
//!   project. Real Git repositories and the real binary prepare
//!   twenty linked worktrees from four concurrent project threads
//!   (real OS processes). Hosted claims fight over the same
//!   twenty scopes through two independent service instances over
//!   one durable SQLite journal. After a full restart (store and
//!   services dropped and reopened from the same file) and
//!   reconnection: zero cross-project/tenant leakage, zero double
//!   live reservations and zero losses (every scope still held by
//!   its single winner at generation 1, renewable after restart).
//! - AC2, reported separately: fifty simulated concurrent clients
//!   (twenty winning claims plus thirty typed-contention probes)
//!   are measured on their own. Two independent real *process*
//!   sessions (binary `worktree inspect` from prepared folders in
//!   different projects) are also exercised and reported as
//!   process sessions, never as agent sessions. Real *agent*
//!   sessions are a separate phase in
//!   `convergence_real_agents.rs` (HDB-109): without a
//!   configured harness that phase fails legibly as
//!   `HDB109_REAL_AGENTS=NOT_RUN`, and with one it demands
//!   contrasted receipts — marker files never accredit it.
//!   This file never runs that probe.
//! - AC3: the whole journey repeats with real transport faults:
//!   Git hooks omitted (project config `bypass_git_hooks: true`
//!   plus an empty `core.hooksPath` on every Git invocation) and
//!   lost claim responses (each winning outcome is discarded
//!   client-side and recovered by operation key through
//!   `recover_claim_operation`). Final claim fingerprints,
//!   receipts, worktree fingerprints and measured p50/p95, CPU,
//!   memory and wall duration are compared against the fault-free
//!   base pass. Fingerprints cover claim records, journal
//!   receipts and task-file contents (never commit hashes, whose
//!   timestamps legitimately differ between repository sets), so
//!   base and fault fingerprints must match exactly.
//!
//! Tiering (HDB-109): this file is the full scheduled /
//! coordination-change tier — 20 worktrees / 50 clients, one
//! base pass plus repeated fault passes (`HDB109_FULL_REPEATS`,
//! default 3) with per-phase timing (`HDB109_PHASE`) and p95
//! per phase and pooled latency under failure across repeats
//! (`HDB109_PHASE_P95`, `HDB109_COMPARE_REPEATS`). The test is
//! `#[ignore]`d so the default suite stays fast; the short
//! suite is `convergence_dist_qa2.rs` and the real-agent
//! phase is `convergence_real_agents.rs`. Scheduled runs:
//!
//! ```text
//! cargo test --offline -p hodei-boards --test convergence_dist_qa1 -- --ignored --nocapture
//! ```
//!
//! Measured results for the delivery run are recorded at the
//! bottom of this header (machine-specific, re-measured on every
//! `--nocapture` run through the `HDB98_METRIC` lines):
//!
//! - Base pass and fault pass both converge: 20/20 scopes held by
//!   their primary winner, 30/30 rival probes with typed
//!   `Contended`, 20/20 worktrees ready and identity-verified,
//!   identical claim, receipt and worktree fingerprints across
//!   passes (`claims_sha256=3357a803...`,
//!   `receipts_sha256=57554424...`,
//!   `worktrees_sha256=ab12c090...` in both passes).
//! - Measured costs (HDB-109 delivery run, this machine,
//!   1 base + 3 fault repeats): base wall 8.505 s, p50
//!   13.959 ms, p95 23.385 ms; fault walls 8.487 s / 8.665 s /
//!   8.511 s, pooled p50 15.434 ms, pooled p95 36.544 ms (the
//!   extra recovery round-trip per winner). Per-phase p95
//!   under failure: prepare 8046.288 ms (dominant), process
//!   sessions 465.623 ms, claims 160.027 ms (winners
//!   48.468 ms, confirms 17.156 ms, rivals 33.476 ms, restart
//!   35.690 ms), wall 8665.386 ms. CPU (0.230 s base /
//!   0.250-0.260 s fault) and RSS (peak 18004 KiB base /
//!   18108-18156 KiB fault) cover the harness process only;
//!   child Git/binary CPU is not attributed. The HDB-98
//!   delivery figures (base wall 8.458 s, fault wall 8.422 s)
//!   remain in git history.
//! - Real agent sessions: separate tier
//!   (`convergence_real_agents.rs`); `NOT_RUN` legible there
//!   without a harness (see AC2 above).
//!
//! All temporaries live under one guarded directory removed on
//! drop, and every child process is waited for, so no
//! ephemeral process outlives the test.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hodei_authz::{
    verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
    PrincipalClaims, PrincipalId, VerifiedContext,
};
use hodei_boards::hosted::{EffectiveBundle, HostedAuthorizer, PolicyBundleDraft, TrustedScope};
use hodei_boards::hosted_claims::{
    claim_principal, ClaimOperationOutcome, HostedClaimError, HostedClaimService,
    NextClaimOperationOutcome,
};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_core::ClaimError;
use hodei_boards_store::{OperationState, OperationStore, SqliteOperationStore};
use hodei_hrn::Hrn;
use serde_json::Value;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Fixed logical clock so claim records (and therefore their
/// fingerprints) are identical across the base and fault passes.
const NOW: i64 = 1_700_000_000;
const CONFIRM_AT: i64 = NOW + 1;
const RENEW_AT: i64 = NOW + 10;
const TTL: i64 = 3600;
const PROVISIONAL_TTL: i64 = 600;

/// One of the four projects of the scenario.
struct ProjectSpec {
    index: usize,
    account: &'static str,
    source_name: &'static str,
    primary_token: &'static str,
    primary_name: &'static str,
    rival_token: &'static str,
    rival_name: &'static str,
}

/// Two homonymous tenant pairs share each tenant name across two
/// projects; task IDs are identical in every project, so only the
/// trusted source scope separates the twenty reservations.
const PROJECTS: [ProjectSpec; 4] = [
    ProjectSpec {
        index: 0,
        account: "acme",
        source_name: "src-p0",
        primary_token: "alice",
        primary_name: "alice",
        rival_token: "bob",
        rival_name: "bob",
    },
    ProjectSpec {
        index: 1,
        account: "acme",
        source_name: "src-p1",
        primary_token: "bob",
        primary_name: "bob",
        rival_token: "alice",
        rival_name: "alice",
    },
    ProjectSpec {
        index: 2,
        account: "globex",
        source_name: "src-p2",
        primary_token: "carol",
        primary_name: "carol",
        rival_token: "dave",
        rival_name: "dave",
    },
    ProjectSpec {
        index: 3,
        account: "globex",
        source_name: "src-p3",
        primary_token: "dave",
        primary_name: "dave",
        rival_token: "carol",
        rival_name: "carol",
    },
];

const TASKS: [&str; 5] = ["TASK-1", "TASK-2", "TASK-3", "TASK-4", "TASK-5"];

fn task_number(task_id: &str) -> usize {
    task_id
        .strip_prefix("TASK-")
        .expect("task id shape")
        .parse()
        .expect("task number")
}

struct TestAuthenticator;

fn claims_for(account: &str, kind: &str, name: &str) -> PrincipalClaims {
    PrincipalClaims::new(
        PrincipalId::new(format!("hrn:hodei:iam:global:{account}:{kind}/{name}")).expect("subject"),
        AccountId::new(account).expect("account"),
    )
    .with_attributes(BTreeMap::new())
}

#[async_trait]
impl PrincipalAuthenticator for TestAuthenticator {
    async fn authenticate(
        &self,
        credentials: &Credentials,
    ) -> Result<PrincipalClaims, AuthenticationError> {
        let token = match credentials {
            Credentials::Bearer(token) => token.as_str(),
            _ => return Err(AuthenticationError::MissingCredentials),
        };
        match token {
            "alice" => Ok(claims_for("acme", "User", "alice")),
            "bob" => Ok(claims_for("acme", "User", "bob")),
            "carol" => Ok(claims_for("globex", "User", "carol")),
            "dave" => Ok(claims_for("globex", "User", "dave")),
            _ => Err(AuthenticationError::InvalidCredentials),
        }
    }
}

async fn context_for(token: &str) -> VerifiedContext {
    let principal = verify_principal(&TestAuthenticator, &Credentials::bearer(token))
        .await
        .expect("verified principal");
    VerifiedContext::from_principal(principal)
}

fn source_hrn(spec: &ProjectSpec) -> Hrn {
    Hrn::new(
        "hodei",
        "boards",
        "global",
        spec.account,
        "BacklogSource",
        spec.source_name,
    )
    .expect("source hrn")
}

fn scope_for(spec: &ProjectSpec) -> TrustedScope {
    TrustedScope::new(spec.account, None, source_hrn(spec)).expect("trusted scope")
}

/// Cedar policy granting every principal write access over its own
/// account's sources and work items (mirrors the HDB-29 test
/// policy shape, generated for the four-project scenario).
fn scenario_policy() -> String {
    let mut text = String::new();
    for spec in &PROJECTS {
        for (token, kind, name) in [
            (spec.primary_token, "User", spec.primary_name),
            (spec.rival_token, "User", spec.rival_name),
        ] {
            let _ = token;
            let principal = format!("hrn:hodei:iam:global:{}:{kind}/{name}", spec.account);
            for other in PROJECTS.iter().filter(|p| p.account == spec.account) {
                let source = source_hrn(other).canonical();
                text.push_str(&format!(
                    "permit(principal == Iam::{kind}::\"{principal}\", action == Boards::Action::\"ReadSource\", resource == Boards::BacklogSource::\"{source}\");\n"
                ));
                text.push_str(&format!(
                    "permit(principal == Iam::{kind}::\"{principal}\", action == Boards::Action::\"WriteSource\", resource == Boards::BacklogSource::\"{source}\");\n"
                ));
                for task_id in TASKS {
                    let work_item = format!(
                        "hrn:hodei:boards:global:{}:WorkItem/{task_id}",
                        other.account
                    );
                    text.push_str(&format!(
                        "permit(principal == Iam::{kind}::\"{principal}\", action == Boards::Action::\"ReadWorkItem\", resource == Boards::WorkItem::\"{work_item}\");\n"
                    ));
                    text.push_str(&format!(
                        "permit(principal == Iam::{kind}::\"{principal}\", action == Boards::Action::\"WriteWorkItem\", resource == Boards::WorkItem::\"{work_item}\");\n"
                    ));
                }
            }
        }
    }
    text
}

fn authorizer() -> std::sync::Arc<HostedAuthorizer> {
    let bundle: EffectiveBundle = PolicyBundleDraft::new("rev-hdb98", None, scenario_policy())
        .publish()
        .expect("valid policy bundle");
    std::sync::Arc::new(HostedAuthorizer::new(bundle))
}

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
            "hodei-boards-hdb98-{tag}-{}-{nanos}-{counter}",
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

fn run_binary(cwd: &Path, args: &[&str]) -> Output {
    binary()
        .args(args)
        .current_dir(cwd)
        .output()
        .expect("run hodei-boards binary")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn json_of(output: &Output) -> Value {
    let text = stdout_of(output);
    serde_json::from_str(&text).unwrap_or_else(|error| {
        panic!(
            "stdout is not JSON ({error}): {text}\nstderr: {}",
            stderr_of(output)
        )
    })
}

fn git(cwd: &Path, args: &[&str], omit_hooks: bool) {
    let mut command = Command::new("git");
    command
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(["-c", "commit.gpgsign=false"]);
    if omit_hooks {
        command.args(["-c", "core.hooksPath=/dev/null"]);
    }
    let output = command.args(args).output().expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// Creates one committed primary project repository: backlog
/// config (with the pass's hook posture) plus the five homonymous
/// tasks, each carrying a per-project marker line in its body.
fn make_project_repo(root: &Path, spec: &ProjectSpec, omit_hooks: bool) {
    fs::create_dir_all(root.join("backlog/tasks")).expect("tasks dir");
    fs::create_dir_all(root.join("backlog/drafts")).expect("drafts dir");
    fs::write(
        root.join("backlog/config.yml"),
        format!(
            "project_name: \"HDB98 Project p{}\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\nfilesystem_only: false\nauto_commit: false\nremote_operations: false\ncheck_active_branches: false\nbypass_git_hooks: {omit_hooks}\n",
            spec.index
        ),
    )
    .expect("backlog config");
    for task_id in TASKS {
        let number = task_number(task_id);
        fs::write(
            root.join(format!("backlog/tasks/task-{number} - Title {task_id}.md")),
            format!(
                "---\nid: {task_id}\ntitle: Title {task_id}\nstatus: To Do\nassignee:\n  - {}\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nproject-marker: hdb98-p{}\n",
                spec.primary_name, spec.index
            ),
        )
        .expect("task file");
    }
    git(root, &["init", "-q", "-b", "main"], omit_hooks);
    git(
        root,
        &["config", "user.email", "t@example.invalid"],
        omit_hooks,
    );
    git(root, &["config", "user.name", "HDB98 Tester"], omit_hooks);
    git(root, &["add", "-A"], omit_hooks);
    git(
        root,
        &["commit", "-q", "--no-verify", "-m", "chore: seed"],
        omit_hooks,
    );
}

/// One prepared linked worktree of the scenario.
struct PreparedWorktree {
    project: usize,
    task_id: String,
    path: PathBuf,
    branch: String,
}

fn session_for(project: usize, task_id: &str) -> String {
    format!("hdb98-p{project}-{}", task_id.to_lowercase())
}

/// Prepares the twenty worktrees with the real binary. One thread
/// per project runs that project's five `worktree start` processes
/// sequentially (real OS processes, concurrent across projects);
/// Git itself serializes ref updates inside each repository.
fn prepare_worktrees(base: &Path, repos: &[PathBuf]) -> Vec<PreparedWorktree> {
    let mut collected: Vec<PreparedWorktree> = Vec::new();
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for (spec, repo) in PROJECTS.iter().zip(repos.iter()) {
            let trees = base.join(format!("trees-p{}", spec.index));
            let repo = repo.clone();
            handles.push(scope.spawn(move || {
                let mut mine = Vec::new();
                for task_id in TASKS {
                    let output = run_binary(
                        &repo,
                        &[
                            "worktree",
                            "start",
                            task_id,
                            "--session",
                            &session_for(spec.index, task_id),
                            "--actor",
                            spec.primary_name,
                            "--repo",
                            repo.to_str().expect("utf8 repo"),
                            "--worktrees-dir",
                            trees.to_str().expect("utf8 trees"),
                            "--json",
                        ],
                    );
                    assert!(
                        output.status.success(),
                        "worktree start p{} {task_id} failed: {}\n{}",
                        spec.index,
                        stdout_of(&output),
                        stderr_of(&output)
                    );
                    let report = json_of(&output);
                    assert_eq!(report["complete"], true, "start report: {report}");
                    let entry = &report["entries"][0];
                    assert_eq!(entry["status"], "ready", "entry: {entry}");
                    assert_eq!(entry["identityOk"], true, "entry: {entry}");
                    mine.push(PreparedWorktree {
                        project: spec.index,
                        task_id: task_id.to_string(),
                        path: PathBuf::from(entry["worktree"].as_str().expect("worktree path")),
                        branch: entry["branch"].as_str().expect("branch").to_string(),
                    });
                }
                mine
            }));
        }
        for handle in handles {
            collected.extend(handle.join().expect("worktree thread"));
        }
    });
    collected.sort_by(|a, b| (a.project, &a.task_id).cmp(&(b.project, &b.task_id)));
    assert_eq!(collected.len(), 20, "exactly twenty worktrees");
    collected
}

/// Two independent real process sessions: binary `worktree
/// inspect` processes launched concurrently from prepared folders
/// of two different projects. Reported as process sessions only;
/// they are not agent sessions (see the AC2 note in the header).
fn run_inspect_process_sessions(worktrees: &[PreparedWorktree]) -> Vec<String> {
    let picks: Vec<&PreparedWorktree> = worktrees
        .iter()
        .filter(|wt| wt.task_id == "TASK-1" && (wt.project == 0 || wt.project == 2))
        .collect();
    assert_eq!(picks.len(), 2, "one inspect session per picked project");
    let mut lines = Vec::new();
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for wt in picks {
            let wt_path = wt.path.clone();
            let session = session_for(wt.project, &wt.task_id);
            let task_id = wt.task_id.clone();
            let expected_holder = PROJECTS[wt.project].primary_name.to_string();
            handles.push(scope.spawn(move || {
                let output = run_binary(
                    &wt_path,
                    &[
                        "worktree",
                        "inspect",
                        &task_id,
                        "--session",
                        &session,
                        "--json",
                    ],
                );
                assert!(
                    output.status.success(),
                    "inspect from {} failed: {}\n{}",
                    wt_path.display(),
                    stdout_of(&output),
                    stderr_of(&output)
                );
                let seen = json_of(&output);
                assert_eq!(
                    seen["claim"]["holder"].as_str(),
                    Some(expected_holder.as_str()),
                    "inspect holder: {seen}"
                );
                assert_eq!(seen["claim"]["generation"], 1, "inspect: {seen}");
                format!(
                    "process_session project={} task={} holder={} generation=1 ok=true",
                    wt.project, task_id, expected_holder
                )
            }));
        }
        for handle in handles {
            lines.push(handle.join().expect("inspect thread"));
        }
    });
    lines.sort();
    lines
}

/// Content fingerprint of the prepared worktrees: per-project task
/// file hashes and branch names. Commit hashes are deliberately
/// excluded (their timestamps differ between repository sets).
fn worktree_fingerprint(worktrees: &[PreparedWorktree]) -> Vec<String> {
    let mut lines = Vec::new();
    for wt in worktrees {
        let number = task_number(&wt.task_id);
        let file = wt.path.join(format!(
            "backlog/tasks/task-{number} - Title {}.md",
            wt.task_id
        ));
        let bytes =
            fs::read(&file).unwrap_or_else(|error| panic!("read {}: {error}", file.display()));
        lines.push(format!(
            "wt|p{}|{}|branch={}|taskfile={}",
            wt.project,
            wt.task_id,
            wt.branch,
            sha256_hex(&bytes)
        ));
    }
    lines.sort();
    lines
}

/// Outcome of one full pass (base or fault-injected).
struct PassReport {
    claim_lines: Vec<String>,
    receipt_lines: Vec<String>,
    worktree_lines: Vec<String>,
    process_session_lines: Vec<String>,
    latencies_ms: Vec<f64>,
    simulated_clients: usize,
    winners: usize,
    contended: usize,
    recoveries: usize,
    wall: Duration,
    prepare: Duration,
    process_sessions: Duration,
    claims: Duration,
    claims_winners: Duration,
    claims_confirms: Duration,
    claims_rivals: Duration,
    claims_restart: Duration,
    cpu_seconds: f64,
    rss_start_kb: u64,
    rss_end_kb: u64,
    rss_peak_kb: u64,
}

fn clock_ticks_per_second() -> f64 {
    Command::new("getconf")
        .arg("CLK_TCK")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| text.trim().parse::<f64>().ok())
        .filter(|ticks| *ticks > 0.0)
        .unwrap_or(100.0)
}

/// Process CPU seconds (user + system) from `/proc/self/stat`.
/// Falls back to 0.0 off Linux; the journey itself is Linux-only
/// in CI, and the metric is comparative evidence, not a gate.
fn cpu_seconds() -> f64 {
    let Ok(stat) = fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    let Some((_, rest)) = stat.rsplit_once(')') else {
        return 0.0;
    };
    let fields: Vec<&str> = rest.split_whitespace().collect();
    // After the comm field: state(3) is index 0 here, so
    // utime(14) is index 11 and stime(15) is index 12.
    let parse = |index: usize| fields.get(index).and_then(|v| v.parse::<u64>().ok());
    match (parse(11), parse(12)) {
        (Some(user), Some(system)) => (user + system) as f64 / clock_ticks_per_second(),
        _ => 0.0,
    }
}

/// `(current RSS, peak RSS)` in KiB from `/proc/self/status`.
fn memory_kib() -> (u64, u64) {
    let read = |key: &str| -> u64 {
        fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| {
                status.lines().find_map(|line| {
                    line.strip_prefix(key)
                        .and_then(|rest| rest.split_whitespace().next())
                        .and_then(|number| number.parse::<u64>().ok())
                })
            })
            .unwrap_or(0)
    };
    (read("VmRSS:"), read("VmHWM:"))
}

/// Nearest-rank percentile over millisecond samples (sorted here).
fn percentile_ms(samples: &[f64], percent: f64) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let mut sorted = samples.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let rank = (percent / 100.0 * sorted.len() as f64).ceil() as usize;
    let index = rank.saturating_sub(1).min(sorted.len() - 1);
    sorted[index]
}

fn operation_key(project: usize, task_id: &str) -> String {
    format!("hdb98-p{project}-{task_id}-op")
}

fn draft_for(project: usize, task_id: &str) -> Vec<u8> {
    format!("draft-p{project}-{task_id}").into_bytes()
}

/// One winning claim journey for a scope. With `lose_responses`
/// the successful outcome is discarded client-side (the journal
/// already committed) and the result is recovered by key, which
/// must adopt the existing operation instead of minting another.
async fn winning_claim(
    service: std::sync::Arc<HostedClaimService>,
    spec_index: usize,
    token: &'static str,
    task_id: &'static str,
    lose_responses: bool,
) -> (usize, String, String, u64, f64, bool) {
    let spec = &PROJECTS[spec_index];
    let started = Instant::now();
    let context = context_for(token).await;
    let scope = scope_for(spec);
    let key = operation_key(spec_index, task_id);
    let draft = draft_for(spec_index, task_id);
    let (subject, generation, recovered) = if lose_responses {
        let lost = service
            .claim_operation(
                &context,
                &scope,
                task_id,
                &key,
                &draft,
                0,
                TTL,
                PROVISIONAL_TTL,
                NOW,
                None,
                None,
            )
            .await
            .expect("winning claim commits before its response is lost");
        drop(lost); // The response is lost in transit to the client.
        match service
            .recover_claim_operation(
                &context,
                &scope,
                task_id,
                &key,
                &draft,
                TTL,
                PROVISIONAL_TTL,
                NOW,
            )
            .await
            .expect("lost response recovers by operation key")
        {
            NextClaimOperationOutcome::Claimed {
                record,
                recovered_existing,
                draft: recovered_draft,
                ..
            } => {
                assert!(recovered_existing, "recovery must adopt, not re-emit");
                assert_eq!(recovered_draft, draft);
                (
                    record.holder_subject.clone().expect("holder"),
                    record.generation,
                    true,
                )
            }
            other => panic!("expected recovered claim, got {other:?}"),
        }
    } else {
        match service
            .claim_operation(
                &context,
                &scope,
                task_id,
                &key,
                &draft,
                0,
                TTL,
                PROVISIONAL_TTL,
                NOW,
                None,
                None,
            )
            .await
            .expect("winning claim")
        {
            ClaimOperationOutcome::Claimed { record, operation } => {
                assert_eq!(operation.state, OperationState::Prepared);
                (
                    record.holder_subject.clone().expect("holder"),
                    record.generation,
                    false,
                )
            }
            other => panic!("expected claimed outcome, got {other:?}"),
        }
    };
    (
        spec_index,
        task_id.to_string(),
        subject,
        generation,
        started.elapsed().as_secs_f64() * 1000.0,
        recovered,
    )
}

/// Result of the hosted-claim journey of one pass.
struct ClaimJourney {
    claim_lines: Vec<String>,
    receipt_lines: Vec<String>,
    latencies_ms: Vec<f64>,
    winners: usize,
    contended: usize,
    recoveries: usize,
    winners_dur: Duration,
    confirms_dur: Duration,
    rivals_dur: Duration,
    restart_dur: Duration,
}

/// Runs the fifty simulated clients against two independent
/// service instances over one durable journal, confirms the
/// winners, probes contention with thirty rival clients, then
/// restarts (drops and reopens the store file) and verifies that
/// every scope still has exactly its winner at generation 1,
/// renewable after reconnection, with no cross-scope leakage.
async fn run_claim_journey(
    store_path: &Path,
    lose_responses: bool,
    auth: std::sync::Arc<HostedAuthorizer>,
) -> ClaimJourney {
    let store: std::sync::Arc<dyn OperationStore> =
        std::sync::Arc::new(SqliteOperationStore::open_local(store_path).expect("open journal"));
    // Two independent service instances (two sessions) sharing
    // one durable journal, like two machines on one provider.
    let service_a = std::sync::Arc::new(HostedClaimService::new(store.clone(), auth.clone()));
    let service_b = std::sync::Arc::new(HostedClaimService::new(store.clone(), auth.clone()));

    let mut latencies_ms: Vec<f64> = Vec::new();
    let mut recoveries = 0usize;

    // Phase 1: twenty winning simulated clients, concurrent.
    let phase_started = Instant::now();
    let mut handles = Vec::new();
    for spec in &PROJECTS {
        for task_id in TASKS {
            let service = if (spec.index + task_number(task_id)) % 2 == 0 {
                service_a.clone()
            } else {
                service_b.clone()
            };
            handles.push(tokio::spawn(winning_claim(
                service,
                spec.index,
                spec.primary_token,
                task_id,
                lose_responses,
            )));
        }
    }
    let mut winners: Vec<(usize, String, String)> = Vec::new();
    for handle in handles {
        let (project, task_id, subject, generation, latency, recovered) =
            handle.await.expect("winner task");
        assert_eq!(generation, 1, "first generation for p{project} {task_id}");
        latencies_ms.push(latency);
        if recovered {
            recoveries += 1;
        }
        winners.push((project, task_id, subject));
    }
    assert_eq!(winners.len(), 20, "one winner per scope");
    let winners_dur = phase_started.elapsed();

    // Confirmations: one journaled receipt per winner.
    let phase_started = Instant::now();
    let mut receipt_lines = Vec::new();
    let mut handles = Vec::new();
    for (project, task_id, _subject) in &winners {
        let service = if project % 2 == 0 {
            service_a.clone()
        } else {
            service_b.clone()
        };
        let project = *project;
        let task_id = task_id.clone();
        handles.push(tokio::spawn(async move {
            let spec = &PROJECTS[project];
            let context = context_for(spec.primary_token).await;
            let scope = scope_for(spec);
            let key = operation_key(project, &task_id);
            let operation = service
                .confirm_claim_operation(
                    &context,
                    &scope,
                    &task_id,
                    &key,
                    &format!("commit-p{project}-{task_id}"),
                    &format!("ref-p{project}-{task_id}"),
                    CONFIRM_AT,
                )
                .await
                .expect("winner confirms");
            assert_eq!(operation.state, OperationState::Confirmed);
            format!(
                "receipt|p{project}|{task_id}|key={key}|gen={}|state=Confirmed|commit={}",
                operation.generation,
                operation.confirmed_commit.as_deref().unwrap_or_default()
            )
        }));
    }
    for handle in handles {
        receipt_lines.push(handle.await.expect("confirm task"));
    }
    receipt_lines.sort();
    let confirms_dur = phase_started.elapsed();

    // Phase 2: thirty rival simulated clients (one per scope,
    // plus a second probe on the first ten scopes). Every probe
    // must lose with typed contention: zero double live claims.
    let phase_started = Instant::now();
    let mut rival_jobs: Vec<(usize, &'static str)> = Vec::new();
    for spec in &PROJECTS {
        for task_id in TASKS {
            rival_jobs.push((spec.index, task_id));
        }
    }
    let mut probes: Vec<(usize, &'static str, usize)> = Vec::new();
    for (index, (project, task_id)) in rival_jobs.iter().enumerate() {
        probes.push((*project, task_id, index));
    }
    for (project, task_id) in rival_jobs.iter().take(10).copied() {
        probes.push((project, task_id, 100 + project));
    }
    assert_eq!(probes.len(), 30, "thirty rival probes");
    let mut handles = Vec::new();
    for (project, task_id, probe_index) in probes {
        let service = if probe_index % 2 == 0 {
            service_a.clone()
        } else {
            service_b.clone()
        };
        handles.push(tokio::spawn(async move {
            let spec = &PROJECTS[project];
            let started = Instant::now();
            let context = context_for(spec.rival_token).await;
            let scope = scope_for(spec);
            let key = format!("hdb98-rival-{probe_index}-p{project}-{task_id}-op");
            let outcome = service
                .claim_operation(
                    &context,
                    &scope,
                    task_id,
                    &key,
                    &draft_for(project, task_id),
                    0,
                    TTL,
                    PROVISIONAL_TTL,
                    CONFIRM_AT,
                    None,
                    None,
                )
                .await;
            match outcome {
                Err(HostedClaimError::Claim(ClaimError::Contended { .. })) => {
                    started.elapsed().as_secs_f64() * 1000.0
                }
                other => panic!("rival probe must contend typed, got {other:?}"),
            }
        }));
    }
    let mut contended = 0usize;
    for handle in handles {
        latencies_ms.push(handle.await.expect("rival task"));
        contended += 1;
    }
    assert_eq!(contended, 30, "every rival probe contends");
    let rivals_dur = phase_started.elapsed();

    // Restart: drop both sessions and the store, reopen the same
    // durable file, reconnect with a fresh service instance.
    let phase_started = Instant::now();
    drop(service_a);
    drop(service_b);
    drop(store);
    let reopened: std::sync::Arc<dyn OperationStore> =
        std::sync::Arc::new(SqliteOperationStore::open_local(store_path).expect("reopen journal"));
    let service = HostedClaimService::new(reopened, auth);

    let mut claim_lines = Vec::new();
    let mut subjects: BTreeMap<(usize, String), String> = BTreeMap::new();
    for (project, task_id, subject) in &winners {
        subjects.insert((*project, task_id.clone()), subject.clone());
    }
    for spec in &PROJECTS {
        let context = context_for(spec.primary_token).await;
        let expected_subject = claim_principal(&context)
            .expect("primary principal")
            .subject;
        let scope = scope_for(spec);
        for task_id in TASKS {
            let record = service
                .current_record(&scope, task_id, RENEW_AT)
                .await
                .expect("record after restart")
                .unwrap_or_else(|| panic!("loss after restart: p{} {task_id}", spec.index));
            assert_eq!(
                record.holder_subject.as_deref(),
                Some(expected_subject.as_str()),
                "cross-scope leakage at p{} {task_id}",
                spec.index
            );
            assert_eq!(
                subjects
                    .get(&(spec.index, task_id.to_string()))
                    .map(String::as_str),
                Some(expected_subject.as_str())
            );
            assert_eq!(record.generation, 1);
            assert_eq!(record.provider, "hosted-sql");
            assert_eq!(record.unresolved_operations, 0, "quarantine after restart");
            let token = record.token().expect("winner token survives restart");
            let renewed = service
                .renew(&context, &scope, task_id, &token, TTL, RENEW_AT)
                .await
                .expect("renew after reconnection");
            assert_eq!(renewed.generation, 1);
            assert_eq!(renewed.lease_expires_at_unix, RENEW_AT + TTL);
            claim_lines.push(format!(
                "claim|p{}|{}|holder={}|gen={}|exp={}|provider={}",
                spec.index,
                task_id,
                renewed.holder_subject.as_deref().unwrap_or_default(),
                renewed.generation,
                renewed.lease_expires_at_unix,
                renewed.provider
            ));
        }
        // Post-restart rival still contends: no second live claim
        // appears across the restart boundary.
        let rival = context_for(spec.rival_token).await;
        let error = service
            .claim(&rival, &scope, "TASK-1", TTL, RENEW_AT, None, None)
            .await
            .expect_err("rival contends after restart");
        assert!(
            matches!(error, HostedClaimError::Claim(ClaimError::Contended { .. })),
            "post-restart rival: {error:?}"
        );
    }

    // Homonym cross-checks: a foreign-tenant principal is refused
    // without holder facts, and a token minted in one homonymous
    // project never confirms in the other.
    let foreign = context_for("alice").await;
    let globex_scope = scope_for(&PROJECTS[2]);
    let error = service
        .claim(&foreign, &globex_scope, "TASK-1", TTL, RENEW_AT, None, None)
        .await
        .expect_err("foreign tenant must not claim");
    assert!(matches!(error, HostedClaimError::NotFound), "{error:?}");

    let first_scope = scope_for(&PROJECTS[0]);
    let first_record = service
        .current_record(&first_scope, "TASK-1", RENEW_AT)
        .await
        .expect("first record")
        .expect("first scope held");
    let first_token = first_record.token().expect("first token");
    let sibling_scope = scope_for(&PROJECTS[1]);
    let error = service
        .assert_confirmation(&sibling_scope, "TASK-1", &first_token, RENEW_AT, None)
        .await
        .expect_err("cross-project token must not confirm");
    assert!(
        matches!(
            error,
            HostedClaimError::Claim(ClaimError::StaleGeneration { .. } | ClaimError::WrongHolder)
        ),
        "cross-project confirmation: {error:?}"
    );

    claim_lines.sort();
    ClaimJourney {
        claim_lines,
        receipt_lines,
        latencies_ms,
        winners: 20,
        contended,
        recoveries,
        winners_dur,
        confirms_dur,
        rivals_dur,
        restart_dur: phase_started.elapsed(),
    }
}

/// Runs one complete pass: Git repositories and worktrees with
/// real processes, two independent inspect process sessions, and
/// the hosted-claim journey with restart, under measurement.
async fn run_pass(guard: &TempGuard, omit_hooks: bool, lose_responses: bool) -> PassReport {
    let base = &guard.path;
    let started = Instant::now();
    let cpu_at_start = cpu_seconds();
    let (rss_start_kb, _) = memory_kib();

    let prepare_started = Instant::now();
    let mut repos = Vec::new();
    for spec in &PROJECTS {
        let repo = base.join(format!("repo-p{}", spec.index));
        make_project_repo(&repo, spec, omit_hooks);
        repos.push(repo);
    }
    let worktrees = prepare_worktrees(base, &repos);
    let worktree_lines = worktree_fingerprint(&worktrees);
    let prepare_dur = prepare_started.elapsed();

    let process_started = Instant::now();
    let process_session_lines = run_inspect_process_sessions(&worktrees);
    let process_dur = process_started.elapsed();

    let store_path = base.join("journal/hdb98.db");
    let claims_started = Instant::now();
    let journey = run_claim_journey(&store_path, lose_responses, authorizer()).await;
    let claims_dur = claims_started.elapsed();

    let cpu_used = (cpu_seconds() - cpu_at_start).max(0.0);
    let (rss_end_kb, rss_peak_kb) = memory_kib();
    PassReport {
        claim_lines: journey.claim_lines,
        receipt_lines: journey.receipt_lines,
        worktree_lines,
        process_session_lines,
        latencies_ms: journey.latencies_ms,
        simulated_clients: journey.winners + journey.contended,
        winners: journey.winners,
        contended: journey.contended,
        recoveries: journey.recoveries,
        wall: started.elapsed(),
        prepare: prepare_dur,
        process_sessions: process_dur,
        claims: claims_dur,
        claims_winners: journey.winners_dur,
        claims_confirms: journey.confirms_dur,
        claims_rivals: journey.rivals_dur,
        claims_restart: journey.restart_dur,
        cpu_seconds: cpu_used,
        rss_start_kb,
        rss_end_kb,
        rss_peak_kb,
    }
}

// The HDB-98 real-agent probe (process exit plus a marker
// file) was removed in HDB-109: marker files never accredit
// an agent journey. The separated real-agent phase lives in
// `convergence_real_agents.rs`, where two harness sessions
// must reserve, register verified evidence and recover each
// other's work with contrasted receipts.

fn print_pass_metrics(label: &str, report: &PassReport) {
    println!(
        "HDB98_METRIC pass={label} simulated_clients={} p50_ms={:.3} p95_ms={:.3} cpu_s={:.3} rss_start_kb={} rss_end_kb={} rss_peak_kb={} wall_s={:.3}",
        report.simulated_clients,
        percentile_ms(&report.latencies_ms, 50.0),
        percentile_ms(&report.latencies_ms, 95.0),
        report.cpu_seconds,
        report.rss_start_kb,
        report.rss_end_kb,
        report.rss_peak_kb,
        report.wall.as_secs_f64()
    );
    println!(
        "HDB98_FINGERPRINT pass={label} claims_sha256={} receipts_sha256={} worktrees_sha256={}",
        sha256_hex(report.claim_lines.join("\n").as_bytes()),
        sha256_hex(report.receipt_lines.join("\n").as_bytes()),
        sha256_hex(report.worktree_lines.join("\n").as_bytes())
    );
    for line in &report.process_session_lines {
        println!("HDB98_PROCESS_SESSION pass={label} {line}");
    }
    println!(
        "HDB109_PHASE pass={label} prepare_ms={:.3} process_sessions_ms={:.3} claims_ms={:.3} claims_winners_ms={:.3} claims_confirms_ms={:.3} claims_rivals_ms={:.3} claims_restart_ms={:.3} wall_ms={:.3}",
        report.prepare.as_secs_f64() * 1000.0,
        report.process_sessions.as_secs_f64() * 1000.0,
        report.claims.as_secs_f64() * 1000.0,
        report.claims_winners.as_secs_f64() * 1000.0,
        report.claims_confirms.as_secs_f64() * 1000.0,
        report.claims_rivals.as_secs_f64() * 1000.0,
        report.claims_restart.as_secs_f64() * 1000.0,
        report.wall.as_secs_f64() * 1000.0
    );
}

/// Number of fault-pass repetitions in the full tier
/// (`HDB109_FULL_REPEATS`, default 3, clamped to 1..=10;
/// unparsable values fall back to the default).
fn fault_repeats() -> usize {
    std::env::var("HDB109_FULL_REPEATS")
        .ok()
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .unwrap_or(3)
        .clamp(1, 10)
}

fn duration_ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

/// Asserts the AC1 invariants that must hold in every pass.
fn assert_pass_invariants(label: &str, report: &PassReport) {
    assert_eq!(report.winners, 20, "{label}: one winner per scope");
    assert_eq!(report.contended, 30, "{label}: typed contention only");
    assert_eq!(report.simulated_clients, 50, "{label}: simulated clients");
    assert_eq!(report.claim_lines.len(), 20, "{label}: claim lines");
    assert_eq!(report.receipt_lines.len(), 20, "{label}: receipts");
    assert_eq!(report.worktree_lines.len(), 20, "{label}: worktrees");
    assert_eq!(
        report.process_session_lines.len(),
        2,
        "{label}: two independent process sessions"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "HDB-109 full scheduled scenario (20 worktrees/50 clients, base + repeated fault passes): opt-in tier for scheduled runs and coordination changes; run with --ignored (see file header)"]
async fn dist_qa1_convergence_base_and_fault_passes_match() {
    let repeats = fault_repeats();

    let base_guard = TempGuard::new("base");
    let base = run_pass(&base_guard, false, false).await;
    print_pass_metrics("base", &base);
    assert_pass_invariants("base", &base);
    assert_eq!(base.recoveries, 0, "base pass loses no response");

    // AC3 across repetitions: every fault pass (omitted hooks,
    // lost claim responses recovered by key) must reproduce
    // the base fingerprints exactly. Per-phase durations and
    // latencies are collected across repeats for p95-under-
    // failure comparison; repetition never weakens the
    // fingerprint equality gate.
    let mut fault_reports: Vec<PassReport> = Vec::new();
    for repeat in 1..=repeats {
        let label = format!("fault{repeat}");
        let fault_guard = TempGuard::new(&label);
        let fault = run_pass(&fault_guard, true, true).await;
        print_pass_metrics(&label, &fault);
        assert_pass_invariants(&label, &fault);
        assert_eq!(
            fault.recoveries, 20,
            "{label}: fault pass recovers every lost response by key"
        );
        assert_eq!(
            base.claim_lines, fault.claim_lines,
            "{label}: claim fingerprints diverge under faults"
        );
        assert_eq!(
            base.receipt_lines, fault.receipt_lines,
            "{label}: receipts diverge under faults"
        );
        assert_eq!(
            base.worktree_lines, fault.worktree_lines,
            "{label}: worktree fingerprints diverge under omitted hooks"
        );
        fault_reports.push(fault);
    }

    // Per-phase p95 across fault repetitions, plus pooled
    // client-latency comparison against the single base pass.
    let phase_ms = |select: &dyn Fn(&PassReport) -> Duration| -> Vec<f64> {
        fault_reports
            .iter()
            .map(|report| duration_ms(select(report)))
            .collect()
    };
    let phases: [(&str, Vec<f64>); 8] = [
        ("prepare", phase_ms(&|report| report.prepare)),
        (
            "process_sessions",
            phase_ms(&|report| report.process_sessions),
        ),
        ("claims", phase_ms(&|report| report.claims)),
        ("claims_winners", phase_ms(&|report| report.claims_winners)),
        (
            "claims_confirms",
            phase_ms(&|report| report.claims_confirms),
        ),
        ("claims_rivals", phase_ms(&|report| report.claims_rivals)),
        ("claims_restart", phase_ms(&|report| report.claims_restart)),
        ("wall", phase_ms(&|report| report.wall)),
    ];
    for (phase, samples) in &phases {
        let p95 = percentile_ms(samples, 95.0);
        println!(
            "HDB109_PHASE_P95 phase={phase} repeats={repeats} p95_ms={p95:.3} max_ms={:.3}",
            samples.iter().copied().fold(0.0_f64, f64::max)
        );
        // Anti-hang sanity only: percentiles are
        // machine-dependent evidence, never a tight gate.
        assert!(p95 < 120_000.0, "phase {phase} p95 sanity bound");
        assert!(
            samples.iter().all(|sample| sample.is_finite()),
            "phase {phase} samples must be finite"
        );
    }
    let mut pooled_fault_latencies: Vec<f64> = Vec::new();
    for report in &fault_reports {
        pooled_fault_latencies.extend(report.latencies_ms.iter().copied());
    }
    println!(
        "HDB109_COMPARE_REPEATS repeats={repeats} claims_equal=true receipts_equal=true worktrees_equal=true base_p50_ms={:.3} fault_pooled_p50_ms={:.3} base_p95_ms={:.3} fault_pooled_p95_ms={:.3} base_wall_s={:.3} fault_wall_p95_s={:.3}",
        percentile_ms(&base.latencies_ms, 50.0),
        percentile_ms(&pooled_fault_latencies, 50.0),
        percentile_ms(&base.latencies_ms, 95.0),
        percentile_ms(&pooled_fault_latencies, 95.0),
        base.wall.as_secs_f64(),
        percentile_ms(&phases[7].1, 95.0) / 1000.0
    );
    assert!(percentile_ms(&pooled_fault_latencies, 95.0) < 120_000.0);

    // AC2 simulated clients, reported separately from any
    // real-agent phase (which lives in
    // `convergence_real_agents.rs` and is NOT_RUN there
    // without a harness; this tier never claims it).
    println!(
        "HDB98_CR2_SIMULATED clients=50 winners=20 contended=30 (base and {repeats} fault passes)"
    );
    println!(
        "HDB109_RESULT tier=full ac1=PASS ac2_simulated=PASS ac3=PASS repeats={repeats} real_agents=separate-tier-NOT_RUN-without-harness"
    );
}
