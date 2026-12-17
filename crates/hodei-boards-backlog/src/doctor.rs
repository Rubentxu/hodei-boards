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

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::lifecycle::{archive_task, find_task, move_record, LifecycleError};
use crate::locks::{acquire_create_lock, acquire_task_lock, sha256_hex, LockError, TaskLockGuard};
use crate::mutate::{write_document_atomically, AtomicWrite, MutationError};
use crate::project::ProjectContext;
use crate::task::{canonical_task_id, compare_task_ids, parse_task, Task};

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
            || !self.duplicate_documents.is_empty()
            || !self.missing_document_ids.is_empty()
            || !self.unreadable_documents.is_empty()
            || !self.duplicate_decisions.is_empty()
            || !self.missing_decision_ids.is_empty()
            || !self.unreadable_decisions.is_empty()
            || !self.duplicate_drafts.is_empty()
            || !self.drifted_drafts.is_empty()
            || !self.unreadable_drafts.is_empty()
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
        diagnose(&self.project)
    }

    /// Builds the repair plan for the current corpus, without writing anything.
    ///
    /// # Errors
    ///
    /// Returns the typed error when the corpus cannot be read.
    pub fn preview_repair(&self) -> Result<RepairPlan, DoctorError> {
        preview_repair(&self.project)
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
        apply_repair(&self.project, plan)
    }

    /// Selects the terminal records that a cleanup would archive.
    ///
    /// # Errors
    ///
    /// Returns the typed error when the corpus cannot be read.
    pub fn select_cleanup_candidates(&self, age_days: u32) -> Result<Vec<String>, DoctorError> {
        Ok(select_cleanup_candidates(&self.project, age_days)?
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
        cleanup(&self.project, request)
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
        archive_terminal_tasks(&self.project, task_ids)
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

/// Replaces the identity of a task frontmatter, keeping every other byte.
///
/// # Errors
///
/// Returns the reason why the identity could not be replaced safely.
fn replace_frontmatter_id(
    text: &str,
    expected_canonical: &str,
    new_id: &str,
    prefix: &str,
) -> Result<String, String> {
    let Some(offset) = text.find("\n---") else {
        return Err("Task file has no YAML frontmatter.".to_string());
    };
    let frontmatter_end = offset + 1;
    let mut id_range: Option<(usize, usize)> = None;
    let mut id_quote = String::new();
    let mut cursor = 0usize;
    for line in text[..frontmatter_end].split_inclusive('\n') {
        let trimmed = line.trim_end();
        if let Some((name, value)) = trimmed.split_once(':') {
            if name.trim() == "id" {
                if id_range.is_some() {
                    return Err(
                        "Task frontmatter must contain exactly one top-level id field.".to_string(),
                    );
                }
                let raw_value = value.trim();
                let current = unquote(raw_value);
                if canonical_task_id(current, prefix) != expected_canonical {
                    return Err(format!(
                        "Task frontmatter id {current} does not match {expected_canonical}."
                    ));
                }
                let after_colon = &trimmed[name.len() + 1..];
                let leading = after_colon.len() - after_colon.trim_start().len();
                let value_start = name.len() + 1 + leading;
                let quoted = raw_value.len() >= 2
                    && matches!(raw_value.chars().next(), Some('\"') | Some('\''))
                    && raw_value.chars().next() == raw_value.chars().last();
                let value_end = if quoted {
                    trimmed.len() - 1
                } else {
                    trimmed.len()
                };
                id_range = Some((cursor + value_start, cursor + value_end));
                id_quote = if quoted {
                    raw_value[..1].to_string()
                } else {
                    String::new()
                };
            }
        }
        cursor += line.len();
    }
    let Some((start, end)) = id_range else {
        return Err("Task frontmatter must contain exactly one top-level id field.".to_string());
    };
    let mut next = String::with_capacity(text.len() + new_id.len());
    next.push_str(&text[..start]);
    next.push_str(&id_quote);
    next.push_str(new_id);
    next.push_str(&id_quote);
    next.push_str(&text[end..]);
    Ok(next)
}

/// The prefix of the draft files of a project.
const DRAFT_FILE_PREFIX: &str = "draft-";

/// The identity a file name claims, canonicalized with its prefix.
fn filename_identity(file_name: &str) -> Option<String> {
    let head = file_name.split(" - ").next()?.trim();
    if head.is_empty() {
        return None;
    }
    Some(canonical_task_id(head, "draft"))
}

/// Groups the drafts that claim the same identity through their file name.
fn draft_duplicate_groups(identities: &[(String, String)]) -> Vec<DuplicateIdGroup> {
    let mut by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (_, path) in identities {
        let Some(file_name) = path.rsplit('/').next() else {
            continue;
        };
        if let Some(id) = filename_identity(file_name) {
            by_id.entry(id).or_default().push(file_name.to_string());
        }
    }
    let mut groups: Vec<DuplicateIdGroup> = by_id
        .into_iter()
        .filter(|(_, paths)| paths.len() > 1)
        .map(|(id, mut paths)| {
            paths.sort();
            DuplicateIdGroup { id, paths }
        })
        .collect();
    groups.sort_by(|left, right| left.id.cmp(&right.id));
    groups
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
            let Ok(task) = parse_task(&text, Some(&path)) else {
                continue;
            };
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

/// Reads the identity of every document or decision file of one directory.
fn read_content_identities(
    project: &ProjectContext,
    directory: &Path,
    prefix_filter: Option<&str>,
    missing: &mut Vec<String>,
    unreadable: &mut Vec<UnreadableRecord>,
) -> Result<Vec<(String, String)>, DoctorError> {
    let mut identities = Vec::new();
    for path in markdown_files(directory)? {
        if let Some(prefix) = prefix_filter {
            let matches = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix));
            if !matches {
                continue;
            }
        }
        let relative_path = project_relative(project, &path);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                unreadable.push(UnreadableRecord {
                    path: relative_path,
                    reason: error.to_string(),
                });
                continue;
            }
        };
        let Ok(text) = String::from_utf8(bytes) else {
            unreadable.push(UnreadableRecord {
                path: relative_path,
                reason: "the file is not valid UTF-8".to_string(),
            });
            continue;
        };
        match frontmatter_id(&text) {
            Some(id) => identities.push((id, relative_path)),
            None => missing.push(relative_path),
        }
    }
    Ok(identities)
}

/// Groups content identities that collide.
fn content_duplicate_groups(identities: &[(String, String)]) -> Vec<DuplicateIdGroup> {
    let mut by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, path) in identities {
        by_id.entry(id.clone()).or_default().push(path.clone());
    }
    let mut groups: Vec<DuplicateIdGroup> = by_id
        .into_iter()
        .filter(|(_, paths)| paths.len() > 1)
        .map(|(id, mut paths)| {
            paths.sort();
            DuplicateIdGroup { id, paths }
        })
        .collect();
    groups.sort_by(|left, right| left.id.cmp(&right.id));
    groups
}

/// Finds the tasks that depend on themselves.
fn self_dependencies(records: &[TaskRecord], prefix: &str) -> Vec<SelfDependency> {
    let mut findings = Vec::new();
    for record in records {
        for dependency in &record.dependencies {
            if canonical_task_id(dependency, prefix) == record.canonical_id {
                findings.push(SelfDependency {
                    task_id: record.canonical_id.clone(),
                    dependency: dependency.clone(),
                });
            }
        }
    }
    findings
}

/// Finds the dependency cycles of the task graph.
fn dependency_cycles(records: &[TaskRecord], prefix: &str) -> Vec<Vec<String>> {
    let known: Vec<String> = records
        .iter()
        .map(|record| record.canonical_id.clone())
        .collect();
    let mut graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for record in records {
        let mut targets = Vec::new();
        for dependency in &record.dependencies {
            let canonical = canonical_task_id(dependency, prefix);
            if canonical == record.canonical_id {
                // A task that depends on itself is reported as a
                // self-dependency, not as a cycle of the graph.
                continue;
            }
            if known.contains(&canonical) {
                targets.push(canonical);
            }
        }
        graph.insert(record.canonical_id.clone(), targets);
    }
    let mut cycles: Vec<Vec<String>> = Vec::new();
    let mut visited: Vec<String> = Vec::new();
    for start in graph.keys() {
        let mut path = Vec::new();
        find_cycle(start, &graph, &mut path, &mut visited, &mut cycles);
    }
    cycles.sort();
    cycles.dedup();
    cycles
}

/// Depth-first search for one cycle reachable from a node.
fn find_cycle(
    node: &str,
    graph: &BTreeMap<String, Vec<String>>,
    path: &mut Vec<String>,
    visited: &mut Vec<String>,
    cycles: &mut Vec<Vec<String>>,
) {
    if let Some(position) = path.iter().position(|entry| entry == node) {
        let mut cycle = path[position..].to_vec();
        cycle.push(node.to_string());
        cycles.push(cycle);
        return;
    }
    if visited.iter().any(|entry| entry == node) {
        return;
    }
    visited.push(node.to_string());
    path.push(node.to_string());
    if let Some(targets) = graph.get(node) {
        for target in targets {
            find_cycle(target, graph, path, visited, cycles);
        }
    }
    path.pop();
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

/// Reads the corpus and reports every finding, without writing anything.
///
/// # Errors
///
/// Returns the typed error when a directory of the corpus cannot be read.
pub fn diagnose(project: &ProjectContext) -> Result<DoctorReport, DoctorError> {
    let prefix = project.config.task_prefix.as_deref().unwrap_or("task");
    let mut report = DoctorReport::default();
    report.reserved_task_prefix = reserved_task_prefix(prefix);
    let records = read_task_records(project, prefix, &mut report)?;
    report.duplicate_tasks = duplicate_groups(&records, prefix);
    report.self_dependencies = self_dependencies(&records, prefix);
    report.dependency_cycles = dependency_cycles(&records, prefix);

    let documents = read_content_identities(
        project,
        &project.backlog_path.join("docs"),
        None,
        &mut report.missing_document_ids,
        &mut report.unreadable_documents,
    )?;
    report.duplicate_documents = content_duplicate_groups(&documents);
    let decisions = read_content_identities(
        project,
        &project.backlog_path.join("decisions"),
        None,
        &mut report.missing_decision_ids,
        &mut report.unreadable_decisions,
    )?;
    report.duplicate_decisions = content_duplicate_groups(&decisions);
    let drafts = read_content_identities(
        project,
        &project.backlog_path.join("drafts"),
        Some(DRAFT_FILE_PREFIX),
        &mut Vec::new(),
        &mut report.unreadable_drafts,
    )?;
    report.duplicate_drafts = draft_duplicate_groups(&drafts);
    report.drifted_drafts = drifted_drafts(project)?;
    let (moves, blocked) = archived_task_moves(project, &records);
    report.archived_outside = moves;
    report.blocked_archived = blocked;
    Ok(report)
}

/// The draft files whose frontmatter identity disagrees with the file name.
fn drifted_drafts(project: &ProjectContext) -> Result<Vec<DriftedDraft>, DoctorError> {
    let mut drifted = Vec::new();
    let directory = project.backlog_path.join("drafts");
    for path in markdown_files(&directory)? {
        let relative_path = project_relative(project, &path);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                return Err(DoctorError::Io {
                    path: relative_path,
                    message: error.to_string(),
                });
            }
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let Some(frontmatter) = frontmatter_id(&text) else {
            continue;
        };
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !file_name.starts_with(DRAFT_FILE_PREFIX) {
            continue;
        }
        let Some(filename_id) = filename_identity(file_name) else {
            continue;
        };
        let frontmatter_id = canonical_task_id(&frontmatter, "draft");
        if frontmatter_id != filename_id {
            drifted.push(DriftedDraft {
                path: file_name.to_string(),
                frontmatter_id,
                filename_id,
            });
        }
    }
    Ok(drifted)
}

/// The task prefix that would collide with a reserved entity prefix.
fn reserved_task_prefix(prefix: &str) -> Option<String> {
    let normalized = prefix.trim().to_lowercase();
    if ["draft", "doc", "decision"].contains(&normalized.as_str()) {
        Some(prefix.trim().to_string())
    } else {
        None
    }
}

/// The order in which the records of one duplicate group are renumbered.
///
/// The record on the board keeps its identity; among archived records the
/// one stored outside the archive folder comes next, because that folder
/// always reserved its identities. Within one priority, the record whose
/// identity already matches the configured padding keeps the contested ID.
fn group_order(record: &TaskRecord, zero_padded_ids: Option<i64>) -> (u8, u8, String) {
    let priority = if !record.archived {
        0
    } else if record.outside_archive {
        1
    } else {
        2
    };
    let padding_rank = if matches_id_padding(&record.id, zero_padded_ids) {
        0
    } else {
        1
    };
    (priority, padding_rank, record.relative_path.clone())
}

/// Whether an identity is already written with the configured padding.
fn matches_id_padding(task_id: &str, zero_padded_ids: Option<i64>) -> bool {
    let Some(body) = task_id.split_once('-').map(|(_, body)| body) else {
        return false;
    };
    let segments: Vec<&str> = body.split('.').collect();
    if segments
        .iter()
        .any(|segment| segment.is_empty() || !segment.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return false;
    }
    match zero_padded_ids {
        Some(digits) if digits > 0 => segments.iter().enumerate().all(|(index, segment)| {
            let expected = if index == 0 { digits as usize } else { 2 };
            segment.len() == expected
        }),
        _ => segments.iter().all(|segment| {
            let stripped = segment.trim_start_matches('0');
            let stripped = if stripped.is_empty() { "0" } else { stripped };
            stripped == *segment
        }),
    }
}

/// The next free identity for a repair, using the configured prefix.
fn next_repair_id(occupied: &[String], prefix: &str) -> String {
    let mut highest = 0u64;
    for id in occupied {
        let canonical = canonical_task_id(id, prefix);
        let body = canonical
            .split_once('-')
            .map(|(_, body)| body.to_string())
            .unwrap_or_default();
        if let Ok(number) = body.parse::<u64>() {
            highest = highest.max(number);
        }
    }
    format!("{}-{}", prefix.to_uppercase(), highest + 1)
}

/// The file name a record takes when its identity changes.
fn target_file_name(file_name: &str, new_id: &str) -> Option<String> {
    let separator = file_name.find(" - ")?;
    let head = &file_name[..separator];
    let digits: String = head
        .rsplit('-')
        .next()
        .unwrap_or_default()
        .chars()
        .filter(|character| character.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        return None;
    }
    let new_head = match new_id.split_once('-') {
        Some((prefix, body)) => format!("{}-{body}", prefix.to_lowercase()),
        None => new_id.to_string(),
    };
    Some(format!("{new_head}{}", &file_name[separator..]))
}
/// Whether a frontmatter line declares the record identity itself.
fn is_frontmatter_id_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("id") else {
        return false;
    };
    rest.trim_start_matches([' ', '\t']).starts_with(':')
}

/// Finds the textual references to the duplicated identities.
fn find_references(project: &ProjectContext, ids: &[String]) -> Vec<ReferenceReview> {
    let mut reviews = Vec::new();
    if ids.is_empty() {
        return reviews;
    }
    let mut files = Vec::new();
    collect_markdown_files(&project.backlog_path, &mut files);
    files.sort();
    for path in files {
        let relative_path = project_relative(project, &path);
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        let mut in_frontmatter = text.starts_with("---");
        for (index, line) in text.lines().enumerate() {
            if in_frontmatter && index > 0 && line.trim_end() == "---" {
                in_frontmatter = false;
                continue;
            }
            if in_frontmatter && is_frontmatter_id_line(line) {
                continue;
            }
            let mut found: Vec<String> = Vec::new();
            for token in line.split(|character: char| {
                !character.is_ascii_alphanumeric() && character != '.' && character != '-'
            }) {
                let token = token.trim_end_matches('.');
                if token.is_empty() {
                    continue;
                }
                let canonical = canonical_task_id(token, "task");
                if ids.contains(&canonical) && !found.contains(&canonical) {
                    found.push(canonical);
                }
            }
            if !found.is_empty() {
                reviews.push(ReferenceReview {
                    path: relative_path.clone(),
                    line: index + 1,
                    text: line.trim().chars().take(240).collect(),
                    ids: found,
                });
            }
        }
    }
    reviews
}

/// Collects every Markdown file under one directory.
fn collect_markdown_files(directory: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_markdown_files(&path, files);
        } else if path.extension().is_some_and(|extension| extension == "md") {
            files.push(path);
        }
    }
}

/// Builds the repair plan for the current corpus, without writing anything.
///
/// # Errors
///
/// Returns the typed error when the corpus cannot be read.
pub fn preview_repair(project: &ProjectContext) -> Result<RepairPlan, DoctorError> {
    let prefix = project.config.task_prefix.as_deref().unwrap_or("task");
    let mut report = DoctorReport::default();
    let records = read_task_records(project, prefix, &mut report)?;
    let groups = duplicate_groups(&records, prefix);
    let mut plan = RepairPlan::default();
    let mut occupied: Vec<String> = records
        .iter()
        .map(|record| record.canonical_id.clone())
        .collect();
    for group in &groups {
        let mut members: Vec<&TaskRecord> = records
            .iter()
            .filter(|record| record.canonical_id == group.id)
            .collect();
        let zero_padded_ids = match &project.config.zero_padded_ids {
            Some(crate::config::ConfigNumber::Int(digits)) => Some(*digits),
            _ => None,
        };
        members.sort_by_key(|record| group_order(record, zero_padded_ids));
        for record in members.iter().skip(1) {
            let Some(file_name) = record.path.file_name().and_then(|name| name.to_str()) else {
                plan.blocked_reasons.push(format!(
                    "{}: task file has no local file name.",
                    record.relative_path
                ));
                continue;
            };
            let new_id = next_repair_id(&occupied, prefix);
            let Some(target_name) = target_file_name(file_name, &new_id) else {
                plan.blocked_reasons.push(format!(
                    "{}: filename and frontmatter ID do not identify the same task.",
                    record.relative_path
                ));
                continue;
            };
            let target = record
                .path
                .parent()
                .map(|parent| parent.join(&target_name))
                .unwrap_or_default();
            let target_relative = project_relative(project, &target);
            if fs::symlink_metadata(&target).is_ok() {
                plan.blocked_reasons
                    .push(format!("{target_relative}: target file already exists."));
                continue;
            }
            if replace_frontmatter_id(&record.text, &group.id, &new_id, prefix).is_err() {
                plan.blocked_reasons.push(format!(
                    "{}: task file could not be prepared for repair.",
                    record.relative_path
                ));
                continue;
            }
            plan.changes.push(DuplicateRepairChange {
                source_path: record.relative_path.clone(),
                target_path: target_relative,
                old_id: group.id.clone(),
                new_id: new_id.clone(),
            });
            occupied.push(new_id);
        }
    }
    let ids: Vec<String> = groups.iter().map(|group| group.id.clone()).collect();
    plan.references = find_references(project, &ids);
    let (moves, blocked) = archived_task_moves(project, &records);
    plan.archived_moves = moves;
    plan.blocked_reasons.extend(blocked);
    plan.source_digests = plan_source_digests(project, &plan);
    plan.fingerprint = plan_fingerprint(&plan);
    Ok(plan)
}

/// The digest of every source a plan touches, in the order the plan applies them.
fn plan_source_digests(project: &ProjectContext, plan: &RepairPlan) -> Vec<(String, String)> {
    let mut digests = Vec::new();
    for change in &plan.changes {
        digests.push((
            change.source_path.clone(),
            file_digest(project, &change.source_path),
        ));
    }
    for movement in &plan.archived_moves {
        digests.push((
            movement.source_path.clone(),
            file_digest(project, &movement.source_path),
        ));
    }
    digests
}

/// The digest of one corpus file, or of no bytes when the file cannot be read.
fn file_digest(project: &ProjectContext, relative_path: &str) -> String {
    let bytes = fs::read(project.root.join(relative_path)).unwrap_or_default();
    sha256_hex(&bytes)
}

/// The digest of the whole plan, so a corpus change that would alter any
/// rename the preview showed (a taken target, a newly occupied identity that
/// shifts the assigned ones) changes the fingerprint, like the groups,
/// changes and reference scan the oracle hashes.
fn plan_fingerprint(plan: &RepairPlan) -> String {
    let mut text = String::new();
    for change in &plan.changes {
        text.push_str(&format!(
            "change\t{}\t{}\t{}\t{}\n",
            change.source_path, change.target_path, change.old_id, change.new_id
        ));
    }
    for movement in &plan.archived_moves {
        text.push_str(&format!(
            "move\t{}\t{}\n",
            movement.source_path, movement.target_path
        ));
    }
    for (path, digest) in &plan.source_digests {
        text.push_str(path);
        text.push(':');
        text.push_str(digest);
        text.push('\n');
    }
    for reference in &plan.references {
        text.push_str(&format!(
            "reference\t{}\t{}\t{}\t{}\n",
            reference.path,
            reference.line,
            reference.text,
            reference.ids.join(",")
        ));
    }
    for reason in &plan.blocked_reasons {
        text.push_str(&format!("blocked\t{reason}\n"));
    }
    sha256_hex(text.as_bytes())
}

/// The first source whose bytes are not the ones the plan was built from.
fn changed_source(recorded: &[(String, String)], current: &[(String, String)]) -> String {
    for (path, digest) in current {
        let recorded_digest = recorded
            .iter()
            .find(|(recorded_path, _)| recorded_path == path)
            .map(|(_, recorded_digest)| recorded_digest.as_str());
        if recorded_digest != Some(digest.as_str()) {
            return path.clone();
        }
    }
    "<corpus>".to_string()
}
/// Applies a repair plan transactionally.
///
/// Every rename and move already applied is registered alongside the task
/// locks held for the transaction; the first candidate that fails rolls the
/// registry back in reverse order (restoring each renamed source from its
/// original bytes and moving each archived record back) and returns the
/// failure as an error, so a repair either renames everything the preview
/// showed or nothing at all.
///
/// # Errors
///
/// Returns the typed error when the corpus changed after the preview, cannot
/// be locked, or a candidate cannot be written (after rolling back).
pub fn apply_repair(
    project: &ProjectContext,
    plan: &RepairPlan,
) -> Result<RepairOutcome, DoctorError> {
    let prefix = project.config.task_prefix.as_deref().unwrap_or("task");
    let current_sources = plan_source_digests(project, plan);
    if current_sources != plan.source_digests {
        return Err(DoctorError::Changed {
            path: changed_source(&plan.source_digests, &current_sources),
        });
    }
    let create_guard = acquire_create_lock(project).map_err(|error| DoctorError::Lock { error })?;
    let mut outcome = RepairOutcome::default();
    // Everything applied so far, in application order. One task lock per
    // identity is held for the whole transaction (group members share the
    // contested identity, so they share its lock too), which keeps both the
    // writes and their rollback fenced.
    let mut applied_changes: Vec<(DuplicateRepairChange, Vec<u8>)> = Vec::new();
    let mut applied_moves: Vec<(ArchivedTaskMove, String)> = Vec::new();
    let mut held_locks: HashMap<String, TaskLockGuard> = HashMap::new();
    for change in &plan.changes {
        let source = project.root.join(&change.source_path);
        let target = project.root.join(&change.target_path);
        if !held_locks.contains_key(&change.old_id) {
            match acquire_task_lock(project, &change.old_id, &source) {
                Ok(guard) => {
                    held_locks.insert(change.old_id.clone(), guard);
                }
                Err(error) => {
                    return Err(repair_failure(
                        project,
                        &applied_changes,
                        &applied_moves,
                        &held_locks,
                        change.source_path.clone(),
                        error.to_string(),
                    ));
                }
            }
        }
        let guard = held_locks
            .get(&change.old_id)
            .expect("the lock for this identity was just acquired");
        let step = (|| -> Result<Vec<u8>, String> {
            let bytes = fs::read(&source).map_err(|error| error.to_string())?;
            let text = String::from_utf8(bytes.clone())
                .map_err(|_| "the file is not valid UTF-8".to_string())?;
            let next_text = replace_frontmatter_id(&text, &change.old_id, &change.new_id, prefix)?;
            let preimage = sha256_hex(&bytes);
            let verify_owner = || -> Result<(), MutationError> {
                guard.ensure_owned().map_err(MutationError::Lock)?;
                create_guard.ensure_owned().map_err(MutationError::Lock)?;
                Ok(())
            };
            let changed = || MutationError::TaskChanged {
                id: change.old_id.clone(),
            };
            let spec = AtomicWrite {
                expected_preimage: &preimage,
                verify_owner: &verify_owner,
                changed: &changed,
            };
            write_document_atomically(&source, &target, &next_text, &spec)
                .map_err(|error| error.to_string())?;
            Ok(bytes)
        })();
        match step {
            Ok(bytes) => {
                outcome.repaired.push(change.clone());
                applied_changes.push((change.clone(), bytes));
            }
            Err(reason) => {
                return Err(repair_failure(
                    project,
                    &applied_changes,
                    &applied_moves,
                    &held_locks,
                    change.source_path.clone(),
                    reason,
                ));
            }
        }
    }
    for movement in &plan.archived_moves {
        let source = project.root.join(&movement.source_path);
        let target = project.root.join(&movement.target_path);
        let task_id = source
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(|stem| stem.split(" - ").next().unwrap_or(stem).to_string())
            .unwrap_or_default();
        if !held_locks.contains_key(&task_id) {
            match acquire_task_lock(project, &task_id, &source) {
                Ok(guard) => {
                    held_locks.insert(task_id.clone(), guard);
                }
                Err(error) => {
                    return Err(repair_failure(
                        project,
                        &applied_changes,
                        &applied_moves,
                        &held_locks,
                        movement.source_path.clone(),
                        error.to_string(),
                    ));
                }
            }
        }
        let guard = held_locks
            .get(&task_id)
            .expect("the lock for this identity was just acquired");
        let step = (|| -> Result<(), String> {
            let bytes = fs::read(&source).map_err(|error| error.to_string())?;
            if String::from_utf8(bytes).is_err() {
                return Err("the file is not valid UTF-8".to_string());
            }
            let verify_owner = || -> Result<(), LifecycleError> {
                guard.ensure_owned()?;
                create_guard.ensure_owned()?;
                Ok(())
            };
            let file_name = movement
                .target_path
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_string();
            move_record(
                &source,
                &target,
                || LifecycleError::FileExists {
                    id: task_id.clone(),
                    operation: "archive",
                    file_name: file_name.clone(),
                },
                &verify_owner,
            )
            .map_err(|error| error.to_string())?;
            Ok(())
        })();
        match step {
            Ok(()) => {
                outcome.moved.push(movement.clone());
                applied_moves.push((movement.clone(), task_id.clone()));
            }
            Err(reason) => {
                return Err(repair_failure(
                    project,
                    &applied_changes,
                    &applied_moves,
                    &held_locks,
                    movement.source_path.clone(),
                    reason,
                ));
            }
        }
    }
    outcome.blocked_reasons = plan.blocked_reasons.clone();
    Ok(outcome)
}

/// Rolls back everything a failed repair already applied and builds the error
/// that reports the failure, naming any rollback step that could not finish
/// instead of hiding the files it left behind.
fn repair_failure(
    project: &ProjectContext,
    applied_changes: &[(DuplicateRepairChange, Vec<u8>)],
    applied_moves: &[(ArchivedTaskMove, String)],
    held_locks: &HashMap<String, TaskLockGuard>,
    path: String,
    reason: String,
) -> DoctorError {
    let mut issues = Vec::new();
    for (movement, task_id) in applied_moves.iter().rev() {
        match held_locks.get(task_id) {
            Some(guard) => {
                if let Err(issue) = rollback_move(project, movement, guard) {
                    issues.push(issue);
                }
            }
            None => issues.push(format!(
                "the lock for {task_id} is no longer held; moved file {} was left in place",
                movement.target_path
            )),
        }
    }
    for (change, bytes) in applied_changes.iter().rev() {
        match held_locks.get(&change.old_id) {
            Some(guard) => {
                if let Err(issue) = rollback_change(project, change, bytes, guard) {
                    issues.push(issue);
                }
            }
            None => issues.push(format!(
                "the lock for {} is no longer held; repaired target {} was left in place",
                change.old_id, change.target_path
            )),
        }
    }
    let message = if issues.is_empty() {
        reason
    } else {
        format!(
            "{reason}\nRollback could not fully restore the corpus:\n- {}",
            issues.join("\n- ")
        )
    };
    DoctorError::Io { path, message }
}

/// Restores one renamed record from its original bytes and removes the
/// repaired target, refusing to overwrite a source recreated meanwhile.
fn rollback_change(
    project: &ProjectContext,
    change: &DuplicateRepairChange,
    bytes: &[u8],
    guard: &TaskLockGuard,
) -> Result<(), String> {
    guard.ensure_owned().map_err(|error| error.to_string())?;
    let source = project.root.join(&change.source_path);
    let target = project.root.join(&change.target_path);
    if fs::symlink_metadata(&source).is_ok() {
        return Err(format!(
            "source {} was recreated during repair; target {} was left in place",
            change.source_path, change.target_path
        ));
    }
    let file_name = source
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let temp = source
        .parent()
        .map(|parent| parent.join(format!(".hodei-boards-rollback-{file_name}")))
        .unwrap_or_else(|| source.clone());
    let restore = fs::write(&temp, bytes).and_then(|()| fs::rename(&temp, &source));
    if let Err(error) = restore {
        let _ = fs::remove_file(&temp);
        return Err(format!("could not restore {}: {error}", change.source_path));
    }
    fs::remove_file(&target).map_err(|error| {
        format!(
            "restored {} but could not remove repaired target {}: {error}",
            change.source_path, change.target_path
        )
    })
}

/// Moves one archived record back to its source path, refusing to overwrite
/// a source recreated meanwhile.
fn rollback_move(
    project: &ProjectContext,
    movement: &ArchivedTaskMove,
    guard: &TaskLockGuard,
) -> Result<(), String> {
    guard.ensure_owned().map_err(|error| error.to_string())?;
    let source = project.root.join(&movement.source_path);
    let target = project.root.join(&movement.target_path);
    if fs::symlink_metadata(&source).is_ok() {
        return Err(format!(
            "source {} was recreated during repair; moved file {} was left in place",
            movement.source_path, movement.target_path
        ));
    }
    fs::rename(&target, &source).map_err(|error| {
        format!(
            "could not move {} back to {}: {error}",
            movement.target_path, movement.source_path
        )
    })
}

/// Selects the terminal records that a cleanup would archive.
///
/// # Errors
///
/// Returns the typed error when the corpus cannot be read.
pub fn select_cleanup_candidates(
    project: &ProjectContext,
    age_days: u32,
) -> Result<Vec<Task>, DoctorError> {
    let mut report = DoctorReport::default();
    let records = read_task_records(project, "task", &mut report)?;
    let cutoff = cutoff_date(age_days);
    let mut candidates = Vec::new();
    for record in records {
        if record.archived {
            continue;
        }
        let Ok(task) = parse_task(&record.text, Some(&record.path)) else {
            continue;
        };
        if !crate::task::is_terminal_status(&task.status, &project.config) {
            continue;
        }
        if age_days > 0 {
            let stamp = task
                .updated_date
                .as_deref()
                .unwrap_or(task.created_date.as_str());
            if stamp.len() < 10 || &stamp[..10] >= cutoff.as_str() {
                continue;
            }
        }
        candidates.push(task);
    }
    candidates.sort_by(|left, right| compare_task_ids(&left.id, &right.id));
    Ok(candidates)
}

/// The UTC date of today minus the given number of days.
fn cutoff_date(age_days: u32) -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let days = (seconds / 86_400) as i64 - i64::from(age_days);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The civil date of a number of days since the Unix epoch.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

/// Archives the selected terminal records.
///
/// # Errors
///
/// Returns the typed error when the corpus cannot be locked or read.
pub fn cleanup(
    project: &ProjectContext,
    request: CleanupRequest,
) -> Result<CleanupOutcome, DoctorError> {
    let candidates = select_cleanup_candidates(project, request.age_days)?;
    let mut outcome = CleanupOutcome {
        candidates: candidates.iter().map(|task| task.id.clone()).collect(),
        ..CleanupOutcome::default()
    };
    if !request.confirmed || request.dry_run {
        outcome.cancelled = !request.confirmed;
        return Ok(outcome);
    }
    for task in candidates {
        match crate::lifecycle::archive_task(project, &task.id) {
            Ok(_) => outcome.archived.push(task.id.clone()),
            Err(error) => {
                let reason = error.to_string();
                if reason.contains("no longer") {
                    outcome.skipped.push((task.id.clone(), reason));
                } else {
                    outcome.failed.push((task.id.clone(), reason));
                }
            }
        }
    }
    Ok(outcome)
}

/// Archives the given terminal records that are still on the board.
///
/// # Errors
///
/// Returns the typed error when the corpus cannot be read.
pub fn archive_terminal_tasks(
    project: &ProjectContext,
    task_ids: &[String],
) -> Result<CleanupOutcome, DoctorError> {
    const LEFT_THE_BOARD: &str = "it is no longer on the board";
    let mut outcome = CleanupOutcome {
        candidates: task_ids.to_vec(),
        ..CleanupOutcome::default()
    };
    for requested in task_ids {
        match find_task(project, requested) {
            Ok(task) if task.archived => {
                outcome
                    .skipped
                    .push((requested.clone(), LEFT_THE_BOARD.to_string()));
            }
            Ok(task) if !crate::task::is_terminal_status(&task.status, &project.config) => {
                outcome.skipped.push((
                    requested.clone(),
                    format!("its status is now {}", task.status),
                ));
            }
            Ok(_) => match archive_task(project, requested) {
                Ok(_) => outcome.archived.push(requested.clone()),
                Err(
                    LifecycleError::TaskNotFound { .. } | LifecycleError::ArchivedReadOnly { .. },
                ) => {
                    outcome
                        .skipped
                        .push((requested.clone(), LEFT_THE_BOARD.to_string()));
                }
                Err(error) => outcome.failed.push((requested.clone(), error.to_string())),
            },
            Err(LifecycleError::TaskNotFound { .. }) => {
                outcome
                    .skipped
                    .push((requested.clone(), LEFT_THE_BOARD.to_string()));
            }
            Err(error) => outcome.failed.push((requested.clone(), error.to_string())),
        }
    }
    Ok(outcome)
}
