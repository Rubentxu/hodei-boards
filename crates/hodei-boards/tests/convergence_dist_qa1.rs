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
//!
//! Split by responsibility (HDB-213): the shared scenario
//! fixture stays in this root module (logical clock, four
//! projects, authentication and policy, guarded temporary
//! directory); `topology` prepares repositories and
//! worktrees, `clients` runs the hosted-claim journey,
//! `metrics` measures and reports each pass, and `faults`
//! orchestrates the fault-free base pass and the fault
//! passes compared by the single test. One Cargo target.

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

#[path = "convergence_dist_qa1/clients.rs"]
mod clients;
#[path = "convergence_dist_qa1/faults.rs"]
mod faults;
#[path = "convergence_dist_qa1/metrics.rs"]
mod metrics;
#[path = "convergence_dist_qa1/topology.rs"]
mod topology;
