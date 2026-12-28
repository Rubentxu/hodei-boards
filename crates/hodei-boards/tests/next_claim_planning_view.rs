//! HDB-115 [Boards][R2-DT-13] integration: `why` and
//! `preview_next` derive from one shared immutable planning
//! projection ([`PlanningView`]), so on the same base they
//! coincide in impact, eligibility and reasons even when the
//! live claim store moves between the two derivations. A
//! changed actor, source, authority permissions, instant or
//! corpus refuses checked derivations instead of serving a
//! foreign view, a partial corpus declares its coverage, and
//! confirmation still decides against the live authority.
//!
//! Physical evidence comes from a counting [`ClaimAuthority`]
//! over the real file store: building the view reads each
//! identity once, and every derivation from the built view
//! reads nothing.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::task_claims::{
    build_why_reports, claim_next, claim_task, collect_local_candidates, next_selection_json,
    preview_next, preview_next_with_instrumentation, render_why_plain, why_report_json, why_task,
    ClaimAuthority, NextClaimOutcome, NextInstrumentation, PlanningCoverage, PlanningView,
};
use hodei_boards_backlog::claims::{ClaimStoreError, FileClaimStore};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{load_all_tasks, Task};
use hodei_boards_core::{ClaimError, ClaimRecord, ClaimRequest, PROVIDER_COMPATIBLE_FILE};
use serde_json::json;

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
        "hodei-boards-hdb115-{tag}-{}-{nanos}-{counter}",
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
        "\"project_name\": \"Planning View Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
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

/// Five-task corpus: TASK-2 (high, one dependent) ranks first,
/// then TASK-3/TASK-4 (medium, by identifier), then TASK-1
/// (low); TASK-5 is blocked by TASK-2.
fn planning_project(tag: &str) -> (PathBuf, ProjectContext, Vec<Task>) {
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

fn task_in<'a>(tasks: &'a [Task], task_id: &str) -> &'a Task {
    tasks
        .iter()
        .find(|task| task.id == task_id)
        .unwrap_or_else(|| panic!("{task_id} in corpus"))
}

/// Counting authority over the real file store: every trait-level
/// `current()` read is counted per scope, so view derivation
/// doing zero reads is physical evidence, not inference.
struct CountingAuthority {
    inner: FileClaimStore,
    reads: RefCell<BTreeMap<String, u64>>,
}

impl CountingAuthority {
    fn new(inner: FileClaimStore) -> Self {
        Self {
            inner,
            reads: RefCell::new(BTreeMap::new()),
        }
    }

    fn reads_for(&self, scope: &str) -> u64 {
        self.reads.borrow().get(scope).copied().unwrap_or(0)
    }

    fn total_reads(&self) -> u64 {
        self.reads.borrow().values().sum()
    }

    fn reset_reads(&self) {
        self.reads.borrow_mut().clear();
    }
}

impl ClaimAuthority for CountingAuthority {
    fn current(&self, scope: &str) -> Result<Option<ClaimRecord>, ClaimStoreError> {
        *self
            .reads
            .borrow_mut()
            .entry(scope.to_string())
            .or_default() += 1;
        self.inner.current(scope)
    }

    fn claim(&self, request: ClaimRequest) -> Result<ClaimRecord, ClaimStoreError> {
        self.inner.claim(request)
    }

    fn scope_visibility(&self) -> &'static str {
        self.inner.scope_visibility()
    }

    fn provider(&self) -> &'static str {
        PROVIDER_COMPATIBLE_FILE
    }
}

/// Authority declaring a foreign permission identity over the
/// same store, for the changed-permissions refusal.
struct ForeignAuthority {
    inner: FileClaimStore,
}

impl ClaimAuthority for ForeignAuthority {
    fn current(&self, scope: &str) -> Result<Option<ClaimRecord>, ClaimStoreError> {
        self.inner.current(scope)
    }

    fn claim(&self, request: ClaimRequest) -> Result<ClaimRecord, ClaimStoreError> {
        self.inner.claim(request)
    }

    fn scope_visibility(&self) -> &'static str {
        "shared-service"
    }

    fn provider(&self) -> &'static str {
        "foreign-provider"
    }
}

fn mismatch_field(error: &ClaimStoreError) -> &str {
    match error {
        ClaimStoreError::Claim(ClaimError::InvalidInput(field)) => field,
        other => panic!("expected typed planning-view mismatch, got {other:?}"),
    }
}

/// Criterion 1 on an unchanged base: the view's why, the view's
/// preview and the legacy standalone calls coincide in impact,
/// eligibility, ranking and reasons.
#[test]
fn view_why_and_preview_coincide_on_same_base() {
    let (_root, project, tasks) = planning_project("coincide");
    let view = PlanningView::build(
        &project,
        &tasks,
        Some("alice"),
        NOW,
        PlanningCoverage::Complete,
    )
    .expect("build view");

    assert_eq!(
        view.selected().map(|candidate| candidate.task_id.as_str()),
        Some("TASK-2")
    );
    let ranked: Vec<&str> = view
        .ranked_eligible()
        .iter()
        .map(|candidate| candidate.task_id.as_str())
        .collect();
    assert_eq!(ranked, ["TASK-2", "TASK-3", "TASK-4", "TASK-1"]);
    assert_eq!(view.explanations().len(), 5);

    // Every why derivation is the stored explanation itself:
    // same eligibility report, impact and tie-break keys.
    for explanation in view.explanations() {
        let why = view
            .why(&explanation.task_id)
            .expect("why for covered task");
        assert_eq!(why, explanation);
        assert_eq!(why.eligibility, explanation.eligibility);
        assert_eq!(why.dependents_count, explanation.dependents_count);
        assert_eq!(why.tie_break_keys, explanation.tie_break_keys);
        if let Some(candidate) = view
            .ranked_eligible()
            .iter()
            .find(|candidate| candidate.task_id == explanation.task_id)
        {
            assert_eq!(candidate.eligibility, explanation.eligibility);
            assert_eq!(candidate.dependents_count, explanation.dependents_count);
            assert_eq!(
                candidate.priority_rank, explanation.priority_rank,
                "priority rank shared for {}",
                explanation.task_id
            );
        }
    }

    // The blocked task carries its exact reasons; the impact
    // sits on its blocker (TASK-2 has TASK-5 depending on it).
    let blocked = view.why("TASK-5").expect("TASK-5 why");
    assert!(!blocked.eligible);
    assert_eq!(blocked.dependents_count, 0);
    assert_eq!(view.why("TASK-2").expect("TASK-2 why").dependents_count, 1);
    assert_eq!(
        view.selected().expect("selected").dependents_count,
        1,
        "preview impact coincides with why impact"
    );
    assert_eq!(
        blocked.eligibility.visible_blocking_dependencies,
        ["TASK-2"]
    );
    assert!(
        blocked
            .eligibility
            .reasons
            .iter()
            .any(|reason| reason == "blocked-by-dependencies"),
        "{:?}",
        blocked.eligibility.reasons
    );
    assert_eq!(blocked.tie_break_keys[0], "eligible=false");
    assert_eq!(
        blocked.selected_next_task_id.as_deref(),
        Some("TASK-2"),
        "why names the same selection the preview makes"
    );

    // The owned selection of the view is the same projection.
    let selection = view.next_selection();
    assert_eq!(selection.explanations, view.explanations().to_vec());
    assert_eq!(selection.ranked_eligible, view.ranked_eligible().to_vec());
    assert_eq!(selection.selected.as_ref(), view.selected());

    // Legacy standalone paths over the same unchanged base land
    // on identical reports.
    let legacy_why = why_task(
        &project,
        task_in(&tasks, "TASK-5"),
        &tasks,
        Some("alice"),
        NOW,
    )
    .expect("legacy why");
    assert_eq!(&legacy_why, blocked);
    let legacy_preview =
        preview_next(&project, &tasks, Some("alice"), NOW).expect("legacy preview");
    assert_eq!(legacy_preview.explanations, view.explanations().to_vec());
    assert_eq!(legacy_preview.selected, view.selected().cloned());
}

/// Criterion 1 under a controlled concurrent change: a claim
/// landing after the view build cannot split the view's why
/// from its preview, derivations read the store zero times,
/// and a fresh build is what reflects the new holder.
#[test]
fn pinned_view_coincides_despite_intervening_claim_and_derivations_read_nothing() {
    let (_root, project, tasks) = planning_project("pinned");
    let authority = CountingAuthority::new(FileClaimStore::for_project(&project));
    let view = PlanningView::build_with_authority(
        &project,
        &tasks,
        Some("alice"),
        NOW,
        PlanningCoverage::Complete,
        &authority,
    )
    .expect("build view");

    for task in &tasks {
        assert_eq!(
            authority.reads_for(&task.id),
            1,
            "build reads identity {} once",
            task.id
        );
    }
    authority.reset_reads();

    // Bob reserves the top task between build and derivations.
    claim_task(&project, task_in(&tasks, "TASK-2"), "bob", TTL, NOW).expect("bob claims");

    let why = view.why("TASK-2").expect("pinned why");
    let selection = view.next_selection();
    let expl = selection
        .explanations
        .iter()
        .find(|entry| entry.task_id == "TASK-2")
        .expect("pinned explanation");
    assert_eq!(why, expl, "why and preview stay on the pinned revision");
    assert!(
        why.eligible,
        "pinned view still explains the pre-claim base"
    );
    assert!(
        !why.eligibility
            .reasons
            .iter()
            .any(|reason| reason == "held-by-other"),
        "{:?}",
        why.eligibility.reasons
    );
    assert_eq!(
        selection.selected.as_ref().map(|c| c.task_id.as_str()),
        Some("TASK-2")
    );
    assert_eq!(
        authority.total_reads(),
        0,
        "deriving from the built view performs no store read"
    );

    // Checked derivations with the same identity also serve the
    // pinned revision without reading the store.
    let checked = view
        .preview_checked_with_authority(&project, &tasks, Some("alice"), NOW, &authority)
        .expect("checked preview on same identity");
    assert_eq!(checked.explanations, selection.explanations);
    assert_eq!(authority.total_reads(), 0);

    // A fresh build (and the legacy paths) reflect bob's claim.
    let fresh_preview = preview_next(&project, &tasks, Some("alice"), NOW).expect("fresh preview");
    let fresh_expl = fresh_preview
        .explanations
        .iter()
        .find(|entry| entry.task_id == "TASK-2")
        .expect("fresh explanation");
    assert!(!fresh_expl.eligible);
    assert!(
        fresh_expl
            .eligibility
            .reasons
            .iter()
            .any(|reason| reason == "held-by-other"),
        "{:?}",
        fresh_expl.eligibility.reasons
    );
    assert_eq!(
        fresh_preview.selected.as_ref().map(|c| c.task_id.as_str()),
        Some("TASK-3")
    );
    let fresh_why = why_task(
        &project,
        task_in(&tasks, "TASK-2"),
        &tasks,
        Some("alice"),
        NOW,
    )
    .expect("fresh why");
    assert_eq!(&fresh_why, fresh_expl);
}

/// Criterion 2: a changed actor, source, authority permissions,
/// instant or corpus refuses checked derivations with a typed
/// mismatch demanding a new view; an identical presentation
/// (including untrimmed actor spelling of the same subject)
/// serves the stored projection.
#[test]
fn actor_source_permissions_time_and_corpus_changes_require_new_view() {
    let (_root, project, tasks) = planning_project("identity");
    let (_other_root, other_project, other_tasks) = planning_project("identity-other");
    let view = PlanningView::build(
        &project,
        &tasks,
        Some("alice"),
        NOW,
        PlanningCoverage::Complete,
    )
    .expect("build view");
    let task2 = task_in(&tasks, "TASK-2");

    // Identical identity serves, trimmed spelling included.
    let checked = view
        .why_checked(&project, task2, &tasks, Some("alice"), NOW)
        .expect("same identity why");
    assert_eq!(&checked, view.why("TASK-2").expect("pinned why"));
    let checked_trimmed = view
        .why_checked(&project, task2, &tasks, Some("  alice  "), NOW)
        .expect("same validated subject why");
    assert_eq!(checked_trimmed, checked);
    assert!(view
        .preview_checked(&project, &tasks, Some("alice"), NOW)
        .is_ok());

    // Actor change (different principal, and anonymous).
    for presented in [Some("bob"), None] {
        let error = view
            .why_checked(&project, task2, &tasks, presented, NOW)
            .expect_err("actor change must refuse");
        assert!(
            mismatch_field(&error).contains("actor"),
            "actor mismatch field: {}",
            mismatch_field(&error)
        );
        assert!(
            error.to_string().contains("build a new planning view"),
            "{error}"
        );
        let error = view
            .preview_checked(&project, &tasks, presented, NOW)
            .expect_err("actor change must refuse preview");
        assert!(mismatch_field(&error).contains("actor"), "{error}");
    }

    // Source change: same corpus shape, other project identity.
    let error = view
        .why_checked(
            &other_project,
            task_in(&other_tasks, "TASK-2"),
            &other_tasks,
            Some("alice"),
            NOW,
        )
        .expect_err("source change must refuse");
    assert!(
        mismatch_field(&error).contains("source"),
        "source mismatch field: {}",
        mismatch_field(&error)
    );

    // Permission change: an authority declaring another provider
    // and visibility over the same store.
    let foreign = ForeignAuthority {
        inner: FileClaimStore::for_project(&project),
    };
    let error = view
        .preview_checked_with_authority(&project, &tasks, Some("alice"), NOW, &foreign)
        .expect_err("permission change must refuse");
    assert!(
        mismatch_field(&error).contains("permissions"),
        "permissions mismatch field: {}",
        mismatch_field(&error)
    );
    let error = view
        .why_checked_with_authority(&project, task2, &tasks, Some("alice"), NOW, &foreign)
        .expect_err("permission change must refuse why");
    assert!(mismatch_field(&error).contains("permissions"), "{error}");

    // Instant change.
    let error = view
        .preview_checked(&project, &tasks, Some("alice"), NOW + 1)
        .expect_err("time change must refuse");
    assert!(mismatch_field(&error).contains("time"), "{error}");

    // Corpus change: a moved field, and a subset corpus.
    let mut moved = tasks.clone();
    for task in &mut moved {
        if task.id == "TASK-2" {
            task.priority = Some("low".to_string());
        }
    }
    let error = view
        .preview_checked(&project, &moved, Some("alice"), NOW)
        .expect_err("corpus change must refuse");
    assert!(mismatch_field(&error).contains("corpus"), "{error}");
    let error = view
        .preview_checked(&project, &tasks[..2], Some("alice"), NOW)
        .expect_err("subset corpus must refuse");
    assert!(mismatch_field(&error).contains("corpus"), "{error}");

    // The fingerprint itself: stable over the unchanged base,
    // different over the moved corpus.
    let rebuilt = PlanningView::build(
        &project,
        &tasks,
        Some("alice"),
        NOW,
        PlanningCoverage::Complete,
    )
    .expect("rebuild view");
    assert_eq!(rebuilt.corpus_fingerprint(), view.corpus_fingerprint());
    let moved_view = PlanningView::build(
        &project,
        &moved,
        Some("alice"),
        NOW,
        PlanningCoverage::Complete,
    )
    .expect("moved view");
    assert_ne!(moved_view.corpus_fingerprint(), view.corpus_fingerprint());
}

/// Criterion 2 (coverage): a partial view declares itself on
/// the view, its selection, its why reports, their JSON and
/// plain rendering; the complete and legacy paths declare
/// complete. The pure why builder never claims completeness
/// for a candidate set whose universe it cannot see.
#[test]
fn partial_view_declares_coverage_everywhere() {
    let (_root, project, tasks) = planning_project("coverage");
    let subset: Vec<Task> = tasks
        .iter()
        .filter(|task| matches!(task.id.as_str(), "TASK-1" | "TASK-2"))
        .cloned()
        .collect();
    assert_eq!(subset.len(), 2);

    let view = PlanningView::build(
        &project,
        &subset,
        Some("alice"),
        NOW,
        PlanningCoverage::Partial,
    )
    .expect("build partial view");
    assert_eq!(view.coverage(), PlanningCoverage::Partial);
    assert!(!view.is_complete());
    assert_eq!(view.covered_tasks(), 2);
    assert_eq!(view.explanations().len(), 2);

    let why = view.why("TASK-2").expect("covered why");
    assert_eq!(why.coverage, PlanningCoverage::Partial);
    assert_eq!(why.covered_tasks, 2);
    assert!(view.why("TASK-5").is_none(), "uncovered task has no why");

    let selection = view.next_selection();
    assert_eq!(selection.coverage, PlanningCoverage::Partial);
    assert_eq!(selection.covered_tasks, 2);
    let selection_json = next_selection_json(&selection);
    assert_eq!(
        selection_json["coverage"],
        json!({"complete": false, "coveredTasks": 2}),
        "{selection_json}"
    );
    let why_json = why_report_json(why);
    assert_eq!(
        why_json["coverage"],
        json!({"complete": false, "coveredTasks": 2}),
        "{why_json}"
    );
    let plain = render_why_plain(why);
    assert!(
        plain.contains("Coverage: partial over 2 covered tasks (not the whole visible corpus)"),
        "{plain}"
    );

    // Complete declarations on the complete view and the legacy
    // preview path.
    let complete = PlanningView::build(
        &project,
        &tasks,
        Some("alice"),
        NOW,
        PlanningCoverage::Complete,
    )
    .expect("build complete view");
    assert!(complete.is_complete());
    assert_eq!(complete.covered_tasks(), 5);
    let complete_why = complete.why("TASK-2").expect("complete why");
    assert_eq!(complete_why.coverage, PlanningCoverage::Complete);
    assert_eq!(complete_why.covered_tasks, 5);
    assert!(
        render_why_plain(complete_why).contains("Coverage: complete over 5 tasks"),
        "{}",
        render_why_plain(complete_why)
    );
    let legacy = preview_next(&project, &tasks, Some("alice"), NOW).expect("legacy preview");
    assert_eq!(legacy.coverage, PlanningCoverage::Complete);
    assert_eq!(legacy.covered_tasks, 5);
    assert_eq!(
        next_selection_json(&legacy)["coverage"],
        json!({"complete": true, "coveredTasks": 5})
    );

    // The pure builder stamps partial coverage over exactly the
    // candidates it received: it cannot see their universe.
    let candidates =
        collect_local_candidates(&project, &tasks, Some("alice"), NOW).expect("collect candidates");
    let pure = build_why_reports(candidates);
    assert!(pure.iter().all(|report| {
        report.coverage == PlanningCoverage::Partial && report.covered_tasks == 5
    }));
}

/// Criterion 3 (confirmation contract): a pinned eligible
/// explanation is not an authorization. After bob takes the
/// pinned selection live, `claim_next` still confirms against
/// the live authority and delivers the next task instead.
#[test]
fn pinned_view_is_not_authorization_live_confirmation_decides() {
    let (_root, project, tasks) = planning_project("confirm");
    let view = PlanningView::build(
        &project,
        &tasks,
        Some("alice"),
        NOW,
        PlanningCoverage::Complete,
    )
    .expect("build view");
    assert_eq!(
        view.selected().map(|c| c.task_id.as_str()),
        Some("TASK-2"),
        "pinned selection before the live change"
    );

    claim_task(&project, task_in(&tasks, "TASK-2"), "bob", TTL, NOW).expect("bob claims");

    let outcome = claim_next(&project, &tasks, "alice", TTL, NOW, 8_192).expect("claim next");
    match &outcome {
        NextClaimOutcome::Claimed {
            record, candidate, ..
        } => {
            assert_eq!(
                record.scope, "TASK-3",
                "live authority decides, not the pinned view"
            );
            assert_eq!(candidate.task_id, "TASK-3");
        }
        other => panic!("expected claimed TASK-3, got {other:?}"),
    }

    // The view itself is immutable: it still explains TASK-2 as
    // eligible at its pinned revision.
    assert!(view.why("TASK-2").expect("pinned why").eligible);
}

/// Instrumentation parity for the shared projection: the
/// instrumented preview (view-backed) returns the view's
/// selection and counts one snapshot read per identity.
#[test]
fn instrumented_preview_matches_view_and_counts_snapshot_reads() {
    let (_root, project, tasks) = planning_project("instrumented");
    let view = PlanningView::build(
        &project,
        &tasks,
        Some("alice"),
        NOW,
        PlanningCoverage::Complete,
    )
    .expect("build view");

    let mut instr = NextInstrumentation::default();
    let instrumented =
        preview_next_with_instrumentation(&project, &tasks, Some("alice"), NOW, &mut instr)
            .expect("instrumented preview");
    assert_eq!(instrumented, view.next_selection());
    assert_eq!(instr.explain_calls, 5);
    assert_eq!(instr.claim_reads, 5);
    assert_eq!(instr.task_revision_calls, 5);
    assert_eq!(instr.reused_claim_reads, 5);
    assert_eq!(instr.reused_task_revision_reads, 5);
    assert_eq!(instr.candidates_built, 5);
    assert!(instr.rank_comparisons > 0, "{instr:?}");
    assert!(instr.why_rank_scan_visits > 0, "{instr:?}");
}
