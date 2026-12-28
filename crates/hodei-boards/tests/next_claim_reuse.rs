//! HDB-114 [Boards][R2-DT-02] integration: one claim_next attempt
//! reads each reservation (claim record) at most once initially.
//!
//! A counting [`ClaimAuthority`] wraps the real file store and
//! records every trait-level `current()` call per scope, so the
//! per-identity initial-read count is physical evidence, not a
//! counter interpretation. The holder-change scenario injects a
//! competing claim for the top candidate between the selection
//! reads and the conditional confirmation (`claim()` revalidates
//! under the store mutex): only the valid conditional reservation
//! may win, the loser is skipped with its contention reason, and
//! the next ranked task is delivered instead. Resumption (holder
//! recovery), ranking order and discard reasons must survive the
//! read reuse unchanged.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::task_claims::{
    claim_next_with_authority, claim_next_with_instrumentation, claim_task, ClaimAuthority,
    NextClaimOutcome, NextInstrumentation,
};
use hodei_boards_backlog::claims::FileClaimStore;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{load_all_tasks, Task};
use hodei_boards_core::{ClaimRecord, ClaimRequest, VerifiedPrincipal, PROVIDER_COMPATIBLE_FILE};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const NOW: i64 = 5_000;
const TTL: i64 = 3_600;

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb114-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Next Reuse Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, deps: &[&str], status: &str, priority: &str) {
    let slug = id.to_lowercase();
    let dep_lines = if deps.is_empty() {
        "dependencies: []\n".to_string()
    } else {
        let items: Vec<String> = deps.iter().map(|dep| format!("  - {dep}\n")).collect();
        format!("dependencies:\n{}", items.concat())
    };
    let content = format!(
        "---\nid: {id}\ntitle: Title {id}\nstatus: {status}\npriority: {priority}\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\n{dep_lines}---\n\n## Description\n\nBody {id}.\n"
    );
    fs::write(
        root.join(format!("backlog/tasks/{slug} - Title {id}.md")),
        content,
    )
    .expect("write task");
}

/// Four-task corpus: TASK-2 (high) ranks first, then TASK-3/TASK-4
/// (medium, by identifier), then TASK-1 (low); TASK-5 is blocked.
fn reuse_project(tag: &str) -> (PathBuf, ProjectContext, Vec<Task>) {
    let root = unique_project(tag);
    write_task(&root, "TASK-1", &[], "To Do", "low");
    write_task(&root, "TASK-2", &[], "To Do", "high");
    write_task(&root, "TASK-3", &[], "To Do", "medium");
    write_task(&root, "TASK-4", &[], "To Do", "medium");
    write_task(&root, "TASK-5", &["TASK-2"], "To Do", "high");
    let project = ProjectContext::open(&root).expect("open project");
    let tasks = load_all_tasks(&project).expect("load tasks");
    assert_eq!(tasks.len(), 5);
    (root, project, tasks)
}

fn reset_claims(root: &Path) {
    let locks = root.join("backlog/.locks");
    if locks.exists() {
        fs::remove_dir_all(&locks).expect("reset claim records");
    }
}

/// Physical per-scope counting authority over the real file store.
///
/// Optionally, on the first delegated `claim()` for `steal_scope`,
/// a competing holder ("bob") reserves that scope directly in the
/// store *before* the caller's request is delegated. That lands
/// exactly between the selection reads (`current()`) and the
/// conditional confirmation inside the store, which is where a
/// reused snapshot must never be trusted as current.
struct CountingAuthority {
    inner: FileClaimStore,
    reads: RefCell<BTreeMap<String, u64>>,
    claim_calls: RefCell<Vec<String>>,
    steal_scope: Option<String>,
    stolen: RefCell<bool>,
}

impl CountingAuthority {
    fn new(inner: FileClaimStore) -> Self {
        Self {
            inner,
            reads: RefCell::new(BTreeMap::new()),
            claim_calls: RefCell::new(Vec::new()),
            steal_scope: None,
            stolen: RefCell::new(false),
        }
    }

    fn reads_for(&self, scope: &str) -> u64 {
        self.reads.borrow().get(scope).copied().unwrap_or(0)
    }
}

impl ClaimAuthority for CountingAuthority {
    fn current(
        &self,
        scope: &str,
    ) -> Result<Option<ClaimRecord>, hodei_boards_backlog::claims::ClaimStoreError> {
        *self
            .reads
            .borrow_mut()
            .entry(scope.to_string())
            .or_default() += 1;
        self.inner.current(scope)
    }

    fn claim(
        &self,
        request: ClaimRequest,
    ) -> Result<ClaimRecord, hodei_boards_backlog::claims::ClaimStoreError> {
        self.claim_calls.borrow_mut().push(request.scope.clone());
        let should_steal =
            self.steal_scope.as_deref() == Some(request.scope.as_str()) && !*self.stolen.borrow();
        if should_steal {
            *self.stolen.borrow_mut() = true;
            let bob = VerifiedPrincipal::new(
                "bob",
                hodei_boards_core::PRINCIPAL_LOCAL,
                None,
                PROVIDER_COMPATIBLE_FILE,
            )?;
            self.inner.claim(ClaimRequest {
                scope: request.scope.clone(),
                provider: PROVIDER_COMPATIBLE_FILE.to_string(),
                principal: bob,
                lease_ttl_secs: request.lease_ttl_secs,
                now_unix: request.now_unix,
                observed_revision: None,
                delegation: None,
                delegator_may: false,
            })?;
        }
        self.inner.claim(request)
    }

    fn scope_visibility(&self) -> &'static str {
        self.inner.scope_visibility()
    }

    fn provider(&self) -> &'static str {
        PROVIDER_COMPATIBLE_FILE
    }
}

fn task_in<'a>(tasks: &'a [Task], task_id: &str) -> &'a Task {
    tasks
        .iter()
        .find(|task| task.id == task_id)
        .unwrap_or_else(|| panic!("{task_id} in corpus"))
}

/// AC1: a successful `claim_next` attempt performs at most one
/// initial `current()` read per identity, however many phases
/// (own-held scan, eligibility collection, ranking) consult it.
#[test]
fn initial_reads_at_most_once_per_identity_on_success() {
    let (root, project, tasks) = reuse_project("success");
    reset_claims(&root);
    let authority = CountingAuthority::new(FileClaimStore::for_project(&project));

    let outcome = claim_next_with_authority(&project, &tasks, "alice", TTL, NOW, 8_192, &authority)
        .expect("claim next");

    match &outcome {
        NextClaimOutcome::Claimed { record, .. } => {
            assert_eq!(record.scope, "TASK-2", "top-ranked task wins");
        }
        NextClaimOutcome::NoWork { .. } => panic!("expected claimed, got {outcome:?}"),
    }
    for task in &tasks {
        assert_eq!(
            authority.reads_for(&task.id),
            1,
            "identity {} must be read exactly once initially",
            task.id
        );
    }
    assert_eq!(authority.reads.borrow().values().sum::<u64>(), 5);
    assert_eq!(
        authority.claim_calls.borrow().as_slice(),
        ["TASK-2"],
        "exactly one conditional confirmation attempt"
    );
}

/// AC2: the holder of the top candidate changes between the
/// selection reads and the conditional confirmation. The stale
/// snapshot must not win: bob (the live conditional claim) keeps
/// TASK-2, alice is skipped with the contention reason and
/// receives the next ranked task. No identity is granted twice.
#[test]
fn holder_change_between_read_and_confirmation_only_conditional_wins() {
    let (root, project, tasks) = reuse_project("steal");
    reset_claims(&root);
    let mut authority = CountingAuthority::new(FileClaimStore::for_project(&project));
    authority.steal_scope = Some("TASK-2".to_string());

    let outcome = claim_next_with_authority(&project, &tasks, "alice", TTL, NOW, 8_192, &authority)
        .expect("claim next");

    match &outcome {
        NextClaimOutcome::Claimed {
            record,
            skipped,
            recovered_existing,
            ..
        } => {
            assert_eq!(record.scope, "TASK-3", "next ranked task is delivered");
            assert!(!recovered_existing);
            assert_eq!(skipped.len(), 1, "one contention skip: {skipped:?}");
            assert_eq!(skipped[0].task_id, "TASK-2");
            assert!(
                skipped[0].reason.contains("held by another actor"),
                "discard reason preserved: {}",
                skipped[0].reason
            );
        }
        NextClaimOutcome::NoWork { .. } => panic!("expected claimed, got {outcome:?}"),
    }

    // Exactly one winner per scope, checked against the live
    // store rather than the attempt's snapshot.
    let store = FileClaimStore::for_project(&project);
    let top = store
        .current("TASK-2")
        .expect("read top")
        .expect("top held");
    assert_eq!(top.holder_subject.as_deref(), Some("bob"));
    assert_eq!(top.generation, 1);
    let delivered = store
        .current("TASK-3")
        .expect("read delivered")
        .expect("delivered held");
    assert_eq!(delivered.holder_subject.as_deref(), Some("alice"));

    for task in &tasks {
        assert_eq!(
            authority.reads_for(&task.id),
            1,
            "identity {} read once initially even under the race",
            task.id
        );
    }
}

/// AC3 (resumption preserved): when alice already holds the top
/// reservation, the reused reads still recover the same task and
/// generation instead of reserving another one.
#[test]
fn resumption_recovers_same_reservation_with_reused_reads() {
    let (root, project, tasks) = reuse_project("resume");
    reset_claims(&root);
    let held_generation = claim_task(&project, task_in(&tasks, "TASK-2"), "alice", TTL, NOW)
        .expect("pre-claim")
        .generation;

    let authority = CountingAuthority::new(FileClaimStore::for_project(&project));
    let outcome = claim_next_with_authority(&project, &tasks, "alice", TTL, NOW, 8_192, &authority)
        .expect("claim next");

    match &outcome {
        NextClaimOutcome::Claimed {
            record,
            recovered_existing,
            ..
        } => {
            assert_eq!(record.scope, "TASK-2");
            assert_eq!(record.generation, held_generation);
            assert!(*recovered_existing, "must recover, not re-reserve");
        }
        NextClaimOutcome::NoWork { .. } => panic!("expected claimed, got {outcome:?}"),
    }
    for task in &tasks {
        assert_eq!(authority.reads_for(&task.id), 1, "{}", task.id);
    }
    // No second task was reserved by the recovery.
    let store = FileClaimStore::for_project(&project);
    for other in ["TASK-1", "TASK-3", "TASK-4"] {
        assert_eq!(store.current(other), Ok(None), "{other} stays free");
    }
}

/// AC1/AC3 (identified revalidation): when every eligible task
/// is held by another actor, the claim loop exhausts without an
/// attempt and the no-work explanations are refreshed. That
/// second pass is a deliberate revalidation — counted in its own
/// counters, never hidden inside the initial reads — and the
/// discard reasons and resume conditions are the live ones.
#[test]
fn no_work_refresh_is_counted_as_identified_revalidation() {
    let (_root, project, tasks) = reuse_project("nowork");
    reset_claims(&_root);
    for held in ["TASK-1", "TASK-2", "TASK-3", "TASK-4"] {
        claim_task(&project, task_in(&tasks, held), "bob", TTL, NOW)
            .unwrap_or_else(|error| panic!("pre-claim {held} for bob: {error}"));
    }

    let mut instr = NextInstrumentation::default();
    let outcome =
        claim_next_with_instrumentation(&project, &tasks, "alice", TTL, NOW, 8_192, &mut instr)
            .expect("claim next");

    match &outcome {
        NextClaimOutcome::NoWork {
            explanations,
            skipped,
        } => {
            assert!(
                skipped.is_empty(),
                "no claim attempts were made: {skipped:?}"
            );
            assert_eq!(explanations.len(), 5);
            let top = explanations
                .iter()
                .find(|report| report.task_id == "TASK-2")
                .expect("TASK-2 explanation");
            assert!(!top.eligible, "{top:?}");
            assert!(
                top.eligibility
                    .reasons
                    .iter()
                    .any(|reason| reason == "held-by-other"),
                "discard reason preserved: {:?}",
                top.eligibility.reasons
            );
            assert_eq!(
                top.eligibility.resume_condition,
                "wait for holder release or lease expiry, then claim"
            );
            let blocked = explanations
                .iter()
                .find(|report| report.task_id == "TASK-5")
                .expect("TASK-5 explanation");
            assert!(
                blocked
                    .eligibility
                    .reasons
                    .iter()
                    .any(|reason| reason == "blocked-by-dependencies"),
                "blocked reason preserved: {:?}",
                blocked.eligibility.reasons
            );
        }
        NextClaimOutcome::Claimed { .. } => panic!("expected no-work, got {outcome:?}"),
    }

    // Exactly one initial read per identity (opening snapshot),
    // reuse hits on both explanation passes, and one identified
    // revalidation read per identity on the refresh.
    assert_eq!(instr.own_claim_reads, 5);
    assert_eq!(instr.claim_reads, 0);
    assert_eq!(instr.task_revision_calls, 5);
    assert_eq!(instr.reused_claim_reads, 10);
    assert_eq!(instr.reused_task_revision_reads, 10);
    assert_eq!(instr.revalidation_claim_reads, 5);
    assert_eq!(instr.revalidation_task_revision_reads, 5);
    assert_eq!(instr.explain_calls, 10);
    assert_eq!(instr.claim_attempts, 0);
    assert_eq!(instr.total_reads(), 20);
}

/// AC3 (real contention): twenty concurrent agent processes
/// claim next over twenty free tasks. Every process must receive
/// a distinct task at generation 1 — reused selection reads must
/// never turn into a double grant under real process contention,
/// because confirmation stays conditional in the store.
#[test]
fn twenty_concurrent_processes_never_double_grant() {
    let root = unique_project("twenty");
    let mut expected: BTreeSet<String> = BTreeSet::new();
    for index in 1..=20 {
        let id = format!("TASK-{index}");
        write_task(&root, &id, &[], "To Do", "medium");
        expected.insert(id);
    }

    let mut handles = Vec::new();
    for index in 0..20 {
        let project = root.clone();
        handles.push(std::thread::spawn(move || {
            let actor = format!("agent-{index}");
            let output = std::process::Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
                .current_dir(&project)
                .env_remove("BACKLOG_CWD")
                .env("NO_COLOR", "1")
                .env("TZ", "UTC")
                .args([
                    "task", "next", "--claim", "--actor", &actor, "--ttl", "3600", "--json",
                ])
                .output()
                .expect("run hodei-boards");
            (actor, output)
        }));
    }

    let mut granted: BTreeSet<String> = BTreeSet::new();
    for handle in handles {
        let (actor, output) = handle.join().expect("agent thread");
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(output.status.success(), "{actor}: {stdout} {stderr}");
        let value: serde_json::Value = serde_json::from_str(&stdout)
            .unwrap_or_else(|error| panic!("{actor}: invalid JSON ({error}): {stdout}"));
        assert_eq!(
            value["outcome"],
            serde_json::json!("claimed"),
            "{actor}: {value}"
        );
        assert_eq!(
            value["record"]["generation"],
            serde_json::json!(1),
            "{actor}: {value}"
        );
        let scope = value["record"]["scope"]
            .as_str()
            .unwrap_or_else(|| panic!("{actor}: missing scope: {value}"))
            .to_string();
        assert!(
            granted.insert(scope.clone()),
            "{actor}: scope {scope} granted twice"
        );
    }
    assert_eq!(granted, expected, "all twenty tasks granted exactly once");
}
