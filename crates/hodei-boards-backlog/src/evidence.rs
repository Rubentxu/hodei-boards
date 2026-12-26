//! File-backed evidence store and derived views (HDB-31 / AG-03).
//!
//! Records live outside the canonical task files, under
//! `<backlog>/.evidence/<task-id>.json`, so recording evidence never
//! rewrites a task file, never renumbers its criteria and never
//! changes its status (AC4). One file per task contains only that
//! task's records: a view can therefore never leak another task's
//! evidence, and the hosted gate only has to decide whether the
//! requested task itself is visible before the file is read.
//!
//! Criterion identities are recomputed from the currently observed
//! task text on every view (AC1); no cache is trusted. Artifact
//! locators are resolved against the current project root on every
//! view and availability is never presumed from having a URL (AC5).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use hodei_boards_core::{
    build_report, build_report_with_freshness_and_rewrites, criterion_identity,
    validate_references, ArtifactState, CurrentCriterion, EvidenceError, EvidenceExport,
    EvidenceRecord, EvidenceReport, ExecutionResult, FreshnessRequirement, RecordKind,
    RecordOrigin, RewritePair, SupportFreshness, EVIDENCE_SCHEMA_VERSION,
};
use serde::{Deserialize, Serialize};

use crate::claims::{now_unix, task_revision};
use crate::project::ProjectContext;
use crate::status_callback::CallbackProfile;
use crate::task::Task;

/// Failure of an evidence store operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceStoreError {
    /// Shared evidence-contract failure.
    Evidence(EvidenceError),
    /// Filesystem failure (a corrupt evidence file fails closed and
    /// is never read as "no evidence").
    Io {
        /// Path involved.
        path: String,
        /// Message.
        message: String,
    },
    /// The per-task evidence mutex was held past the timeout.
    LockTimeout {
        /// Task whose evidence file timed out.
        task_id: String,
    },
    /// A record with this id already exists for the task.
    DuplicateId(String),
    /// The exported task id does not match the destination task.
    TaskMismatch {
        /// Task named by the export.
        exported: String,
        /// Destination task.
        destination: String,
    },
}

impl fmt::Display for EvidenceStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Evidence(error) => write!(f, "{error}"),
            Self::Io { path, message } => write!(f, "Cannot access {path}: {message}"),
            Self::LockTimeout { task_id } => {
                write!(
                    f,
                    "evidence lock for {task_id} was held past the timeout; retry"
                )
            }
            Self::DuplicateId(id) => write!(f, "evidence record {id} already exists"),
            Self::TaskMismatch {
                exported,
                destination,
            } => write!(
                f,
                "exported evidence is for {exported}, not for {destination}"
            ),
        }
    }
}

impl std::error::Error for EvidenceStoreError {}

impl From<EvidenceError> for EvidenceStoreError {
    fn from(error: EvidenceError) -> Self {
        Self::Evidence(error)
    }
}

fn io(path: &Path, error: impl fmt::Display) -> EvidenceStoreError {
    EvidenceStoreError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// On-disk shape of one task's evidence file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TaskEvidenceFile {
    /// File format version.
    schema_version: u32,
    /// Visible task identifier this file belongs to.
    task_id: String,
    /// Stored records in recording order.
    records: Vec<EvidenceRecord>,
}

static WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

struct EvidenceMutex {
    dir: PathBuf,
}

impl EvidenceMutex {
    fn acquire(dir: PathBuf, task_id: &str) -> Result<Self, EvidenceStoreError> {
        // A planted symlink at the lock path must never redirect
        // lock creation outside the evidence directory (HDB-33).
        if let Ok(metadata) = fs::symlink_metadata(&dir) {
            if metadata.file_type().is_symlink() {
                return Err(io(&dir, "evidence lock path is a symbolic link"));
            }
        }
        if let Some(parent) = dir.parent() {
            fs::create_dir_all(parent).map_err(|error| io(parent, error))?;
        }
        let started = Instant::now();
        loop {
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self { dir }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if started.elapsed() >= Duration::from_secs(5) {
                        return Err(EvidenceStoreError::LockTimeout {
                            task_id: task_id.to_string(),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(io(&dir, error)),
            }
        }
    }
}

impl Drop for EvidenceMutex {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.dir);
    }
}

/// Durable compatible-profile evidence store under one backlog
/// directory. The hosted profile reads the same files through its
/// visibility gate; it never writes through this store.
#[derive(Debug, Clone)]
pub struct FileEvidenceStore {
    backlog_path: PathBuf,
}

impl FileEvidenceStore {
    /// Builds a store for an explicit backlog path.
    #[must_use]
    pub fn new(backlog_path: impl Into<PathBuf>) -> Self {
        Self {
            backlog_path: backlog_path.into(),
        }
    }

    /// Builds a store for a project context.
    #[must_use]
    pub fn for_project(project: &ProjectContext) -> Self {
        Self::new(project.backlog_path.clone())
    }

    fn evidence_dir(&self) -> PathBuf {
        self.backlog_path.join(".evidence")
    }

    /// Validates that the evidence directory is a real directory
    /// directly inside the backlog directory (HDB-33 / HST-05). A
    /// hostile checkout can plant `.evidence` as a symlink to the
    /// outside; reads and writes must fail closed instead of
    /// following it. Returns the directory when confined.
    fn confined_evidence_dir(&self, create: bool) -> Result<PathBuf, EvidenceStoreError> {
        let dir = self.evidence_dir();
        match fs::symlink_metadata(&dir) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(io(&dir, "evidence directory is a symbolic link"));
                }
                if !metadata.is_dir() {
                    return Err(io(&dir, "evidence path is not a directory"));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Ok(dir);
                }
                fs::create_dir_all(&dir).map_err(|error| io(&dir, error))?;
            }
            Err(error) => return Err(io(&dir, error)),
        }
        let canonical_dir = fs::canonicalize(&dir).map_err(|error| io(&dir, error))?;
        let canonical_backlog =
            fs::canonicalize(&self.backlog_path).map_err(|error| io(&self.backlog_path, error))?;
        if canonical_dir != canonical_backlog.join(".evidence") {
            return Err(io(
                &dir,
                "evidence directory resolves outside the backlog directory",
            ));
        }
        Ok(dir)
    }

    /// Refuses a record file that exists as a symlink: evidence
    /// reads and writes never follow a planted link (HDB-33).
    fn ensure_record_not_symlink(&self, task_id: &str) -> Result<(), EvidenceStoreError> {
        let path = self.record_path(task_id);
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            if metadata.file_type().is_symlink() {
                return Err(io(&path, "evidence record path is a symbolic link"));
            }
        }
        Ok(())
    }

    fn file_name(task_id: &str) -> String {
        let sanitized: String = task_id
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || character == '-' || character == '_' {
                    character
                } else {
                    '_'
                }
            })
            .collect();
        format!("{sanitized}.json")
    }

    /// Path of the record file of one task (`.evidence/<task>.json`).
    #[must_use]
    pub fn record_path(&self, task_id: &str) -> PathBuf {
        self.evidence_dir().join(Self::file_name(task_id))
    }

    /// Evidence directory of this store (`.evidence`).
    #[must_use]
    pub fn evidence_dir_path(&self) -> PathBuf {
        self.evidence_dir()
    }

    fn mutex_path(&self, task_id: &str) -> PathBuf {
        self.evidence_dir()
            .join(format!("{}.mutex", Self::file_name(task_id)))
    }

    /// Reads all records of one task. A missing file means no
    /// evidence yet; a corrupt file fails closed.
    pub fn load(&self, task_id: &str) -> Result<Vec<EvidenceRecord>, EvidenceStoreError> {
        self.confined_evidence_dir(false)?;
        self.ensure_record_not_symlink(task_id)?;
        let path = self.record_path(task_id);
        match fs::read_to_string(&path) {
            Ok(content) => {
                let file: TaskEvidenceFile =
                    serde_json::from_str(&content).map_err(|error| io(&path, error))?;
                if file.schema_version != EVIDENCE_SCHEMA_VERSION || file.task_id != task_id {
                    return Err(io(&path, "evidence file identity mismatch"));
                }
                for record in &file.records {
                    record.validate()?;
                }
                Ok(file.records)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(io(&path, error)),
        }
    }

    fn write_all(
        &self,
        task_id: &str,
        records: &[EvidenceRecord],
    ) -> Result<(), EvidenceStoreError> {
        let dir = self.confined_evidence_dir(true)?;
        self.ensure_record_not_symlink(task_id)?;
        let path = self.record_path(task_id);
        let counter = WRITE_COUNTER.fetch_add(1, Ordering::SeqCst);
        let tmp = dir.join(format!(
            ".{}.{task_id}.{}.{}-{counter}.tmp",
            Self::file_name(task_id),
            std::process::id(),
            now_unix()
        ));
        let file = TaskEvidenceFile {
            schema_version: EVIDENCE_SCHEMA_VERSION,
            task_id: task_id.to_string(),
            records: records.to_vec(),
        };
        let content = serde_json::to_string_pretty(&file).map_err(|error| io(&path, error))?;
        fs::write(&tmp, content).map_err(|error| io(&tmp, error))?;
        fs::rename(&tmp, &path).map_err(|error| {
            let _ = fs::remove_file(&tmp);
            io(&path, error)
        })
    }

    /// Appends one validated record under the per-task mutex.
    /// References must already exist in this task's store.
    pub fn append(&self, record: EvidenceRecord) -> Result<EvidenceRecord, EvidenceStoreError> {
        record.validate()?;
        self.confined_evidence_dir(true)?;
        let task_id = record.task_id.clone();
        let _mutex = EvidenceMutex::acquire(self.mutex_path(&task_id), &task_id)?;
        let mut records = self.load(&task_id)?;
        let known: BTreeSet<String> = records.iter().map(|existing| existing.id.clone()).collect();
        if known.contains(&record.id) {
            return Err(EvidenceStoreError::DuplicateId(record.id.clone()));
        }
        validate_references(&record.references, &known)?;
        records.push(record.clone());
        self.write_all(&task_id, &records)?;
        Ok(record)
    }

    /// Merges an imported export into this task's store (AC5).
    ///
    /// Destination task id must match. Ids colliding with records
    /// already present are reminted and references remapped;
    /// references to records outside the export are refused. Every
    /// merged record becomes `imported` origin: the import alone can
    /// never make it `verified` in this destination.
    pub fn import_export(
        &self,
        export: &EvidenceExport,
        destination_task_id: &str,
    ) -> Result<Vec<EvidenceRecord>, EvidenceStoreError> {
        export.validate()?;
        if export.task_id != destination_task_id {
            return Err(EvidenceStoreError::TaskMismatch {
                exported: export.task_id.clone(),
                destination: destination_task_id.to_string(),
            });
        }
        self.confined_evidence_dir(true)?;
        let _mutex =
            EvidenceMutex::acquire(self.mutex_path(destination_task_id), destination_task_id)?;
        let mut records = self.load(destination_task_id)?;
        let mut known: BTreeSet<String> =
            records.iter().map(|existing| existing.id.clone()).collect();
        let export_ids: BTreeSet<String> = export
            .records
            .iter()
            .map(|record| record.id.clone())
            .collect();
        let mut remap: BTreeMap<String, String> = BTreeMap::new();
        let mut merged: Vec<EvidenceRecord> = Vec::with_capacity(export.records.len());
        for (position, source) in export.records.iter().enumerate() {
            let mut record = source.clone();
            record.origin = RecordOrigin::Imported {
                from_source: export.source_id.clone(),
            };
            if known.contains(&record.id) {
                let minted = mint_record_id(&record, records.len() + merged.len(), position);
                remap.insert(record.id.clone(), minted.clone());
                record.id = minted;
            }
            record.references = record
                .references
                .iter()
                .map(|reference| {
                    if export_ids.contains(reference) {
                        remap
                            .get(reference)
                            .cloned()
                            .unwrap_or_else(|| reference.clone())
                    } else {
                        reference.clone()
                    }
                })
                .collect();
            record.validate()?;
            known.insert(record.id.clone());
            merged.push(record);
        }
        // Forward references inside one export resolve against the
        // merged set, not the arrival order.
        let merged_ids: BTreeSet<String> = merged.iter().map(|record| record.id.clone()).collect();
        for record in &merged {
            validate_references(&record.references, &merged_ids)?;
        }
        let mut all = records.clone();
        all.extend(merged.clone());
        // Re-validate the whole file before writing: fail closed.
        let all_ids: BTreeSet<String> = all.iter().map(|record| record.id.clone()).collect();
        for record in &all {
            validate_references(&record.references, &all_ids)?;
        }
        self.write_all(destination_task_id, &all)?;
        Ok(merged)
    }
}

/// Mints a store-unique record id from the record's binding fields,
/// the current clock and process-local counters. Ids are opaque;
/// uniqueness inside one task file is what the store enforces.
#[must_use]
pub fn mint_record_id(record: &EvidenceRecord, existing_count: usize, sequence: usize) -> String {
    let counter = WRITE_COUNTER.fetch_add(1, Ordering::SeqCst);
    let seed = format!(
        "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
        record.task_id,
        record.criterion_hash,
        record.kind.as_str(),
        record.producer,
        record.method,
        record
            .result
            .map_or_else(|| String::new(), |result| result.as_str().to_string()),
        record.recorded_at,
        existing_count,
        sequence,
        std::process::id(),
        counter
    );
    format!(
        "ev-{}",
        &hodei_boards_core::sha256_hex(seed.as_bytes())[..32]
    )
}

/// Current criteria of a task as observed now: presentation index
/// plus text. Identities are recomputed from this text on every use.
#[must_use]
pub fn current_criteria(task: &Task) -> Vec<CurrentCriterion> {
    task.acceptance_criteria_items
        .iter()
        .map(|item| CurrentCriterion {
            index: item.index,
            text: item.text.clone(),
        })
        .collect()
}

/// Resolves one artifact locator against the current destination
/// root. Remote URLs are `Unchecked` in the local profile:
/// availability is never presumed from having a URL (AC5).
///
/// Confinement (HDB-33 / HST-05): a locator resolves only inside
/// the canonical root. Absolute locators and parent components are
/// refused lexically before any filesystem call, and each existing
/// component is inspected without following symbolic links, so a
/// locator naming a path outside the root (directly or through a
/// planted symlink) is never stat'ed and always reports
/// `Unavailable` — no existence oracle for external paths.
#[must_use]
pub fn artifact_state(root: &Path, locator: &str) -> ArtifactState {
    if locator.starts_with("http://") || locator.starts_with("https://") {
        return ArtifactState::Unchecked;
    }
    let locator_path = Path::new(locator);
    if locator_path.is_absolute() {
        return ArtifactState::Unavailable;
    }
    let Ok(canonical_root) = fs::canonicalize(root) else {
        return ArtifactState::Unavailable;
    };
    let mut candidate = canonical_root;
    for component in locator_path.components() {
        match component {
            std::path::Component::Normal(part) => {
                candidate.push(part);
                match fs::symlink_metadata(&candidate) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        return ArtifactState::Unavailable;
                    }
                    Ok(_) => {}
                    Err(_) => return ArtifactState::Unavailable,
                }
            }
            std::path::Component::CurDir => {}
            _ => return ArtifactState::Unavailable,
        }
    }
    match fs::symlink_metadata(&candidate) {
        Ok(metadata) if metadata.is_file() => ArtifactState::Available,
        _ => ArtifactState::Unavailable,
    }
}

/// Builds the derived evidence report for one loaded task against
/// its stored records and a root for artifact resolution (the
/// project root locally; the source root on hosted reads).
#[must_use]
pub fn report_with(
    task: &Task,
    records: &[EvidenceRecord],
    artifact_root: &Path,
) -> EvidenceReport {
    let current = current_criteria(task);
    build_report(
        &task.id,
        task_revision(task),
        &task.status,
        &current,
        records,
        |locator| artifact_state(artifact_root, locator),
    )
}

/// Captured commit rewrites of this clone (HDB-82), read from the
/// local Git registry recorded from `post-rewrite` events.
///
/// A missing registry (or a project outside Git) yields no pairs;
/// a corrupt registry fails closed with a typed error instead of
/// silently accrediting supports a captured rewrite superseded.
/// Explicit-records reports ([`report_with`]) never consult the
/// registry: their caller owns the context.
fn captured_rewrite_pairs(
    project: &ProjectContext,
) -> Result<Vec<RewritePair>, EvidenceStoreError> {
    let common_dir = match &project.checkout {
        Some(checkout) => checkout.common_dir.clone(),
        None => crate::project::CheckoutIdentity::capture_at(&project.root)
            .and_then(|identity| identity.common_dir),
    };
    let Some(common_dir) = common_dir else {
        return Ok(Vec::new());
    };
    let links = crate::git_events::load_git_registry(&common_dir).map_err(|error| {
        EvidenceStoreError::Io {
            path: crate::git_events::git_registry_path(&common_dir)
                .display()
                .to_string(),
            message: error.to_string(),
        }
    })?;
    Ok(crate::git_events::rewrite_pairs_from_links(&links))
}

/// Loads the store of `project` and builds the report for `task`,
/// honouring the clone's captured commit rewrites (HDB-82).
pub fn report_for(
    project: &ProjectContext,
    task: &Task,
) -> Result<EvidenceReport, EvidenceStoreError> {
    let store = FileEvidenceStore::for_project(project);
    let records = store.load(&task.id)?;
    let rewrites = captured_rewrite_pairs(project)?;
    Ok(report_with_freshness_and_rewrites(
        task,
        &records,
        &project.root,
        None,
        None,
        &rewrites,
    ))
}

/// Builds the report for already-loaded records observing
/// `current_code_revision` and optionally demanding revision
/// freshness (HDB-53). `current_code_revision` is observed by the
/// caller context; passing `None` observes none and never presumes
/// one. With `freshness = None` the derived states are exactly
/// those of [`report_with`].
#[must_use]
pub fn report_with_freshness(
    task: &Task,
    records: &[EvidenceRecord],
    artifact_root: &Path,
    current_code_revision: Option<String>,
    freshness: Option<&FreshnessRequirement>,
) -> EvidenceReport {
    report_with_freshness_and_rewrites(
        task,
        records,
        artifact_root,
        current_code_revision,
        freshness,
        &[],
    )
}

/// Builds the report for already-loaded records observing
/// `current_code_revision`, optionally demanding revision
/// freshness (HDB-53), and honouring captured commit rewrites
/// (HDB-82) supplied by the caller.
#[must_use]
pub fn report_with_freshness_and_rewrites(
    task: &Task,
    records: &[EvidenceRecord],
    artifact_root: &Path,
    current_code_revision: Option<String>,
    freshness: Option<&FreshnessRequirement>,
    rewrites: &[RewritePair],
) -> EvidenceReport {
    let current = current_criteria(task);
    build_report_with_freshness_and_rewrites(
        &task.id,
        task_revision(task),
        &task.status,
        &current,
        records,
        |locator| artifact_state(artifact_root, locator),
        current_code_revision,
        freshness,
        rewrites,
    )
}

/// Loads the store of `project` and builds the report for `task`
/// observing `current_code_revision` and optionally demanding
/// revision freshness (HDB-53).
pub fn report_for_with_freshness(
    project: &ProjectContext,
    task: &Task,
    current_code_revision: Option<String>,
    freshness: Option<&FreshnessRequirement>,
) -> Result<EvidenceReport, EvidenceStoreError> {
    let store = FileEvidenceStore::for_project(project);
    let records = store.load(&task.id)?;
    let rewrites = captured_rewrite_pairs(project)?;
    Ok(report_with_freshness_and_rewrites(
        task,
        &records,
        &project.root,
        current_code_revision,
        freshness,
        &rewrites,
    ))
}

/// Executes one support command in `cwd` under a trust profile
/// and maps its process exit to a result. This is the only path
/// that may mint `observed` knowledge: the PASS identifies a
/// command that really ran here. Non-local profiles (hosted)
/// never spawn anything and report `Blocked` (HDB-33 / HST-05).
#[must_use]
pub fn execute_command_with_profile(
    profile: CallbackProfile,
    cwd: &Path,
    command: &str,
) -> (i32, ExecutionResult) {
    if !profile.allows_status_callbacks() {
        return (-1, ExecutionResult::Blocked);
    }
    let outcome = Command::new("sh")
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    match outcome {
        Ok(status) => {
            let code = status.code().unwrap_or(-1);
            let result = if status.success() {
                ExecutionResult::Pass
            } else {
                ExecutionResult::Fail
            };
            (code, result)
        }
        Err(_) => (-1, ExecutionResult::Blocked),
    }
}

/// Executes one support command under the local compatible
/// profile (the CLI `--run` surface). Hosted composition must use
/// [`execute_command_with_profile`] with `CallbackProfile::Hosted`
/// or refuse the operation before reaching this function.
#[must_use]
pub fn execute_command(cwd: &Path, command: &str) -> (i32, ExecutionResult) {
    execute_command_with_profile(CallbackProfile::LocalCompatible, cwd, command)
}

/// Exports one task's records as a portable document (AC5). The
/// caller decides authorization (local profile: the operator's own
/// project; hosted: only after the visibility gate).
#[must_use]
pub fn build_export(
    task_id: &str,
    source_id: Option<String>,
    records: &[EvidenceRecord],
) -> EvidenceExport {
    EvidenceExport {
        schema_version: EVIDENCE_SCHEMA_VERSION,
        task_id: task_id.to_string(),
        source_id,
        exported_at: now_unix(),
        records: records.to_vec(),
    }
}

/// Whether a record kind can be created through the declared
/// (non-executing) path. Supports created that way stay `declared`.
#[must_use]
pub const fn kind_is_support(kind: RecordKind) -> bool {
    matches!(kind, RecordKind::Support)
}

fn render_record_line(record: &EvidenceRecord) -> String {
    let mut line = format!(
        "  - [{}] {} producer={} method={} knowledge={}",
        record.kind.as_str(),
        record.id,
        record.producer,
        record.method,
        record.knowledge_class.as_str()
    );
    if let Some(result) = record.result {
        line.push_str(&format!(" result={}", result.as_str()));
    }
    if let Some(verdict) = record.verdict {
        line.push_str(&format!(" verdict={}", verdict.as_str()));
    }
    if !record.references.is_empty() {
        line.push_str(&format!(" refs={}", record.references.join(",")));
    }
    if !record.artifacts.is_empty() {
        line.push_str(&format!(" artifacts={}", record.artifacts.join(",")));
    }
    line
}

/// Renders the plain-text evidence view shared by CLI/MCP/API:
/// current criteria with derived states, then historical identities
/// preserved without reassignment. `NOT_RUN`, `BLOCKED` and `STALE`
/// are printed as themselves and never as a pass.
#[must_use]
pub fn render_report_plain(report: &EvidenceReport) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "Evidence for {} (status {}, revision {}, code-revision {})",
        report.task_id,
        report.task_status,
        report.task_revision.as_deref().unwrap_or("unknown"),
        report.current_code_revision.as_deref().unwrap_or("unknown")
    ));
    if let Some(required) = &report.required_freshness {
        lines.push(format!(
            "Freshness required: task-revision={} code-revision={}",
            required.task_revision.as_deref().unwrap_or("any"),
            required.code_revision.as_deref().unwrap_or("any")
        ));
    }
    for group in &report.criteria {
        let index = group.current_index.unwrap_or(0);
        lines.push(format!(
            "Criterion #{} [{}] {}",
            index, group.criterion_hash, group.criterion_text
        ));
        render_group_body(&mut lines, group);
        let verdict = if group.fulfilled_by_verified_support {
            "fulfilled-by-verified-support"
        } else {
            "not-fulfilled"
        };
        lines.push(format!("  criterion: {verdict}"));
    }
    if report.criteria.is_empty() {
        lines.push("No criteria in the current task text.".to_string());
    }
    if !report.historical.is_empty() {
        lines.push("Historical (no longer in current text; never reassigned):".to_string());
        for group in &report.historical {
            lines.push(format!(
                "Criterion [{}] {}",
                group.criterion_hash, group.criterion_text
            ));
            render_group_body(&mut lines, group);
        }
    }
    lines.join("\n")
}

fn render_group_body(lines: &mut Vec<String>, group: &hodei_boards_core::CriterionGroup) {
    for support in &group.supports {
        let mut line = format!(
            "{} state={}",
            render_record_line(&support.record),
            support.derived_state.as_str()
        );
        if support.freshness != SupportFreshness::Unknown {
            line.push_str(&format!(" freshness={}", support.freshness.as_str()));
        }
        if let Some(superseded_by) = &support.superseded_by {
            line.push_str(&format!(
                " rewrite=superseded superseded-by={superseded_by}"
            ));
        }
        if let Some(code_revision) = &support.record.code_revision {
            line.push_str(&format!(" code-revision={code_revision}"));
        }
        lines.push(line);
    }
    for claim in &group.claims {
        lines.push(format!(
            "{} state=declared-claim",
            render_record_line(claim)
        ));
    }
    for evaluation in &group.evaluations {
        lines.push(render_record_line(evaluation));
    }
    for acceptance in &group.acceptances {
        let acceptor = acceptance
            .record
            .acceptor
            .as_ref()
            .map_or_else(|| "?".to_string(), |principal| principal.subject.clone());
        lines.push(format!(
            "{} accepted-by={} confirmation={}",
            render_record_line(&acceptance.record),
            acceptor,
            acceptance.confirmation.as_str()
        ));
    }
}

/// Criterion identity of the `position`-th (1-based) current
/// criterion of `task`, when it exists.
#[must_use]
pub fn criterion_at(task: &Task, position: u32) -> Option<(String, String)> {
    task.acceptance_criteria_items
        .iter()
        .find(|item| item.index == position)
        .map(|item| (criterion_identity(&item.text), item.text.clone()))
}
