//! Diagnosis and repair of a legacy corpus.
//!
//! The doctor answers one question: what is wrong with this board, and what
//! can be repaired without losing data. It never rewrites a whole corpus:
//! every repair touches only the records the preview named, and every write
//! goes through the same protocol as the rest of the product (preimage
//! fencing plus lock ownership).
//!
//! Records that cannot be read as valid documents are reported, never
//! repaired and never written. A corpus with an unreadable record is not a
//! corpus the doctor may normalize.
//!
//! The implementation is split by reason to change into private
//! submodules: `diagnose` (the read-only traversal and its finding
//! rules), `repair` (the previewed, transactional rewrite of duplicate
//! identities and archived moves) and `cleanup` (the selection and
//! explicit archiving of terminal records). This module keeps the
//! public facade: the shared types, errors and handlers, plus the
//! corpus reading every submodule shares (task records, duplicate
//! groups and archived moves), and it re-exports the submodule
//! functions at their original paths. Diagnosis never writes; only
//! the explicit repair and cleanup actions do.

mod cleanup;
mod diagnose;
mod repair;

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::locks::LockError;
use crate::mutate::MutationError;
use crate::project::ProjectContext;
use crate::task::{canonical_task_id, compare_task_ids, parse_task};

pub use cleanup::{archive_terminal_tasks, cleanup, select_cleanup_candidates};
pub use diagnose::diagnose;
pub use repair::{apply_repair, preview_repair};

/// Records that claim the same identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateIdGroup {
    /// Canonical identity shared by the records.
    pub id: String,
    /// Project-relative paths of the records, sorted.
    pub paths: Vec<String>,
}

/// A record the doctor could not read as a valid document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnreadableRecord {
    /// Project-relative path of the record.
    pub path: String,
    /// Why the record could not be read.
    pub reason: String,
}

/// A task that lists itself as a dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelfDependency {
    /// Canonical identity of the task.
    pub task_id: String,
    /// Dependency exactly as the record spells it.
    pub dependency: String,
}

/// A task that lists a dependency that does not exist in the corpus.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingDependency {
    /// Canonical identity of the task holding the broken reference.
    pub task_id: String,
    /// Dependency exactly as the record spells it.
    pub dependency: String,
}

/// A draft whose frontmatter identity disagrees with its file name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftedDraft {
    /// File name of the draft, relative to the drafts folder.
    pub path: String,
    /// Canonical identity the frontmatter declares.
    pub frontmatter_id: String,
    /// Canonical identity the file name claims.
    pub filename_id: String,
}

/// A planned rename of a duplicate record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateRepairChange {
    /// Project-relative path of the record to rename.
    pub source_path: String,
    /// Project-relative path the record is renamed to.
    pub target_path: String,
    /// Canonical identity before the repair.
    pub old_id: String,
    /// Canonical identity after the repair.
    pub new_id: String,
}

/// A planned move of an archived record into the archive folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchivedTaskMove {
    /// Project-relative path of the record to move.
    pub source_path: String,
    /// Project-relative path the record is moved to.
    pub target_path: String,
}

/// A textual reference to a duplicated identity that only a human can resolve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceReview {
    /// Project-relative path of the file holding the reference.
    pub path: String,
    /// One-based line number of the reference.
    pub line: usize,
    /// Text of the line.
    pub text: String,
    /// Canonical identities found in the line.
    pub ids: Vec<String>,
}

/// Everything the doctor found in one corpus.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DoctorReport {
    /// Task records sharing one identity.
    pub duplicate_tasks: Vec<DuplicateIdGroup>,
    /// Task records that could not be read.
    pub unreadable_tasks: Vec<UnreadableRecord>,
    /// Tasks that depend on themselves.
    pub self_dependencies: Vec<SelfDependency>,
    /// Dependency cycles found in the task graph.
    pub dependency_cycles: Vec<Vec<String>>,
    /// Tasks that depend on an identity not present in the corpus.
    pub missing_dependencies: Vec<MissingDependency>,
    /// Documents sharing one identity.
    pub duplicate_documents: Vec<DuplicateIdGroup>,
    /// Documents without an identity in their frontmatter.
    pub missing_document_ids: Vec<String>,
    /// Documents that could not be read.
    pub unreadable_documents: Vec<UnreadableRecord>,
    /// Decisions sharing one identity.
    pub duplicate_decisions: Vec<DuplicateIdGroup>,
    /// Decisions without an identity in their frontmatter.
    pub missing_decision_ids: Vec<String>,
    /// Decisions that could not be read.
    pub unreadable_decisions: Vec<UnreadableRecord>,
    /// Drafts sharing one identity.
    pub duplicate_drafts: Vec<DuplicateIdGroup>,
    /// Drafts whose frontmatter identity disagrees with the file name.
    pub drifted_drafts: Vec<DriftedDraft>,
    /// Drafts that could not be read.
    pub unreadable_drafts: Vec<UnreadableRecord>,
    /// Archived task files stored outside the archive folder.
    pub archived_outside: Vec<ArchivedTaskMove>,
    /// Archived task files that cannot move because the target name is taken.
    pub blocked_archived: Vec<String>,
    /// Task prefix that collides with a reserved entity prefix.
    pub reserved_task_prefix: Option<String>,
}

impl DoctorReport {
    /// Whether the corpus holds findings that make lookups unreliable.
    ///
    /// A record in terminal status is not evidence of integrity: only the
    /// identity and readability of the record are.
    #[must_use]
    pub fn has_findings(&self) -> bool {
        !self.duplicate_tasks.is_empty()
            || !self.unreadable_tasks.is_empty()
            || !self.self_dependencies.is_empty()
            || !self.dependency_cycles.is_empty()
            || !self.missing_dependencies.is_empty()
            || !self.duplicate_documents.is_empty()
            || !self.missing_document_ids.is_empty()
            || !self.unreadable_documents.is_empty()
            || !self.duplicate_decisions.is_empty()
            || !self.missing_decision_ids.is_empty()
            || !self.unreadable_decisions.is_empty()
            || !self.duplicate_drafts.is_empty()
            || !self.drifted_drafts.is_empty()
            || !self.unreadable_drafts.is_empty()
            || self.reserved_task_prefix.is_some()
    }

    /// Whether the corpus is free of findings and archived-outside records.
    #[must_use]
    pub fn is_healthy(&self) -> bool {
        !self.has_findings() && !self.has_archived_outside()
    }

    /// Whether the report holds archived task files outside the archive folder.
    #[must_use]
    pub fn has_archived_outside(&self) -> bool {
        !self.archived_outside.is_empty() || !self.blocked_archived.is_empty()
    }
}
/// A repair the doctor can apply.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepairPlan {
    /// Renames that give every duplicate record its own identity.
    pub changes: Vec<DuplicateRepairChange>,
    /// Moves that bring archived records into the archive folder.
    pub archived_moves: Vec<ArchivedTaskMove>,
    /// References a human must resolve after the repair.
    pub references: Vec<ReferenceReview>,
    /// Reasons why the repair cannot be applied automatically.
    pub blocked_reasons: Vec<String>,
    /// Digest of the whole plan (renames with their assigned identities and
    /// targets, archived moves, source digests, references and blocked
    /// reasons), checked before the repair starts.
    pub fingerprint: String,
    /// Digest of every source the plan was built from, as (project-relative path, SHA-256).
    pub source_digests: Vec<(String, String)>,
}

impl RepairPlan {
    /// Whether the plan can be applied without human intervention.
    #[must_use]
    pub fn repairable(&self) -> bool {
        self.blocked_reasons.is_empty()
    }
}

/// One repair that did not complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepairFailure {
    /// Project-relative path of the candidate that failed.
    pub path: String,
    /// Why the repair failed.
    pub reason: String,
}

/// The effect of an applied repair.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RepairOutcome {
    /// Records renamed to their own identity.
    pub repaired: Vec<DuplicateRepairChange>,
    /// Records moved into the archive folder.
    pub moved: Vec<ArchivedTaskMove>,
    /// Candidates that failed, with the reason.
    pub failures: Vec<RepairFailure>,
    /// Reasons why parts of the plan were not applied.
    pub blocked_reasons: Vec<String>,
}

/// Selection accepted by the cleanup use case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CleanupRequest {
    /// Minimum age in days; zero accepts any age.
    pub age_days: u32,
    /// Whether the caller confirmed the selection.
    pub confirmed: bool,
    /// Whether the caller only wants the selection, without any write.
    pub dry_run: bool,
}

impl Default for CleanupRequest {
    fn default() -> Self {
        Self {
            age_days: 0,
            confirmed: false,
            dry_run: false,
        }
    }
}

/// Structured read-only diagnosis combining findings, repair preview and cleanup preview.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DoctorDiagnosis {
    /// Whether the corpus has no findings, no archived-outside moves and no read errors.
    pub healthy: bool,
    /// Corpus scopes inspected during the diagnosis.
    pub scope: Vec<String>,
    /// Human-readable reasons why the corpus is not healthy (empty when healthy).
    pub reasons: Vec<String>,
    /// Raw findings report produced by `diagnose`.
    pub report: DoctorReport,
    /// Read-only repair plan preview, present when the corpus could be read.
    pub repair_preview: Option<RepairPlan>,
    /// Terminal task IDs selected by the read-only cleanup preview.
    pub cleanup_candidates: Vec<String>,
    /// Read error encountered while diagnosing or previewing, if any.
    pub error: Option<String>,
}

/// The effect of a cleanup run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CleanupOutcome {
    /// Records the selection offered.
    pub candidates: Vec<String>,
    /// Records archived by the run.
    pub archived: Vec<String>,
    /// Records left on the board, with the reason.
    pub skipped: Vec<(String, String)>,
    /// Records that could not be archived, with the reason.
    pub failed: Vec<(String, String)>,
    /// Whether the run was cancelled before writing anything.
    pub cancelled: bool,
}

/// Typed failures of the doctor use case.
#[derive(Debug)]
pub enum DoctorError {
    /// The corpus could not be read.
    Io {
        /// Path that could not be read.
        path: String,
        /// Underlying failure.
        message: String,
    },
    /// A repair was refused because the corpus moved under the preview.
    Changed {
        /// Record that changed.
        path: String,
    },
    /// A repair was refused because a lock was lost.
    Lock {
        /// Lock failure.
        error: LockError,
    },
}

impl fmt::Display for DoctorError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, message } => {
                write!(formatter, "Cannot read {path}: {message}")
            }
            Self::Changed { path } => write!(
                formatter,
                "The corpus changed after the preview. Run 'hodei-boards doctor' again before repairing. ({path})"
            ),
            Self::Lock { error } => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for DoctorError {}

impl From<MutationError> for DoctorError {
    fn from(error: MutationError) -> Self {
        match error {
            MutationError::Lock(error) => Self::Lock { error },
            MutationError::TaskChanged { id } => Self::Changed { path: id },
            other => Self::Io {
                path: "<corpus>".to_string(),
                message: other.to_string(),
            },
        }
    }
}

/// The public entry point of the doctor use case.
///
/// The CLI, the HTTP surface and the TUI share this handler, so every
/// surface diagnoses and repairs the same corpus with the same rules.
#[derive(Debug, Clone)]
pub struct DoctorHandlers {
    project: ProjectContext,
}

impl DoctorHandlers {
    /// Binds the handlers to one project.
    #[must_use]
    pub fn new(project: ProjectContext) -> Self {
        Self { project }
    }

    /// The project the handlers work on.
    #[must_use]
    pub fn project(&self) -> &ProjectContext {
        &self.project
    }

    /// Reads the corpus and reports every finding, without writing anything.
    ///
    /// # Errors
    ///
    /// Returns the typed error when a directory of the corpus cannot be read.
    pub fn diagnose(&self) -> Result<DoctorReport, DoctorError> {
        diagnose::diagnose(&self.project)
    }

    /// Runs the full read-only diagnosis, combining `diagnose`, `preview_repair`
    /// and `select_cleanup_candidates` without modifying any file.
    ///
    /// A read failure never reports `healthy: true`; instead it records the
    /// error in `error` and `reasons` and sets `healthy` to `false`.
    #[must_use]
    pub fn diagnose_full(&self, cleanup_age_days: u32) -> DoctorDiagnosis {
        let scope = vec![
            "tasks".to_string(),
            "archived_tasks".to_string(),
            "completed_tasks".to_string(),
            "docs".to_string(),
            "decisions".to_string(),
            "drafts".to_string(),
        ];
        let report = match self.diagnose() {
            Ok(report) => report,
            Err(error) => {
                let message = error.to_string();
                return DoctorDiagnosis {
                    healthy: false,
                    scope,
                    reasons: vec![message.clone()],
                    report: DoctorReport::default(),
                    repair_preview: None,
                    cleanup_candidates: Vec::new(),
                    error: Some(message),
                };
            }
        };
        let mut reasons = collect_diagnosis_reasons(&report);
        let mut error = None;
        let repair_preview = match self.preview_repair() {
            Ok(plan) => Some(plan),
            Err(preview_error) => {
                let message = preview_error.to_string();
                reasons.push(format!("repair preview failed: {message}"));
                error = Some(message);
                None
            }
        };
        let cleanup_candidates = match self.select_cleanup_candidates(cleanup_age_days) {
            Ok(candidates) => candidates,
            Err(cleanup_error) => {
                let message = cleanup_error.to_string();
                reasons.push(format!("cleanup preview failed: {message}"));
                if error.is_none() {
                    error = Some(message);
                }
                Vec::new()
            }
        };
        let healthy = report.is_healthy() && error.is_none();
        DoctorDiagnosis {
            healthy,
            scope,
            reasons,
            report,
            repair_preview,
            cleanup_candidates,
            error,
        }
    }

    /// Builds the repair plan for the current corpus, without writing anything.
    ///
    /// # Errors
    ///
    /// Returns the typed error when the corpus cannot be read.
    pub fn preview_repair(&self) -> Result<RepairPlan, DoctorError> {
        repair::preview_repair(&self.project)
    }

    /// Applies a repair plan.
    ///
    /// The plan records the digest of every source it was built from, and the
    /// repair refuses to start when one of them changed after the preview, so
    /// a record that moved under the plan is left untouched and reported.
    /// Each candidate is written under the same fencing as the rest of the
    /// product. The repair is transactional: the first candidate that cannot
    /// be written rolls back every rename already applied, in reverse order,
    /// and the failure is returned as an error instead of a partial outcome.
    ///
    /// # Errors
    ///
    /// Returns the typed error when the corpus cannot be locked or read.
    pub fn apply_repair(&self, plan: &RepairPlan) -> Result<RepairOutcome, DoctorError> {
        repair::apply_repair(&self.project, plan)
    }

    /// Selects the terminal records that a cleanup would archive.
    ///
    /// # Errors
    ///
    /// Returns the typed error when the corpus cannot be read.
    pub fn select_cleanup_candidates(&self, age_days: u32) -> Result<Vec<String>, DoctorError> {
        Ok(cleanup::select_cleanup_candidates(&self.project, age_days)?
            .into_iter()
            .map(|task| task.id)
            .collect())
    }

    /// Archives the selected terminal records.
    ///
    /// Nothing is archived without an explicit confirmation, so a routine
    /// run never empties the board.
    ///
    /// # Errors
    ///
    /// Returns the typed error when the corpus cannot be locked or read.
    pub fn cleanup(&self, request: CleanupRequest) -> Result<CleanupOutcome, DoctorError> {
        cleanup::cleanup(&self.project, request)
    }

    /// Archives the given terminal records that are still on the board.
    ///
    /// Only the listed identities are considered, so a record that became
    /// eligible after the caller built the list stays on the board. A listed
    /// record that left the board or the terminal status since the list was
    /// built is skipped; one that cannot be archived is a failure. Neither
    /// stops the others.
    ///
    /// # Errors
    ///
    /// Returns the typed error when the corpus cannot be read.
    pub fn archive_terminal_tasks(
        &self,
        task_ids: &[String],
    ) -> Result<CleanupOutcome, DoctorError> {
        cleanup::archive_terminal_tasks(&self.project, task_ids)
    }
}

/// One task file found in the corpus.
#[derive(Debug, Clone)]
struct TaskRecord {
    id: String,
    canonical_id: String,
    path: PathBuf,
    relative_path: String,
    text: String,
    archived: bool,
    outside_archive: bool,
    dependencies: Vec<String>,
}

/// The directories that hold task records.
fn task_directories(project: &ProjectContext) -> Vec<(PathBuf, bool, bool)> {
    vec![
        (project.tasks_dir(), false, false),
        (project.archived_tasks_dir(), true, false),
        (project.backlog_path.join("completed"), true, true),
    ]
}

/// Markdown files of one directory, sorted by name.
fn markdown_files(directory: &Path) -> Result<Vec<PathBuf>, DoctorError> {
    let entries = match fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(DoctorError::Io {
                path: directory.display().to_string(),
                message: error.to_string(),
            })
        }
    };
    let mut paths = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| DoctorError::Io {
            path: directory.display().to_string(),
            message: error.to_string(),
        })?;
        let path = entry.path();
        if path.extension().is_some_and(|extension| extension == "md") {
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}

/// Project-relative path with forward slashes.
fn project_relative(project: &ProjectContext, path: &Path) -> String {
    let relative = path.strip_prefix(&project.root).unwrap_or(path);
    relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy().to_string())
        .collect::<Vec<String>>()
        .join("/")
}

/// The identity written in the frontmatter of a document.
fn frontmatter_id(text: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    for line in lines {
        if line.trim_end() == "---" {
            return None;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.trim() != "id" {
            continue;
        }
        return Some(unquote(value.trim()).to_string());
    }
    None
}

/// Removes the quotes of a YAML scalar.
fn unquote(value: &str) -> &str {
    for quote in ['\"', '\''] {
        if value.len() >= 2 && value.starts_with(quote) && value.ends_with(quote) {
            return &value[1..value.len() - 1];
        }
    }
    value
}

/// Reads every task record of the corpus.
fn read_task_records(
    project: &ProjectContext,
    prefix: &str,
    report: &mut DoctorReport,
) -> Result<Vec<TaskRecord>, DoctorError> {
    let mut records = Vec::new();
    for (directory, archived, outside_archive) in task_directories(project) {
        for path in markdown_files(&directory)? {
            let relative_path = project_relative(project, &path);
            let bytes = match fs::read(&path) {
                Ok(bytes) => bytes,
                Err(error) => {
                    report.unreadable_tasks.push(UnreadableRecord {
                        path: relative_path,
                        reason: error.to_string(),
                    });
                    continue;
                }
            };
            let Ok(text) = String::from_utf8(bytes) else {
                report.unreadable_tasks.push(UnreadableRecord {
                    path: relative_path,
                    reason: "the file is not valid UTF-8".to_string(),
                });
                continue;
            };
            let task = match parse_task(&text, Some(&path)) {
                Ok(task) => task,
                Err(error) => {
                    report.unreadable_tasks.push(UnreadableRecord {
                        path: relative_path,
                        reason: error.to_string(),
                    });
                    continue;
                }
            };
            if frontmatter_id(&text).is_none_or(|id| id.trim().is_empty()) {
                report.unreadable_tasks.push(UnreadableRecord {
                    path: relative_path,
                    reason: "task file is missing an id in frontmatter".to_string(),
                });
                continue;
            }
            records.push(TaskRecord {
                canonical_id: canonical_task_id(&task.id, prefix),
                id: task.id,
                path,
                relative_path,
                text,
                archived,
                outside_archive,
                dependencies: task.dependencies,
            });
        }
    }
    Ok(records)
}

/// Groups records that share one identity.
fn duplicate_groups(records: &[TaskRecord], prefix: &str) -> Vec<DuplicateIdGroup> {
    let mut by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for record in records {
        by_id
            .entry(canonical_task_id(&record.id, prefix))
            .or_default()
            .push(record.relative_path.clone());
    }
    let mut groups: Vec<DuplicateIdGroup> = by_id
        .into_iter()
        .filter(|(_, paths)| paths.len() > 1)
        .map(|(id, mut paths)| {
            paths.sort();
            DuplicateIdGroup { id, paths }
        })
        .collect();
    groups.sort_by(|left, right| compare_task_ids(&left.id, &right.id));
    groups
}

/// Lists the archived task files stored outside the archive folder.
fn archived_task_moves(
    project: &ProjectContext,
    records: &[TaskRecord],
) -> (Vec<ArchivedTaskMove>, Vec<String>) {
    let archive_directory = project.archived_tasks_dir();
    let mut moves = Vec::new();
    let mut blocked = Vec::new();
    for record in records {
        if !record.outside_archive {
            continue;
        }
        let Some(file_name) = record.path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let target = archive_directory.join(file_name);
        if fs::symlink_metadata(&target).is_ok() {
            blocked.push(record.relative_path.clone());
        } else {
            moves.push(ArchivedTaskMove {
                source_path: record.relative_path.clone(),
                target_path: project_relative(project, &target),
            });
        }
    }
    (moves, blocked)
}

/// Builds concise human-readable reasons for every finding in a report.
fn collect_diagnosis_reasons(report: &DoctorReport) -> Vec<String> {
    let mut reasons = Vec::new();
    if let Some(prefix) = &report.reserved_task_prefix {
        reasons.push(format!(
            "task prefix \"{prefix}\" collides with a reserved prefix"
        ));
    }
    if !report.duplicate_tasks.is_empty() {
        reasons.push(format!(
            "{} duplicate task ID group(s)",
            report.duplicate_tasks.len()
        ));
    }
    if !report.unreadable_tasks.is_empty() {
        reasons.push(format!(
            "{} unreadable task file(s)",
            report.unreadable_tasks.len()
        ));
    }
    if !report.self_dependencies.is_empty() {
        reasons.push(format!(
            "{} self-referential dependency(ies)",
            report.self_dependencies.len()
        ));
    }
    if !report.dependency_cycles.is_empty() {
        reasons.push(format!(
            "{} dependency cycle(s)",
            report.dependency_cycles.len()
        ));
    }
    if !report.missing_dependencies.is_empty() {
        reasons.push(format!(
            "{} missing dependency reference(s)",
            report.missing_dependencies.len()
        ));
    }
    if !report.duplicate_documents.is_empty() {
        reasons.push(format!(
            "{} duplicate document ID group(s)",
            report.duplicate_documents.len()
        ));
    }
    if !report.missing_document_ids.is_empty() {
        reasons.push(format!(
            "{} document(s) missing an id",
            report.missing_document_ids.len()
        ));
    }
    if !report.unreadable_documents.is_empty() {
        reasons.push(format!(
            "{} unreadable document file(s)",
            report.unreadable_documents.len()
        ));
    }
    if !report.duplicate_decisions.is_empty() {
        reasons.push(format!(
            "{} duplicate decision ID group(s)",
            report.duplicate_decisions.len()
        ));
    }
    if !report.missing_decision_ids.is_empty() {
        reasons.push(format!(
            "{} decision(s) missing an id",
            report.missing_decision_ids.len()
        ));
    }
    if !report.unreadable_decisions.is_empty() {
        reasons.push(format!(
            "{} unreadable decision file(s)",
            report.unreadable_decisions.len()
        ));
    }
    if !report.duplicate_drafts.is_empty() {
        reasons.push(format!(
            "{} duplicate draft ID group(s)",
            report.duplicate_drafts.len()
        ));
    }
    if !report.drifted_drafts.is_empty() {
        reasons.push(format!(
            "{} drifted draft file(s)",
            report.drifted_drafts.len()
        ));
    }
    if !report.unreadable_drafts.is_empty() {
        reasons.push(format!(
            "{} unreadable draft file(s)",
            report.unreadable_drafts.len()
        ));
    }
    if !report.archived_outside.is_empty() {
        reasons.push(format!(
            "{} archived task file(s) outside archive folder",
            report.archived_outside.len()
        ));
    }
    if !report.blocked_archived.is_empty() {
        reasons.push(format!(
            "{} archived task move(s) blocked by existing target",
            report.blocked_archived.len()
        ));
    }
    reasons
}
