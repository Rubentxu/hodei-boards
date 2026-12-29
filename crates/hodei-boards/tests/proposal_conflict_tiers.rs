//! HDB-125 [Boards][R2-DT-15] proposal/conflict test tiers:
//! guarantees moved off the server/process journey are inventoried
//! below and covered by substitute tests that need no server and
//! spawn no process, while guarantees that need real persistence
//! stay in the integration suites that already cover them. No
//! load scenario from REV1-QA1 (`convergence_dist_qa1.rs`, 20
//! worktrees / 50 clients, `#[ignore]`d scheduled tier) is
//! duplicated here; the short tier stays short like REV1-QA2
//! (`convergence_dist_qa2.rs`).
//!
//! Guarantee inventory (executed by
//! `inventory_covers_every_transferred_guarantee`): every row names
//! the substitute test that now covers the guarantee and the level
//! at which it runs. Pure rows run in memory only. Integration rows
//! keep real on-disk persistence and are verified by running the
//! named suites, not by this file.
//!
//! Pure level (no server, no process, no filesystem):
//!
//! - `selection-empty-order`: an empty selection names every item
//!   in stored order and a diamond orders head-first. Substitute:
//!   `task_changes::plan_validation_tests::pure_validation_orders_diamond_and_resolves_empty_selection`.
//! - `selection-explicit-resolution`: an explicit selection trims
//!   each key, deduplicates and keeps first-seen order without
//!   losing dependency order. Substitute:
//!   `task_changes::plan_validation_tests::pure_selection_trims_dedupes_and_keeps_first_seen_order`.
//! - `selection-unknown-key`: an unknown selection key fails in
//!   the validation itself (`PlanError::Invalid`), before any
//!   board, receipt or persistence access. Substitute:
//!   `task_changes::plan_validation_tests::pure_unknown_selection_key_fails_in_validation_itself`.
//! - `closure-gaps-unknown-refs`: dependency closure gaps and
//!   unknown references (including parent refs) are reported
//!   sorted, and an applied creation closes its gap. Substitute:
//!   `task_changes::plan_validation_tests::pure_validation_reports_closure_gaps_and_unknown_refs`.
//! - `cycle-vs-leftover`: cycle members are separated from merely
//!   unordered keys, including a self-dependency. Substitute:
//!   `task_changes::plan_validation_tests::pure_validation_separates_cycle_members_from_ordering_leftover`.
//! - `stale-and-duplicates`: stale edit revisions and duplicate
//!   creations (board title, sibling title, archived board title
//!   excluded) are flagged over the remaining subset only.
//!   Substitute:
//!   `task_changes::plan_validation_tests::pure_validation_flags_stale_and_duplicate_creations`.
//! - `conflict-simple-three-states`: a simple divergent edit
//!   reports the three states (base / local / remote) as a typed
//!   `value-diverged` conflict, replacing the HTTP journey of
//!   `ac2` for the rule itself. Substitute:
//!   `pure_simple_conflict_three_states` (this file).
//! - `conflict-convergent-edits`: disjoint edits converge keeping
//!   both sides, and the same edit on both sides converges to one
//!   value (`diff_fields` reports `converged`, `local-only`,
//!   `remote-only`). Substitute:
//!   `pure_disjoint_and_same_edits_converge` (this file).
//! - `conflict-delete-vs-edit-resolution`: delete-vs-edit stays a
//!   typed conflict; a per-field resolution picks the local or
//!   remote side and converges. Substitute:
//!   `pure_delete_vs_edit_and_resolution` (this file).
//! - `binding-validation-fails-closed`: the proposal binding
//!   validation behind preview minting (DT-05) rejects empty,
//!   whitespace-padded, control-bearing and oversize fields, and
//!   minting rejects an empty nonce or a non-revision target.
//!   Substitute: `pure_binding_validation_rejects_dirty_fields`
//!   (this file). Token binding/transferability itself stays
//!   covered by the core unit test
//!   `proposal::tests::token_is_bound_to_tenant_actor_and_scope`
//!   and by `ac3` at integration level.
//!
//! Integration level (real persistence, conserved — not moved):
//!
//! - `concurrent-revision-race`: a revision moved by another
//!   writer after a partial apply stops the conditional effects
//!   as `PLAN_STALE_BASE` and preserves prior receipts.
//!   Substitute (unchanged): `plan_proposal::race_after_partial_apply_preserves_prior_receipts`.
//! - `crash-recovery-resume`: resuming after an interruption past
//!   the second operation folds durable operation receipts and
//!   duplicates nothing. Substitute (unchanged):
//!   `plan_proposal::resume_after_interruption_after_second_operation_without_duplicates`.
//! - `conflict-persisted-candidate-redo`: the three-state conflict
//!   view through the HTTP surface preserves the candidate and
//!   allows redo. Substitute (unchanged):
//!   `task_changes::ac2_conflict_shows_three_states_preserves_candidate_and_allows_redo`.
//! - `token-revalidation-current-claim`: a preview token is
//!   revalidated against the current claim and revision.
//!   Substitute (unchanged):
//!   `task_changes::ac3_token_is_not_transferable_and_revalidates_current_claim`.
//! - `batch-receipts-retry-reconcile`: per-item receipts in every
//!   state, retry reuse without duplicates and lost-response
//!   reconciliation by operation identity. Substitute
//!   (unchanged):
//!   `task_changes::ac4_batch_receipts_every_state_and_retry_reuses_confirmed_without_duplicates`
//!   and
//!   `task_changes::ac4_lost_response_is_reconciled_by_operation_identity_before_repeating`.
//! - `invalid-selection-before-effects`: the same unknown-key
//!   invalid case refused at the pure level is refused by
//!   `apply_plan` before any effect, and the omitted dependency
//!   later closes once applied. Substitute (unchanged):
//!   `plan_proposal::omitted_dependency_refuses_then_applied_dependency_closes`.
//!   Together with `selection-unknown-key` this pins the invalid
//!   case to its correct levels: the rule fails in validation;
//!   persistence refuses identically without writing.
//! - `timing-cold-hot-by-phase`: cold and hot cost per phase for
//!   this journey, measured by `tier_timing_cold_hot_by_phase`
//!   (this file) printing `HDB125_METRIC` lines: the pure phase
//!   runs in memory; the integration phases create a real
//!   temporary project, simulate cold, simulate hot and apply.
//!   That test keeps its effect oracles deterministic and only
//!   prints the per-phase measures (HDB-267): no ordering between
//!   two clock samples is asserted there. The temporal
//!   comparison lives in the ignored, repeated, paired trial
//!   `tier_paired_perf_trial` (this file), run explicitly in
//!   `--release` over several independent series.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use hodei_boards::task_changes::{
    apply_plan, local_binding, simulate_plan, FileClaimSource, PlanCreateTask, PlanItemRequest,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_core::{
    diff_fields, merge_tasks, merge_tasks_with_resolutions, mint_preview_token, DiffStatus,
    MergeConflictKind, MergeOutcome, MergeSide, MergeTask, PreviewTargetBinding, ProposalBinding,
    ProposalError,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Frozen instant bound into every simulated plan of this file.
const NOW: i64 = 1_767_225_600;

/// One row of the guarantee inventory executed below.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Pure,
    Integration,
}

/// Inventory row: stable guarantee id, the guarantee in one line,
/// the substitute test covering it and the level it runs at.
struct GuaranteeRow {
    id: &'static str,
    guarantee: &'static str,
    substitute: &'static str,
    level: Level,
}

const INVENTORY: &[GuaranteeRow] = &[
    GuaranteeRow {
        id: "selection-empty-order",
        guarantee: "empty selection is stored order; diamond orders head-first",
        substitute: "task_changes::plan_validation_tests::pure_validation_orders_diamond_and_resolves_empty_selection",
        level: Level::Pure,
    },
    GuaranteeRow {
        id: "selection-explicit-resolution",
        guarantee: "explicit selection trims, dedupes, keeps first-seen order",
        substitute: "task_changes::plan_validation_tests::pure_selection_trims_dedupes_and_keeps_first_seen_order",
        level: Level::Pure,
    },
    GuaranteeRow {
        id: "selection-unknown-key",
        guarantee: "unknown selection key fails in validation itself",
        substitute: "task_changes::plan_validation_tests::pure_unknown_selection_key_fails_in_validation_itself",
        level: Level::Pure,
    },
    GuaranteeRow {
        id: "closure-gaps-unknown-refs",
        guarantee: "closure gaps and unknown refs reported; applied creation closes",
        substitute: "task_changes::plan_validation_tests::pure_validation_reports_closure_gaps_and_unknown_refs",
        level: Level::Pure,
    },
    GuaranteeRow {
        id: "cycle-vs-leftover",
        guarantee: "cycle members separated from ordering leftover",
        substitute: "task_changes::plan_validation_tests::pure_validation_separates_cycle_members_from_ordering_leftover",
        level: Level::Pure,
    },
    GuaranteeRow {
        id: "stale-and-duplicates",
        guarantee: "stale revisions and duplicate creations flagged on remaining subset",
        substitute: "task_changes::plan_validation_tests::pure_validation_flags_stale_and_duplicate_creations",
        level: Level::Pure,
    },
    GuaranteeRow {
        id: "conflict-simple-three-states",
        guarantee: "divergent edit reports base/local/remote as value-diverged",
        substitute: "pure_simple_conflict_three_states",
        level: Level::Pure,
    },
    GuaranteeRow {
        id: "conflict-convergent-edits",
        guarantee: "disjoint edits and identical edits converge",
        substitute: "pure_disjoint_and_same_edits_converge",
        level: Level::Pure,
    },
    GuaranteeRow {
        id: "conflict-delete-vs-edit-resolution",
        guarantee: "delete-vs-edit conflicts; per-field resolution picks a side",
        substitute: "pure_delete_vs_edit_and_resolution",
        level: Level::Pure,
    },
    GuaranteeRow {
        id: "binding-validation-fails-closed",
        guarantee: "binding and minting reject dirty fields before any token exists",
        substitute: "pure_binding_validation_rejects_dirty_fields",
        level: Level::Pure,
    },
    GuaranteeRow {
        id: "concurrent-revision-race",
        guarantee: "concurrent revision after partial apply: stale refusal, receipts preserved",
        substitute: "plan_proposal::race_after_partial_apply_preserves_prior_receipts",
        level: Level::Integration,
    },
    GuaranteeRow {
        id: "crash-recovery-resume",
        guarantee: "resume after interruption folds durable receipts, duplicates nothing",
        substitute: "plan_proposal::resume_after_interruption_after_second_operation_without_duplicates",
        level: Level::Integration,
    },
    GuaranteeRow {
        id: "conflict-persisted-candidate-redo",
        guarantee: "HTTP three-state conflict preserves candidate and allows redo",
        substitute: "task_changes::ac2_conflict_shows_three_states_preserves_candidate_and_allows_redo",
        level: Level::Integration,
    },
    GuaranteeRow {
        id: "token-revalidation-current-claim",
        guarantee: "token revalidated against current claim and revision",
        substitute: "task_changes::ac3_token_is_not_transferable_and_revalidates_current_claim",
        level: Level::Integration,
    },
    GuaranteeRow {
        id: "batch-receipts-retry-reconcile",
        guarantee: "per-item receipts, retry reuse and lost-response reconciliation",
        substitute: "task_changes::ac4_batch_receipts_every_state_and_retry_reuses_confirmed_without_duplicates",
        level: Level::Integration,
    },
    GuaranteeRow {
        id: "invalid-selection-before-effects",
        guarantee: "unknown key refused by apply_plan before any effect",
        substitute: "plan_proposal::omitted_dependency_refuses_then_applied_dependency_closes",
        level: Level::Integration,
    },
    GuaranteeRow {
        id: "timing-cold-hot-by-phase",
        guarantee: "cold/hot time measured per phase (pure vs integration); ordering compared only in the HDB-267 paired trial",
        substitute: "tier_timing_cold_hot_by_phase",
        level: Level::Integration,
    },
];

/// Pure substitute tests defined in this file. The inventory test
/// asserts this list matches the pure rows pointing into this file
/// exactly, so a new pure guarantee cannot be added here without
/// an inventory row (or lose its row) in silence.
const PURE_TESTS_IN_THIS_FILE: &[&str] = &[
    "pure_simple_conflict_three_states",
    "pure_disjoint_and_same_edits_converge",
    "pure_delete_vs_edit_and_resolution",
    "pure_binding_validation_rejects_dirty_fields",
];

#[test]
fn inventory_covers_every_transferred_guarantee() {
    let mut ids: BTreeSet<&str> = BTreeSet::new();
    let mut pure_here: BTreeSet<&str> = BTreeSet::new();
    for row in INVENTORY {
        assert!(ids.insert(row.id), "duplicate guarantee id {}", row.id);
        assert!(
            !row.guarantee.trim().is_empty(),
            "empty guarantee {}",
            row.id
        );
        assert!(
            !row.substitute.trim().is_empty(),
            "empty substitute for {}",
            row.id
        );
        if row.level == Level::Pure && !row.substitute.contains("::") {
            pure_here.insert(row.substitute);
        }
        println!(
            "HDB125_INVENTORY id={} level={} substitute={}",
            row.id,
            match row.level {
                Level::Pure => "pure",
                Level::Integration => "integration",
            },
            row.substitute
        );
    }
    let listed: BTreeSet<&str> = PURE_TESTS_IN_THIS_FILE.iter().copied().collect();
    assert_eq!(
        pure_here, listed,
        "pure rows pointing into this file must match PURE_TESTS_IN_THIS_FILE exactly"
    );
    // The inline pure substitutes must all live in the plan
    // validation test module of task_changes.rs.
    for row in INVENTORY {
        if row.level == Level::Pure && row.substitute.contains("::") {
            assert!(
                row.substitute
                    .starts_with("task_changes::plan_validation_tests::pure_"),
                "{}: inline pure substitute must name a plan_validation_tests pure test, got {}",
                row.id,
                row.substitute
            );
        }
    }
    println!("HDB125_INVENTORY rows={}", INVENTORY.len());
}

fn merge_task(title: &str, status: &str, description: &str) -> MergeTask {
    MergeTask {
        title: title.to_string(),
        status: status.to_string(),
        description: description.to_string(),
        ..MergeTask::default()
    }
}

#[test]
fn pure_simple_conflict_three_states() {
    let base = merge_task("Alpha", "To Do", "Body");
    let local = merge_task("Alpha local", "To Do", "Body");
    let remote = merge_task("Alpha remote", "To Do", "Body");
    match merge_tasks(Some(&base), &local, Some(&remote)) {
        MergeOutcome::Conflicted(conflicts) => {
            assert_eq!(conflicts.len(), 1);
            let conflict = &conflicts[0];
            assert_eq!(conflict.field, "title");
            assert_eq!(conflict.kind, MergeConflictKind::ValueDiverged);
            assert_eq!(conflict.base, "Alpha");
            assert_eq!(conflict.local, "Alpha local");
            assert_eq!(conflict.remote, "Alpha remote");
        }
        other => panic!("expected one three-state conflict, got {other:?}"),
    }
    let diffs = diff_fields(Some(&base), &local, Some(&remote));
    let title = diffs
        .iter()
        .find(|diff| diff.field == "title")
        .expect("title diff");
    assert_eq!(title.status, DiffStatus::Conflict);
    assert_eq!(title.conflict_kind, Some(MergeConflictKind::ValueDiverged));
    assert_eq!(title.base, "Alpha");
    assert_eq!(title.local, "Alpha local");
    assert_eq!(title.remote, "Alpha remote");
    assert_eq!(title.merged, None);
}

#[test]
fn pure_disjoint_and_same_edits_converge() {
    let base = merge_task("Alpha", "To Do", "Body");
    // Disjoint edits: local retitles, remote moves status.
    let local = merge_task("Alpha v2", "To Do", "Body");
    let remote = merge_task("Alpha", "In Progress", "Body");
    match merge_tasks(Some(&base), &local, Some(&remote)) {
        MergeOutcome::Converged(Some(merged)) => {
            assert_eq!(merged.title, "Alpha v2");
            assert_eq!(merged.status, "In Progress");
        }
        other => panic!("expected disjoint convergence, got {other:?}"),
    }
    // The same edit on both sides converges to that one value.
    let both = merge_task("Alpha v2", "To Do", "Body");
    match merge_tasks(Some(&base), &both, Some(&both.clone())) {
        MergeOutcome::Converged(Some(merged)) => assert_eq!(merged.title, "Alpha v2"),
        other => panic!("expected identical-edit convergence, got {other:?}"),
    }
    let diffs = diff_fields(Some(&base), &local, Some(&remote));
    let by_field: BTreeMap<&str, DiffStatus> = diffs
        .iter()
        .map(|diff| (diff.field.as_str(), diff.status))
        .collect();
    assert_eq!(by_field["title"], DiffStatus::LocalOnly);
    assert_eq!(by_field["status"], DiffStatus::RemoteOnly);
    assert_eq!(by_field["description"], DiffStatus::Base);
    let same = diff_fields(Some(&base), &both, Some(&both));
    let title = same
        .iter()
        .find(|diff| diff.field == "title")
        .expect("title diff");
    assert_eq!(title.status, DiffStatus::Converged);
    assert_eq!(title.merged.as_deref(), Some("Alpha v2"));
}

#[test]
fn pure_delete_vs_edit_and_resolution() {
    let base = merge_task("Alpha", "To Do", "Body");
    let edited = merge_task("Alpha edited", "To Do", "Body");
    // Remote deleted the task while local edited it.
    match merge_tasks(Some(&base), &edited, None) {
        MergeOutcome::Conflicted(conflicts) => {
            assert_eq!(conflicts.len(), 1);
            assert_eq!(conflicts[0].kind, MergeConflictKind::DeleteVsEdit);
            assert_eq!(conflicts[0].base, "Alpha");
            assert_eq!(conflicts[0].local, "Alpha edited");
            assert_eq!(conflicts[0].remote, "<deleted>");
        }
        other => panic!("expected delete-vs-edit conflict, got {other:?}"),
    }
    // A divergent title stays conflicted without resolution...
    let remote = merge_task("Alpha remote", "To Do", "Body");
    assert!(matches!(
        merge_tasks(Some(&base), &edited, Some(&remote)),
        MergeOutcome::Conflicted(_)
    ));
    // ...and converges to the chosen side once resolved.
    let keep_local: BTreeMap<String, MergeSide> = [("title".to_string(), MergeSide::Local)]
        .into_iter()
        .collect();
    match merge_tasks_with_resolutions(Some(&base), &edited, Some(&remote), &keep_local) {
        MergeOutcome::Converged(Some(merged)) => assert_eq!(merged.title, "Alpha edited"),
        other => panic!("expected local resolution to converge, got {other:?}"),
    }
    let keep_remote: BTreeMap<String, MergeSide> = [("title".to_string(), MergeSide::Remote)]
        .into_iter()
        .collect();
    match merge_tasks_with_resolutions(Some(&base), &edited, Some(&remote), &keep_remote) {
        MergeOutcome::Converged(Some(merged)) => assert_eq!(merged.title, "Alpha remote"),
        other => panic!("expected remote resolution to converge, got {other:?}"),
    }
}

fn binding() -> ProposalBinding {
    ProposalBinding {
        tenant: "acme".to_string(),
        actor: "alice".to_string(),
        scope: "backlog:main".to_string(),
    }
}

#[test]
fn pure_binding_validation_rejects_dirty_fields() {
    binding().validate().expect("clean binding validates");
    for (label, dirty) in [
        (
            "tenant",
            ProposalBinding {
                tenant: String::new(),
                ..binding()
            },
        ),
        (
            "tenant",
            ProposalBinding {
                tenant: " acme".to_string(),
                ..binding()
            },
        ),
        (
            "actor",
            ProposalBinding {
                actor: "   ".to_string(),
                ..binding()
            },
        ),
        (
            "actor",
            ProposalBinding {
                actor: "a".repeat(2049),
                ..binding()
            },
        ),
        (
            "scope",
            ProposalBinding {
                scope: "backlog:\nmain".to_string(),
                ..binding()
            },
        ),
    ] {
        assert_eq!(
            dirty.validate(),
            Err(ProposalError::InvalidField(label)),
            "dirty {label} binding must fail closed"
        );
    }
    // Minting fails before any token exists: empty nonce, then a
    // target whose expected revision is not a SHA-256 hex digest.
    let targets = vec![PreviewTargetBinding {
        task_id: "TASK-1".to_string(),
        expected_revision: "1".repeat(64),
        proposed_sha256: "2".repeat(64),
        claim: hodei_boards_core::ClaimSnapshot::from_record(None, 0),
    }];
    assert_eq!(
        mint_preview_token(&binding(), &targets, ""),
        Err(ProposalError::InvalidField("nonce"))
    );
    let bad_target = vec![PreviewTargetBinding {
        expected_revision: "not-a-revision".to_string(),
        ..targets[0].clone()
    }];
    assert_eq!(
        mint_preview_token(&binding(), &bad_target, "nonce-1"),
        Err(ProposalError::InvalidField("targets"))
    );
    // The clean shape still mints.
    assert!(mint_preview_token(&binding(), &targets, "nonce-1").is_ok());
}

/// Temporary scenario directory, removed on drop even on panic.
struct TempGuard {
    path: PathBuf,
}

impl TempGuard {
    fn new(tag: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "hodei-boards-hdb125-{tag}-{}-{nanos}-{counter}",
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

fn write_board_task(root: &Path, id: &str, title: &str) {
    let slug = id.to_lowercase();
    let content = format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\\nlabels: []\\ndependencies: []\\n---\\n\\n## Description\\n\\nBody {id}.\\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - {title}.md"));
    fs::write(&path, content).expect("write board task");
}

fn tier_create_item(client_ref: &str, title: &str, dependencies: &[&str]) -> PlanItemRequest {
    PlanItemRequest {
        source: "tier-timing".to_string(),
        task_id: None,
        edit: None,
        create: Some(PlanCreateTask {
            client_ref: client_ref.to_string(),
            title: title.to_string(),
            dependencies: dependencies.iter().map(|value| value.to_string()).collect(),
            ..PlanCreateTask::default()
        }),
    }
}

/// Cold/hot timing per phase for this journey (criterion 3). The
/// pure phase runs the simple-conflict rule in memory, hot, over
/// 200 iterations. The integration phases use a real temporary
/// project on disk: cold project creation, a first (cold)
/// simulation, a second (hot) simulation over the warm project,
/// and the first apply with its real effects and receipts.
/// Timings print as `HDB125_METRIC` lines. Since HDB-267 this
/// test asserts no ordering between clock samples: its oracles
/// are the deterministic effects (one conflict per pure
/// iteration, three confirmed receipts on apply), so its
/// verdict never depends on one clock sample. The temporal
/// comparison moved to `tier_paired_perf_trial` below, a
/// repeated paired trial with medians and dispersion. This
/// test spawns no process and no server.
#[test]
fn tier_timing_cold_hot_by_phase() {
    // Pure phase, hot: in-memory merge + diff of a divergent trio.
    let base = merge_task("Alpha", "To Do", "Body");
    let local = merge_task("Alpha local", "To Do", "Body");
    let remote = merge_task("Alpha remote", "To Do", "Body");
    const PURE_ITERATIONS: u64 = 200;
    let started = Instant::now();
    let mut conflicts = 0_u64;
    for _ in 0..PURE_ITERATIONS {
        match merge_tasks(Some(&base), &local, Some(&remote)) {
            MergeOutcome::Conflicted(found) => conflicts += found.len() as u64,
            other => panic!("expected conflict each iteration, got {other:?}"),
        }
        let _ = std::hint::black_box(diff_fields(Some(&base), &local, Some(&remote)));
    }
    let pure_hot = started.elapsed();
    assert_eq!(conflicts, PURE_ITERATIONS);
    println!(
        "HDB125_METRIC phase=pure_hot iterations={PURE_ITERATIONS} elapsed_us={}",
        pure_hot.as_micros()
    );

    // Integration phase, cold: a real project on disk.
    let started = Instant::now();
    let guard = TempGuard::new("timing");
    let root = guard.path.clone();
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create tier dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Tier Timing\"\\ndefault_status: \"To Do\"\\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\\nlabels: []\\ndate_format: \"yyyy-mm-dd\"\\ntask_prefix: \"task\"\\nauto_commit: false\\nfilesystem_only: true\\n",
    )
    .expect("write tier config");
    write_board_task(&root, "TASK-1", "Alpha");
    write_board_task(&root, "TASK-2", "Beta");
    let project_cold = started.elapsed();
    println!(
        "HDB125_METRIC phase=integration_project_cold elapsed_us={}",
        project_cold.as_micros()
    );

    let project = ProjectContext::open(&root).expect("open tier project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        tier_create_item("new-a", "Tier A", &[]),
        tier_create_item("new-b", "Tier B", &["new-a"]),
        PlanItemRequest {
            source: "tier-timing".to_string(),
            task_id: Some("TASK-1".to_string()),
            edit: Some(hodei_boards::task_changes::ChangeEdit {
                title: Some("Alpha v2".to_string()),
                ..hodei_boards::task_changes::ChangeEdit::default()
            }),
            create: None,
        },
    ];

    // First simulation runs the cold path over the project.
    let started = Instant::now();
    let simulation =
        simulate_plan(&project, &binding, &items, &claims, NOW, None).expect("cold simulate");
    let simulate_cold = started.elapsed();
    let plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    println!(
        "HDB125_METRIC phase=simulate_cold elapsed_us={}",
        simulate_cold.as_micros()
    );

    // Second simulation over the same warm project.
    let started = Instant::now();
    let _hot = simulate_plan(&project, &binding, &items, &claims, NOW, None).expect("hot simulate");
    let simulate_hot = started.elapsed();
    println!(
        "HDB125_METRIC phase=simulate_hot elapsed_us={}",
        simulate_hot.as_micros()
    );

    // First apply: real effects, receipts and plan persistence.
    let started = Instant::now();
    let applied = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("apply tier plan");
    let apply_first = started.elapsed();
    assert_eq!(applied["receipt"]["confirmed"], serde_json::json!(3));
    println!(
        "HDB125_METRIC phase=apply_first elapsed_us={}",
        apply_first.as_micros()
    );

    // HDB-267: the former per-operation assertions compared one
    // clock sample of a 200-iteration pure loop against single
    // samples of a cold simulate and of one apply (mixed units:
    // a loop total against one-shot phases). Under load they
    // failed (19.02 ms vs 11.84 ms) while focused reruns passed,
    // so the functional verdict depended on a clock sample. The
    // measures above stay as printed evidence; the ordering is
    // asserted only by the repeated paired trial below.
    let _ = (project_cold, simulate_cold, simulate_hot, apply_first);
}

// ---------------------------------------------------------------------
// HDB-267 paired performance trial (ignored in the default suite).
//
// Design (HDB-267 correction round, option b): homogeneous,
// repeated, paired. Per arm, corpus and batch differ and are
// never conflated:
// - `pure_merge_diff`: divergent Alpha trio, one merge+diff per
//   op, batch of TRIAL_BATCH_OPS ops. This is side A of the
//   homogeneous comparison.
// - `degraded_2x`: the SAME operation, SAME trio, SAME batch
//   size as pure, plus a fixed spin dose per op injected only
//   in this trial arm (calibrated from the previous round:
//   50k spins gave ~16x, so 5k targets an order-2x slowdown).
//   This is side B, the candidate side of the homogeneous
//   comparison.
// - `slow_control`: same trio/batch as pure with a 10x larger
//   spin dose; sensitivity control only.
// - `simulate_plan`: a different job (one simulate_plan over a
//   2-task project with the same 3-item plan, ops=1). Kept as a
//   descriptive per-phase measure; it never takes part in the
//   regression rule.
// Predeclared rule (fixed before measuring): a series shows the
// degradation signal when median(degraded_2x) >= 1.5x
// median(pure) over the same corpus/batch, so a ~2x degradation
// fires it. Sustained = signal in BOTH independent series;
// signal in exactly one series = variation between series.
// Arms alternate pair by pair with a rotating order so slow load
// drift hits every arm in the same windows. Warm-up batches run
// first and are discarded (declared in the META line). The trial
// asserts both injected arms are detected, otherwise it proves
// nothing about sensitivity. One process invocation is one
// independent series, labelled via HDB267_SERIES;
// scripts/hdb267_perf_trial.py runs two series in --release and
// publishes every sample. No production code is slowed down:
// the extra work exists only in these trial arms.
// ---------------------------------------------------------------------

const TRIAL_PAIRS: usize = 15;
const TRIAL_BATCH_OPS: u64 = 20;
const TRIAL_WARMUP_PURE_BATCHES: usize = 5;
const TRIAL_WARMUP_SIMULATE: usize = 2;
const TRIAL_WARMUP_SLOW_BATCHES: usize = 1;
const TRIAL_WARMUP_DEGRADED_BATCHES: usize = 1;
const TRIAL_SLOW_SPIN_ITERATIONS: u64 = 50_000;
const TRIAL_DEGRADED_SPIN_ITERATIONS: u64 = 5_000;
const TRIAL_CORPUS: &str = "pure/degraded_2x/slow_control=divergent-alpha-trio(merge+diff),batch=20ops(same-op-candidate-side=degraded_2x);simulate=2-task-project+3-item-plan,ops=1,descriptive-only;apply=first-apply-of-trial-plan,single-sample-descriptive";

fn trial_median(sorted: &[u64]) -> u64 {
    let mid = sorted.len() / 2;
    if sorted.len() % 2 == 1 {
        sorted[mid]
    } else {
        sorted[mid - 1] / 2 + sorted[mid] / 2
    }
}

/// Tukey quartiles (median of the lower/upper halves; the median
/// element is excluded for odd lengths).
fn trial_quartiles(sorted: &[u64]) -> (u64, u64) {
    let mid = sorted.len() / 2;
    let lower = &sorted[..mid];
    let upper = if sorted.len() % 2 == 1 {
        &sorted[mid + 1..]
    } else {
        &sorted[mid..]
    };
    (trial_median(lower), trial_median(upper))
}

fn trial_extra_work(spin_iterations: u64) {
    let mut value: u64 = 0x9e37_79b9_7f4a_7c15;
    for index in 0..spin_iterations {
        value = value
            .wrapping_mul(6_364_136_223_846_793_005)
            .rotate_left(23)
            ^ index;
        value = std::hint::black_box(value);
    }
    std::hint::black_box(value);
}

#[derive(Clone, Copy)]
enum TrialArm {
    Pure,
    SlowControl,
    Degraded2x,
    Simulate,
}

impl TrialArm {
    fn label(self) -> &'static str {
        match self {
            TrialArm::Pure => "pure_merge_diff",
            TrialArm::SlowControl => "slow_control",
            TrialArm::Degraded2x => "degraded_2x",
            TrialArm::Simulate => "simulate_plan",
        }
    }

    fn ops(self) -> u64 {
        match self {
            TrialArm::Pure | TrialArm::SlowControl | TrialArm::Degraded2x => TRIAL_BATCH_OPS,
            TrialArm::Simulate => 1,
        }
    }
}

fn trial_pure_batch(
    base: &MergeTask,
    local: &MergeTask,
    remote: &MergeTask,
    spin_iterations: u64,
) -> u64 {
    let mut conflicts = 0_u64;
    for _ in 0..TRIAL_BATCH_OPS {
        match merge_tasks(Some(base), local, Some(remote)) {
            MergeOutcome::Conflicted(found) => conflicts += found.len() as u64,
            other => panic!("expected conflict in trial batch, got {other:?}"),
        }
        let _ = std::hint::black_box(diff_fields(Some(base), local, Some(remote)));
        if spin_iterations > 0 {
            trial_extra_work(spin_iterations);
        }
    }
    conflicts
}

/// Repeated paired trial for HDB-267. Run explicitly, e.g.:
/// `cargo test --release --offline -p hodei-boards \
///   --test proposal_conflict_tiers tier_paired_perf_trial \
///   -- --ignored --nocapture`
/// with `HDB267_SERIES=1` (then `=2`) per independent series.
/// Prints every sample as `HDB267_SAMPLE` and one
/// `HDB267_SUMMARY` per arm with median and Tukey quartiles.
#[test]
#[ignore = "HDB-267 paired perf trial: run explicitly twice (HDB267_SERIES=1,2) in --release"]
fn tier_paired_perf_trial() {
    let series = std::env::var("HDB267_SERIES").unwrap_or_else(|_| "unspecified".to_string());
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    println!(
        "HDB267_META series={series} profile={profile} pairs={TRIAL_PAIRS} \
         batch_ops={TRIAL_BATCH_OPS} warmup_pure_batches={TRIAL_WARMUP_PURE_BATCHES} \
         warmup_simulate={TRIAL_WARMUP_SIMULATE} warmup_slow_batches={TRIAL_WARMUP_SLOW_BATCHES} \
         warmup_degraded_batches={TRIAL_WARMUP_DEGRADED_BATCHES} \
         slow_spin_iterations={TRIAL_SLOW_SPIN_ITERATIONS} \
         degraded_spin_iterations={TRIAL_DEGRADED_SPIN_ITERATIONS} corpus={TRIAL_CORPUS}"
    );

    // Per-arm corpora (same fixtures as the phase test, used by
    // different arms): divergent Alpha trio for the pure-family
    // arms (pure/degraded_2x/slow_control); 2-task project and
    // 3-item plan (2 creates, 1 edit) for the simulate arm.
    let base = merge_task("Alpha", "To Do", "Body");
    let local = merge_task("Alpha local", "To Do", "Body");
    let remote = merge_task("Alpha remote", "To Do", "Body");

    let guard = TempGuard::new("trial");
    let root = guard.path.clone();
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create trial dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Tier Timing\"\\ndefault_status: \"To Do\"\\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\\nlabels: []\\ndate_format: \"yyyy-mm-dd\"\\ntask_prefix: \"task\"\\nauto_commit: false\\nfilesystem_only: true\\n",
    )
    .expect("write trial config");
    write_board_task(&root, "TASK-1", "Alpha");
    write_board_task(&root, "TASK-2", "Beta");
    let project = ProjectContext::open(&root).expect("open trial project");
    let binding = local_binding(&project, "alice");
    let claims = FileClaimSource::for_project(&project);
    let items = vec![
        tier_create_item("new-a", "Tier A", &[]),
        tier_create_item("new-b", "Tier B", &["new-a"]),
        PlanItemRequest {
            source: "tier-timing".to_string(),
            task_id: Some("TASK-1".to_string()),
            edit: Some(hodei_boards::task_changes::ChangeEdit {
                title: Some("Alpha v2".to_string()),
                ..hodei_boards::task_changes::ChangeEdit::default()
            }),
            create: None,
        },
    ];

    // Declared warm-up, discarded: pure, slow and degraded
    // batches and simulates (the last simulate also yields the
    // trial plan applied at the end).
    let mut plan_id = String::new();
    for _ in 0..TRIAL_WARMUP_PURE_BATCHES {
        let _ = trial_pure_batch(&base, &local, &remote, 0);
    }
    for _ in 0..TRIAL_WARMUP_SLOW_BATCHES {
        let _ = trial_pure_batch(&base, &local, &remote, TRIAL_SLOW_SPIN_ITERATIONS);
    }
    for _ in 0..TRIAL_WARMUP_DEGRADED_BATCHES {
        let _ = trial_pure_batch(&base, &local, &remote, TRIAL_DEGRADED_SPIN_ITERATIONS);
    }
    for _ in 0..TRIAL_WARMUP_SIMULATE {
        let simulation =
            simulate_plan(&project, &binding, &items, &claims, NOW, None).expect("warmup simulate");
        plan_id = simulation["planId"].as_str().expect("plan id").to_string();
    }

    let mut samples: Vec<(TrialArm, u64)> = Vec::new();
    let mut total_conflicts = 0_u64;
    const ARMS: [TrialArm; 4] = [
        TrialArm::Pure,
        TrialArm::SlowControl,
        TrialArm::Degraded2x,
        TrialArm::Simulate,
    ];
    for pair in 0..TRIAL_PAIRS {
        // Rotating order: each pair measures all arms in the same
        // load window, and no arm always runs first.
        let mut order = ARMS;
        order.rotate_left(pair % ARMS.len());
        for arm in order {
            let elapsed_us = match arm {
                TrialArm::Pure => {
                    let started = Instant::now();
                    total_conflicts += trial_pure_batch(&base, &local, &remote, 0);
                    started.elapsed().as_micros() as u64
                }
                TrialArm::SlowControl => {
                    let started = Instant::now();
                    total_conflicts +=
                        trial_pure_batch(&base, &local, &remote, TRIAL_SLOW_SPIN_ITERATIONS);
                    started.elapsed().as_micros() as u64
                }
                TrialArm::Degraded2x => {
                    let started = Instant::now();
                    total_conflicts +=
                        trial_pure_batch(&base, &local, &remote, TRIAL_DEGRADED_SPIN_ITERATIONS);
                    started.elapsed().as_micros() as u64
                }
                TrialArm::Simulate => {
                    let started = Instant::now();
                    let simulation = simulate_plan(&project, &binding, &items, &claims, NOW, None)
                        .expect("trial simulate");
                    // Each simulate mints its own plan id; the
                    // warm-up plan captured above is the one
                    // applied at the end, as in the phase test.
                    assert!(
                        simulation["planId"]
                            .as_str()
                            .is_some_and(|id| !id.is_empty()),
                        "simulate must return a plan id"
                    );
                    started.elapsed().as_micros() as u64
                }
            };
            println!(
                "HDB267_SAMPLE series={series} arm={} pair={} elapsed_us={elapsed_us} ops={}",
                arm.label(),
                pair + 1,
                arm.ops()
            );
            samples.push((arm, elapsed_us));
        }
    }
    assert_eq!(
        total_conflicts,
        3 * TRIAL_PAIRS as u64 * TRIAL_BATCH_OPS,
        "every pure-family batch must find exactly one conflict per op"
    );

    let mut medians: Vec<(TrialArm, u64)> = Vec::new();
    for arm in ARMS {
        let mut values: Vec<u64> = samples
            .iter()
            .filter(|(candidate, _)| candidate.label() == arm.label())
            .map(|(_, elapsed)| *elapsed)
            .collect();
        values.sort_unstable();
        let median = trial_median(&values);
        let (q1, q3) = trial_quartiles(&values);
        println!(
            "HDB267_SUMMARY series={series} arm={} n={} median_us={median} q1_us={q1} \
             q3_us={q3} min_us={} max_us={} ops_per_sample={}",
            arm.label(),
            values.len(),
            values[0],
            values[values.len() - 1],
            arm.ops()
        );
        medians.push((arm, median));
    }

    // Sensitivity, homogeneous side (pure vs degraded_2x: same
    // operation, same trio, same batch): the predeclared signal
    // is median(degraded) >= 1.5x median(pure), so an injected
    // order-2x degradation must fire it in this series.
    let pure_median = medians[0].1;
    let slow_median = medians[1].1;
    let degraded_median = medians[2].1;
    assert!(
        degraded_median * 2 >= pure_median * 3,
        "injected ~2x degradation not detected: degraded median {degraded_median}us must reach 1.5x pure median {pure_median}us"
    );
    // Slow control (10x spin dose of the degraded arm): the
    // trial must also detect the deliberately slow arm, or it
    // cannot distinguish anything.
    assert!(
        slow_median > pure_median * 3,
        "slow control not detected: slow median {slow_median}us must exceed 3x pure median {pure_median}us"
    );

    // One first apply per series (single sample, descriptive):
    // its effect oracle is deterministic, its time is evidence.
    let started = Instant::now();
    let applied = apply_plan(&project, &plan_id, &binding, &[], None, &claims, NOW, None)
        .expect("apply trial plan");
    let apply_us = started.elapsed().as_micros();
    assert_eq!(applied["receipt"]["confirmed"], serde_json::json!(3));
    println!("HDB267_APPLY series={series} elapsed_us={apply_us}");
}
