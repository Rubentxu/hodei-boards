//! Immutable planning views (HDB-115): one snapshot projection
//! shared by `preview_next` and `why`, with checked derivations
//! that refuse a changed actor, source, authority, time or
//! corpus. A view never reserves; confirmation always
//! revalidates against the live authority.

use std::sync::Arc;

use hodei_boards_backlog::claims::{task_revision, ClaimStoreError, FileClaimStore};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{ClaimError, PROVIDER_COMPATIBLE_FILE};
use serde_json::{json, Value};

use super::authority::{local_principal, ClaimAuthority};
use super::explain::{
    collect_core, derive_ranked_and_why_counted, AttemptSnapshot, SnapshotReadCount,
};
use super::explain::{why_report_json, WhyReport};
use super::identity::SourceScope;
use super::metrics::NextInstrumentation;
use super::selection::{next_candidate_json, NextCandidate};

/// Coverage a planning query declares over its corpus (HDB-115).
///
/// The caller declares what it handed in; the view never widens
/// that claim. [`Self::Complete`] is the caller's assertion that
/// the corpus is the whole authoritative visible corpus (the
/// contract of `preview_next` and `why_task`). [`Self::Partial`]
/// declares that the corpus may be a subset, so its explanations
/// and ranking must never be read as covering tasks outside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlanningCoverage {
    /// The corpus is declared to be the whole authoritative
    /// visible corpus of the source.
    Complete,
    /// The corpus may be a subset; only the covered tasks are
    /// explained. Declared on the view, its selections and every
    /// why report derived from it.
    Partial,
}

impl PlanningCoverage {
    /// Whether this coverage claims the whole visible corpus.
    #[must_use]
    pub const fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }
}

pub(crate) fn planning_coverage_json(coverage: PlanningCoverage, covered_tasks: usize) -> Value {
    json!({
        "complete": coverage.is_complete(),
        "coveredTasks": covered_tasks,
    })
}

/// Explains why `task` is or is not next work, over the
/// authoritative corpus. Ordering inputs (priority, impact,
/// ordinal, identifier) and the selected next task ride along so
/// the tie-break can be replayed by any observer.
///
/// The explanation is derived from one [`PlanningView`] built
/// over `authority_tasks` (HDB-115), so on an unchanged base it
/// coincides with `preview_next` over the same inputs in
/// impact, eligibility and reasons. Callers that need `why` and
/// a preview from the same revision even when the live store
/// moves between the two derivations should build one view and
/// derive both from it instead of calling this standalone form
/// and `preview_next` separately.
pub fn why_task(
    project: &ProjectContext,
    task: &Task,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
) -> Result<WhyReport, ClaimStoreError> {
    let view = PlanningView::build(
        project,
        authority_tasks,
        actor,
        now_unix,
        PlanningCoverage::Complete,
    )?;
    view.why(&task.id)
        .cloned()
        .ok_or_else(|| ClaimStoreError::Claim(ClaimError::InvalidInput("task")))
}

/// Change fingerprint of one planning corpus (HDB-115): the
/// project config plus, per task in corpus order, the fields
/// that move eligibility or ordering and the task-file revision
/// observed for this build. FNV-1a over length-prefixed fields;
/// a change-detection fingerprint, not a security hash. Two
/// builds over an unchanged base fingerprint identically, so a
/// checked derivation can refuse a moved corpus instead of
/// serving explanations computed over another one.
fn planning_corpus_fingerprint(
    project: &ProjectContext,
    authority_tasks: &[Task],
    revision_of: &dyn Fn(&Task) -> Option<String>,
) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    let mut field = |value: &str| {
        mix(&(value.len() as u64).to_le_bytes());
        mix(value.as_bytes());
    };
    field(&format!("{:?}", project.config));
    for task in authority_tasks {
        field(&task.id);
        field(&task.title);
        field(&task.status);
        field(task.priority.as_deref().unwrap_or_default());
        field(
            &task
                .ordinal
                .map(|ordinal| ordinal.to_string())
                .unwrap_or_default(),
        );
        field(if task.archived { "archived" } else { "active" });
        for dependency in &task.dependencies {
            field(dependency);
        }
        field("\u{1f}dependencies-end");
        for assignee in &task.assignee {
            field(assignee);
        }
        field("\u{1f}assignees-end");
        field(revision_of(task).as_deref().unwrap_or_default());
    }
    format!("fnv1a64:{hash:016x}:tasks={}", authority_tasks.len())
}

fn planning_view_mismatch(field: &'static str) -> ClaimStoreError {
    ClaimStoreError::Claim(ClaimError::InvalidInput(field))
}

/// One immutable planning projection (HDB-115): the candidates,
/// ranking and why explanations built once from one snapshot of
/// the claim store over one declared corpus, for one actor, one
/// source, one authority and one instant.
///
/// Every derivation from a view (`why`, `next_selection` and the
/// borrowed accessors) reads the same stored reports, so impact,
/// eligibility and reasons coincide by construction even if the
/// live store moves after the build. Derivation performs no
/// store read and clones nothing on the borrowed paths. The
/// view is caller-owned working state, never a shared cache: it
/// is not stored globally, it carries no permission beyond the
/// actor and authority it was built for, and building a new one
/// is the only way to observe newer state. Use the checked
/// derivations when the caller presents fresh inputs, so a
/// changed actor, source, authority, instant or corpus refuses
/// with a typed error instead of being served this view.
/// Deriving unchecked from the borrowed accessors is the pinned
/// -revision contract itself and is documented as such.
///
/// Coverage is the caller's declaration: [`PlanningCoverage::Complete`]
/// over `covered_tasks` tasks, or [`PlanningCoverage::Partial`]
/// when the corpus may be a subset. A partial view declares
/// itself on the view, on every selection and on every why
/// report derived from it.
///
/// A view never reserves and never confirms: `claim_next` (and
/// the claim frontier behind it) always revalidates against the
/// live authority, so an eligible explanation here can still
/// contend at confirmation time.
#[derive(Debug, Clone)]
pub struct PlanningView {
    inner: Arc<PlanningViewInner>,
}

#[derive(Debug, Clone)]
struct PlanningViewInner {
    source: SourceScope,
    actor: Option<String>,
    now_unix: i64,
    provider: String,
    scope_visibility: String,
    coverage: PlanningCoverage,
    covered_tasks: usize,
    corpus_fingerprint: String,
    task_prefix: String,
    selected: Option<NextCandidate>,
    ranked_eligible: Vec<NextCandidate>,
    explanations: Vec<WhyReport>,
}

impl PlanningView {
    /// Builds the view over `authority_tasks` against the
    /// project's local file claim store, expecting one initial
    /// claim-record and task-revision read per task identity
    /// (the same snapshot discipline as `collect_local_candidates`,
    /// HDB-114). `coverage` is the caller's declaration about
    /// the corpus; see [`PlanningCoverage`].
    pub fn build(
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
        coverage: PlanningCoverage,
    ) -> Result<Self, ClaimStoreError> {
        let store = FileClaimStore::for_project(project);
        Self::build_core(
            project,
            authority_tasks,
            actor,
            now_unix,
            coverage,
            None,
            &store,
        )
    }

    /// [`Self::build`] against the selected [`ClaimAuthority`]
    /// instead of the project's local file store. The view
    /// records that authority's declared provider and scope
    /// visibility as its permission identity; a checked
    /// derivation presented with an authority declaring anything
    /// else refuses.
    pub fn build_with_authority(
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
        coverage: PlanningCoverage,
        authority: &dyn ClaimAuthority,
    ) -> Result<Self, ClaimStoreError> {
        Self::build_core(
            project,
            authority_tasks,
            actor,
            now_unix,
            coverage,
            None,
            authority,
        )
    }

    fn build_core(
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
        coverage: PlanningCoverage,
        mut instrumentation: Option<&mut NextInstrumentation>,
        authority: &dyn ClaimAuthority,
    ) -> Result<Self, ClaimStoreError> {
        // Fail fast on an invalid actor before any store read;
        // the stored actor is the validated principal subject
        // the eligibility explanations were computed with.
        let actor_subject = match actor {
            Some(actor) => Some(local_principal(actor)?.subject),
            None => None,
        };
        let snapshot = AttemptSnapshot::build(
            authority_tasks,
            authority,
            SnapshotReadCount::ExplainPath,
            instrumentation.as_deref_mut(),
        )?;
        let corpus_fingerprint = planning_corpus_fingerprint(project, authority_tasks, &|task| {
            snapshot.revisions.get(&task.id).cloned().flatten()
        });
        let candidates = collect_core(
            project,
            authority_tasks,
            actor,
            now_unix,
            instrumentation.as_deref_mut(),
            authority,
            Some(&snapshot),
            SnapshotReadCount::ExplainPath,
        )?;
        let covered_tasks = authority_tasks.len();
        let (selected, ranked_eligible, explanations) = derive_ranked_and_why_counted(
            candidates,
            coverage,
            covered_tasks,
            instrumentation.as_deref_mut(),
        );
        Ok(Self {
            inner: Arc::new(PlanningViewInner {
                source: SourceScope::from_project(project),
                actor: actor_subject,
                now_unix,
                provider: authority.provider().to_string(),
                scope_visibility: authority.scope_visibility().to_string(),
                coverage,
                covered_tasks,
                corpus_fingerprint,
                task_prefix: project
                    .config
                    .task_prefix
                    .clone()
                    .unwrap_or_else(|| "task".to_string()),
                selected,
                ranked_eligible,
                explanations,
            }),
        })
    }

    /// Source this view was built for.
    #[must_use]
    pub fn source(&self) -> &SourceScope {
        &self.inner.source
    }

    /// Validated actor subject this view was built for, when one
    /// was presented.
    #[must_use]
    pub fn actor(&self) -> Option<&str> {
        self.inner.actor.as_deref()
    }

    /// Instant the view's explanations were computed at.
    #[must_use]
    pub fn now_unix(&self) -> i64 {
        self.inner.now_unix
    }

    /// Provider of the authority this view was built against.
    #[must_use]
    pub fn provider(&self) -> &str {
        &self.inner.provider
    }

    /// Declared scope visibility of the building authority.
    #[must_use]
    pub fn scope_visibility(&self) -> &str {
        &self.inner.scope_visibility
    }

    /// Coverage declared for this view's corpus.
    #[must_use]
    pub fn coverage(&self) -> PlanningCoverage {
        self.inner.coverage
    }

    /// Tasks the building corpus covered.
    #[must_use]
    pub fn covered_tasks(&self) -> usize {
        self.inner.covered_tasks
    }

    /// Whether this view declares complete coverage.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.inner.coverage.is_complete()
    }

    /// Change fingerprint of the corpus this view was built over.
    #[must_use]
    pub fn corpus_fingerprint(&self) -> &str {
        &self.inner.corpus_fingerprint
    }

    /// First eligible candidate of this view, when one exists.
    #[must_use]
    pub fn selected(&self) -> Option<&NextCandidate> {
        self.inner.selected.as_ref()
    }

    /// Every eligible candidate of this view in delivery order.
    #[must_use]
    pub fn ranked_eligible(&self) -> &[NextCandidate] {
        &self.inner.ranked_eligible
    }

    /// Why explanation per covered task, eligible first.
    #[must_use]
    pub fn explanations(&self) -> &[WhyReport] {
        &self.inner.explanations
    }

    /// Why explanation of this view for `task_id`, resolved with
    /// the shared identifier equality of the building project.
    /// Pure lookup over the stored reports: no store access.
    #[must_use]
    pub fn why(&self, task_id: &str) -> Option<&WhyReport> {
        self.inner
            .explanations
            .iter()
            .find(|report| task::task_ids_equal(&report.task_id, task_id, &self.inner.task_prefix))
    }

    /// Owned selection of this view: the ranked eligible set and
    /// the explanations, cloned out of the shared projection.
    #[must_use]
    pub fn next_selection(&self) -> NextSelection {
        NextSelection {
            selected: self.inner.selected.clone(),
            ranked_eligible: self.inner.ranked_eligible.clone(),
            explanations: self.inner.explanations.clone(),
            coverage: self.inner.coverage,
            covered_tasks: self.inner.covered_tasks,
        }
    }

    fn into_next_selection(self) -> NextSelection {
        match Arc::try_unwrap(self.inner) {
            Ok(inner) => NextSelection {
                selected: inner.selected,
                ranked_eligible: inner.ranked_eligible,
                explanations: inner.explanations,
                coverage: inner.coverage,
                covered_tasks: inner.covered_tasks,
            },
            Err(shared) => NextSelection {
                selected: shared.selected.clone(),
                ranked_eligible: shared.ranked_eligible.clone(),
                explanations: shared.explanations.clone(),
                coverage: shared.coverage,
                covered_tasks: shared.covered_tasks,
            },
        }
    }

    /// Refuses when the presented inputs are not the identity
    /// this view was built for. Validation fingerprints the
    /// presented corpus afresh (task-file revisions included)
    /// but never reads the claim store: freshness of the store
    /// is exactly what building a new view is for.
    fn validate(
        &self,
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
        provider: &str,
        scope_visibility: &str,
    ) -> Result<(), ClaimStoreError> {
        if SourceScope::from_project(project) != self.inner.source {
            return Err(planning_view_mismatch(
                "planning view source changed; build a new planning view",
            ));
        }
        let presented_actor = match actor {
            Some(actor) => Some(local_principal(actor)?.subject),
            None => None,
        };
        if presented_actor != self.inner.actor {
            return Err(planning_view_mismatch(
                "planning view actor changed; build a new planning view",
            ));
        }
        if provider != self.inner.provider || scope_visibility != self.inner.scope_visibility {
            return Err(planning_view_mismatch(
                "planning view permissions changed; build a new planning view",
            ));
        }
        if now_unix != self.inner.now_unix {
            return Err(planning_view_mismatch(
                "planning view time changed; build a new planning view",
            ));
        }
        let fingerprint =
            planning_corpus_fingerprint(project, authority_tasks, &|task| task_revision(task));
        if fingerprint != self.inner.corpus_fingerprint {
            return Err(planning_view_mismatch(
                "planning view corpus changed; build a new planning view",
            ));
        }
        Ok(())
    }

    fn validate_file(
        &self,
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
    ) -> Result<(), ClaimStoreError> {
        let store = FileClaimStore::for_project(project);
        self.validate(
            project,
            authority_tasks,
            actor,
            now_unix,
            PROVIDER_COMPATIBLE_FILE,
            store.scope_visibility(),
        )
    }

    /// [`Self::why`] after refusing any presented input that
    /// differs from this view's identity (actor, source,
    /// permissions, time or corpus). A matching presentation
    /// serves the stored explanation without touching the store.
    pub fn why_checked(
        &self,
        project: &ProjectContext,
        task: &Task,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
    ) -> Result<WhyReport, ClaimStoreError> {
        self.validate_file(project, authority_tasks, actor, now_unix)?;
        self.why(&task.id)
            .cloned()
            .ok_or_else(|| ClaimStoreError::Claim(ClaimError::InvalidInput("task")))
    }

    /// [`Self::why_checked`] presenting `authority` as the
    /// permission identity instead of the local file store.
    pub fn why_checked_with_authority(
        &self,
        project: &ProjectContext,
        task: &Task,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
        authority: &dyn ClaimAuthority,
    ) -> Result<WhyReport, ClaimStoreError> {
        self.validate(
            project,
            authority_tasks,
            actor,
            now_unix,
            authority.provider(),
            authority.scope_visibility(),
        )?;
        self.why(&task.id)
            .cloned()
            .ok_or_else(|| ClaimStoreError::Claim(ClaimError::InvalidInput("task")))
    }

    /// Owned [`NextSelection`] of this view after refusing any
    /// presented input that differs from this view's identity.
    pub fn preview_checked(
        &self,
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
    ) -> Result<NextSelection, ClaimStoreError> {
        self.validate_file(project, authority_tasks, actor, now_unix)?;
        Ok(self.next_selection())
    }

    /// [`Self::preview_checked`] presenting `authority` as the
    /// permission identity instead of the local file store.
    pub fn preview_checked_with_authority(
        &self,
        project: &ProjectContext,
        authority_tasks: &[Task],
        actor: Option<&str>,
        now_unix: i64,
        authority: &dyn ClaimAuthority,
    ) -> Result<NextSelection, ClaimStoreError> {
        self.validate(
            project,
            authority_tasks,
            actor,
            now_unix,
            authority.provider(),
            authority.scope_visibility(),
        )?;
        Ok(self.next_selection())
    }
}

/// Read-only next-work selection: the ranked eligible candidates
/// plus one why explanation per authority task. Selecting never
/// writes a claim; `suggestionDoesNotReserve` stays true.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NextSelection {
    /// First eligible candidate, when one exists.
    pub selected: Option<NextCandidate>,
    /// Every eligible candidate in delivery order.
    pub ranked_eligible: Vec<NextCandidate>,
    /// Why explanation per authority task, eligible first.
    pub explanations: Vec<WhyReport>,
    /// Coverage declared by the building query (HDB-115).
    pub coverage: PlanningCoverage,
    /// Tasks the building corpus covered.
    pub covered_tasks: usize,
}

/// Previews the next task without reserving anything, over one
/// [`PlanningView`] built from `authority_tasks` declared
/// [`PlanningCoverage::Complete`] (HDB-115): the selection and
/// its why explanations are derived once from the same snapshot,
/// with no cloned candidate set.
pub fn preview_next(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
) -> Result<NextSelection, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    preview_next_core(project, authority_tasks, actor, now_unix, None, &store)
}

/// [`preview_next`] accumulating every sub-phase count and timing
/// into `instrumentation`. Selection is identical to the plain
/// variant on identical inputs (HDB-111).
pub fn preview_next_with_instrumentation(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    instrumentation: &mut NextInstrumentation,
) -> Result<NextSelection, ClaimStoreError> {
    let store = FileClaimStore::for_project(project);
    preview_next_core(
        project,
        authority_tasks,
        actor,
        now_unix,
        Some(instrumentation),
        &store,
    )
}

fn preview_next_core(
    project: &ProjectContext,
    authority_tasks: &[Task],
    actor: Option<&str>,
    now_unix: i64,
    instrumentation: Option<&mut NextInstrumentation>,
    authority: &dyn ClaimAuthority,
) -> Result<NextSelection, ClaimStoreError> {
    // One shared immutable projection for the selection and its
    // explanations (HDB-115): no candidate clone for ranking, no
    // second ranking inside the why builder, and the owned
    // selection moves out of the just-built view without cloning.
    let view = PlanningView::build_core(
        project,
        authority_tasks,
        actor,
        now_unix,
        PlanningCoverage::Complete,
        instrumentation,
        authority,
    )?;
    Ok(view.into_next_selection())
}

/// JSON form of a read-only next selection. `reserved` is always
/// false here: previewing selects, it never reserves.
#[must_use]
pub fn next_selection_json(selection: &NextSelection) -> Value {
    json!({
        "outcome": if selection.selected.is_some() { "suggested" } else { "no-work" },
        "reserved": false,
        "suggestionDoesNotReserve": true,
        "selected": selection.selected.as_ref().map(next_candidate_json),
        "coverage": planning_coverage_json(selection.coverage, selection.covered_tasks),
        "rankedEligible": selection.ranked_eligible.iter().map(next_candidate_json).collect::<Vec<_>>(),
        "explanations": selection.explanations.iter().map(why_report_json).collect::<Vec<_>>(),
    })
}
