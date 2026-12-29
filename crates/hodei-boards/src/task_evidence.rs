//! Local-profile evidence use cases shared by CLI, MCP and the
//! local API (HDB-31 / AG-03).
//!
//! Every surface funnels evidence writes through these functions so
//! there is exactly one derivation implementation. None of them
//! mutates the task file or its status: recording evidence, claims,
//! evaluations and acceptances never closes or reopens a task (AC4).
//! The acceptor of an acceptance is the explicitly declared local
//! actor; an assignee, execution session or claim reference never
//! substitutes it (AC7).

use hodei_boards_backlog::evidence::{
    criterion_at, current_criteria, execute_command, mint_record_id, report_for,
    report_for_with_freshness, report_with, report_with_freshness, EvidenceStoreError,
    FileEvidenceStore,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{
    criterion_identity, EvaluationVerdict, EvidenceError, EvidenceExport, EvidenceRecord,
    EvidenceReport, ExecutionResult, FreshnessRequirement, KnowledgeClass, RecordKind,
    RecordOrigin, VerifiedPrincipal, EVIDENCE_SCHEMA_VERSION,
};

/// Selector for the criterion a record binds to: by current
/// presentation index or by observed-text hash. Both resolve
/// against the task text observed *now*; the number is only a
/// lookup key at recording time, never the stored identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CriterionSelector {
    /// 1-based presentation number in the current text.
    Index(u32),
    /// Observed-text identity (SHA-256 hex).
    Hash(String),
}

fn resolve_criterion(
    task: &Task,
    selector: &CriterionSelector,
) -> Result<(String, String, u32), EvidenceStoreError> {
    match selector {
        CriterionSelector::Index(index) => criterion_at(task, *index)
            .map(|(hash, text)| (hash, text, *index))
            .ok_or_else(|| {
                EvidenceStoreError::Evidence(EvidenceError::InvalidField("criterionIndex"))
            }),
        CriterionSelector::Hash(hash) => current_criteria(task)
            .into_iter()
            .find(|criterion| criterion_identity(&criterion.text) == *hash)
            .map(|criterion| {
                (
                    criterion_identity(&criterion.text),
                    criterion.text.clone(),
                    criterion.index,
                )
            })
            .ok_or_else(|| {
                EvidenceStoreError::Evidence(EvidenceError::InvalidField("criterionHash"))
            }),
    }
}

/// Builds the shared skeleton of a record bound to one criterion.
#[allow(clippy::too_many_arguments)]
fn base_record(
    task: &Task,
    kind: RecordKind,
    selector: &CriterionSelector,
    producer: &str,
    method: &str,
    knowledge_class: KnowledgeClass,
    recorded_at: i64,
) -> Result<EvidenceRecord, EvidenceStoreError> {
    let (hash, text, index) = resolve_criterion(task, selector)?;
    Ok(EvidenceRecord {
        version: EVIDENCE_SCHEMA_VERSION,
        id: String::new(),
        kind,
        task_id: task.id.clone(),
        source_id: None,
        task_revision: hodei_boards_backlog::claims::task_revision(task),
        criterion_hash: hash,
        criterion_text: text,
        criterion_index: Some(index),
        code_revision: None,
        producer: producer.trim().to_string(),
        method: method.trim().to_string(),
        knowledge_class,
        result: None,
        verdict: None,
        command: None,
        exit_code: None,
        artifacts: Vec::new(),
        references: Vec::new(),
        scope: None,
        policy: None,
        target_status: None,
        acceptor: None,
        canonical_receipt: None,
        origin: RecordOrigin::Local,
        recorded_at,
        note: None,
    })
}

fn finish(
    project: &ProjectContext,
    mut record: EvidenceRecord,
) -> Result<EvidenceRecord, EvidenceStoreError> {
    let store = FileEvidenceStore::for_project(project);
    let existing = store.load(&record.task_id)?.len();
    record.id = mint_record_id(&record, existing, existing);
    store.append(record)
}

/// Inputs for adding one support record.
#[derive(Debug, Clone)]
pub struct AddSupportInput {
    /// Criterion selector resolved against the current text.
    pub criterion: CriterionSelector,
    /// Producer identity string (a person, tool or runner name).
    pub producer: String,
    /// How the support was produced.
    pub method: String,
    /// Declared knowledge for non-executing records. `Observed` is
    /// reserved for the executing path and refused here.
    pub knowledge_class: KnowledgeClass,
    /// Declared result for non-executing records.
    pub result: Option<ExecutionResult>,
    /// Command to execute for real in the project root. When set,
    /// the result and knowledge come from the execution itself.
    pub run_command: Option<String>,
    /// Code revision the support speaks about, when declared.
    pub code_revision: Option<String>,
    /// Artifact locators the support points at (never copied).
    pub artifacts: Vec<String>,
    /// Optional producer note.
    pub note: Option<String>,
    /// Recording instant, Unix seconds.
    pub recorded_at: i64,
}

/// Adds one support record. With `run_command`, the command really
/// executes (project root as cwd) and the record carries
/// `observed` knowledge with the process exit code; a declared
/// result without execution can never claim that (AC1/AC3).
pub fn add_support(
    project: &ProjectContext,
    task: &Task,
    input: AddSupportInput,
) -> Result<EvidenceRecord, EvidenceStoreError> {
    let (knowledge, result, command, exit_code) = if let Some(command) = &input.run_command {
        let (code, executed_result) = execute_command(&project.root, command);
        (
            KnowledgeClass::Observed,
            Some(executed_result),
            Some(command.clone()),
            Some(code),
        )
    } else {
        if input.knowledge_class == KnowledgeClass::Observed {
            return Err(EvidenceError::InvalidField("knowledgeClass").into());
        }
        let Some(result) = input.result else {
            return Err(EvidenceError::InvalidField("result").into());
        };
        (input.knowledge_class, Some(result), None, None)
    };
    let mut record = base_record(
        task,
        RecordKind::Support,
        &input.criterion,
        &input.producer,
        &input.method,
        knowledge,
        input.recorded_at,
    )?;
    record.result = result;
    record.command = command;
    record.exit_code = exit_code;
    record.code_revision = input.code_revision;
    record.artifacts = input.artifacts;
    record.note = input.note;
    finish(project, record)
}

/// Adds one affirmation (claim) record referencing support records.
#[allow(clippy::too_many_arguments)]
pub fn add_claim(
    project: &ProjectContext,
    task: &Task,
    criterion: &CriterionSelector,
    producer: &str,
    method: &str,
    knowledge_class: KnowledgeClass,
    references: Vec<String>,
    note: Option<String>,
    recorded_at: i64,
) -> Result<EvidenceRecord, EvidenceStoreError> {
    let mut record = base_record(
        task,
        RecordKind::Claim,
        criterion,
        producer,
        method,
        knowledge_class,
        recorded_at,
    )?;
    record.references = references;
    record.note = note;
    finish(project, record)
}

/// Adds one relevance evaluation over support records (AC6).
#[allow(clippy::too_many_arguments)]
pub fn add_evaluation(
    project: &ProjectContext,
    task: &Task,
    criterion: &CriterionSelector,
    producer: &str,
    method: &str,
    knowledge_class: KnowledgeClass,
    verdict: EvaluationVerdict,
    references: Vec<String>,
    note: Option<String>,
    recorded_at: i64,
) -> Result<EvidenceRecord, EvidenceStoreError> {
    let mut record = base_record(
        task,
        RecordKind::Evaluation,
        criterion,
        producer,
        method,
        knowledge_class,
        recorded_at,
    )?;
    record.verdict = Some(verdict);
    record.references = references;
    record.note = note;
    finish(project, record)
}

/// Builds the declared local acceptor principal for `actor`. The
/// actor comes explicitly from the caller surface (`--accept-by`,
/// tool argument, request body), never from task fields.
pub fn local_acceptor(actor: &str) -> Result<VerifiedPrincipal, EvidenceStoreError> {
    let subject = actor.trim();
    if subject.is_empty() || subject.chars().any(char::is_control) {
        return Err(EvidenceError::InvalidField("acceptor").into());
    }
    Ok(VerifiedPrincipal {
        subject: subject.to_string(),
        kind: hodei_boards_core::PRINCIPAL_LOCAL.to_string(),
        account: None,
    })
}

/// Records an acceptance decision bound to the criterion identity
/// observed now (AC7). Recording alone confirms nothing: without a
/// canonical receipt the decision presents as `recorded-pending`
/// (or `observed-external` once the native status is observed
/// standing where the decision targeted, without inventing one).
#[allow(clippy::too_many_arguments)]
pub fn accept(
    project: &ProjectContext,
    task: &Task,
    criterion: &CriterionSelector,
    acceptor_actor: &str,
    method: &str,
    scope: Option<String>,
    policy: Option<String>,
    target_status: Option<String>,
    references: Vec<String>,
    canonical_receipt: Option<String>,
    note: Option<String>,
    recorded_at: i64,
) -> Result<EvidenceRecord, EvidenceStoreError> {
    let acceptor = local_acceptor(acceptor_actor)?;
    let mut record = base_record(
        task,
        RecordKind::Acceptance,
        criterion,
        &acceptor.subject.clone(),
        method,
        KnowledgeClass::Declared,
        recorded_at,
    )?;
    record.acceptor = Some(acceptor);
    record.scope = scope;
    record.policy = policy;
    record.target_status = target_status;
    record.references = references;
    record.canonical_receipt = canonical_receipt;
    record.note = note;
    finish(project, record)
}

/// Builds the evidence report for `task` in the local profile.
pub fn view(project: &ProjectContext, task: &Task) -> Result<EvidenceReport, EvidenceStoreError> {
    report_for(project, task)
}

/// Builds the evidence report for `task` observing
/// `current_code_revision` and, when `require_freshness` is set,
/// demanding freshness against the revisions observed now: the
/// current task-file revision and, when supplied, the current code
/// revision (HDB-53). Without the demand this is [`view`] plus
/// descriptive freshness exposure; with it, a support whose
/// recorded provenance differs derives `stale-revision` and
/// accredits nothing in current. Default surfaces keep calling
/// [`view`] and stay verbatim.
pub fn view_with_freshness(
    project: &ProjectContext,
    task: &Task,
    current_code_revision: Option<String>,
    require_freshness: bool,
) -> Result<EvidenceReport, EvidenceStoreError> {
    let freshness = if require_freshness {
        Some(FreshnessRequirement {
            task_revision: hodei_boards_backlog::claims::task_revision(task),
            code_revision: current_code_revision.clone(),
        })
    } else {
        None
    };
    report_for_with_freshness(project, task, current_code_revision, freshness.as_ref())
}

/// Rejects an evidence write when the caller supplied an expected
/// task revision that no longer matches the task file observed now.
/// A missing expectation leaves existing callers untouched; a stale
/// or empty expectation fails closed before any record is appended.
pub fn check_expected_task_revision(
    task: &Task,
    expected: Option<&str>,
) -> Result<(), EvidenceStoreError> {
    let Some(raw) = expected else {
        return Ok(());
    };
    let expected_rev = raw.trim();
    if expected_rev.is_empty() {
        return Err(EvidenceError::InvalidField("expectedTaskRevision").into());
    }
    let current = hodei_boards_backlog::claims::task_revision(task);
    if current.as_deref() != Some(expected_rev) {
        return Err(EvidenceError::InvalidField("expectedTaskRevision").into());
    }
    Ok(())
}

/// Builds the report of an already visibility-checked task against
/// explicit records (hosted reads). Artifact resolution uses the
/// given root; remote locators stay unchecked.
#[must_use]
pub fn view_with_records(
    task: &Task,
    records: &[EvidenceRecord],
    artifact_root: &std::path::Path,
) -> EvidenceReport {
    report_with(task, records, artifact_root)
}

/// Builds the report of an already visibility-checked task against
/// explicit records, observing `current_code_revision` and, when
/// `require_freshness` is set, demanding freshness against the
/// current task-file revision and supplied code revision (HDB-53 /
/// HDB-256). Shares the exact derivation used by CLI/MCP.
#[must_use]
pub fn view_with_records_and_freshness(
    task: &Task,
    records: &[EvidenceRecord],
    artifact_root: &std::path::Path,
    current_code_revision: Option<String>,
    require_freshness: bool,
) -> EvidenceReport {
    let freshness = if require_freshness {
        Some(FreshnessRequirement {
            task_revision: hodei_boards_backlog::claims::task_revision(task),
            code_revision: current_code_revision.clone(),
        })
    } else {
        None
    };
    report_with_freshness(
        task,
        records,
        artifact_root,
        current_code_revision,
        freshness.as_ref(),
    )
}

/// Exports one task's records as a portable document. Local
/// profile: the operator's own project, always authorized.
pub fn export(project: &ProjectContext, task: &Task) -> Result<EvidenceExport, EvidenceStoreError> {
    let store = FileEvidenceStore::for_project(project);
    let records = store.load(&task.id)?;
    Ok(hodei_boards_backlog::evidence::build_export(
        &task.id, None, &records,
    ))
}

/// Imports an export into `destination_task_id` of this project,
/// revalidating every record against the destination (AC5). The
/// destination re-derives states from its own text and artifacts;
/// nothing arrives verified.
pub fn import(
    project: &ProjectContext,
    destination_task_id: &str,
    export: &EvidenceExport,
) -> Result<Vec<EvidenceRecord>, EvidenceStoreError> {
    let store = FileEvidenceStore::for_project(project);
    store.import_export(export, destination_task_id)
}
