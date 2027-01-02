//! Local-profile anchored review use cases shared by CLI, MCP
//! and the local API (HDB-375 / R12-REVIEW).
//!
//! Every surface funnels through these functions so there is
//! exactly one derivation: opening builds the package from the
//! dossier planes plus the freshness-demanded evidence report,
//! verdict recording re-checks the anchor under the store lock,
//! and consultation derives every state from the stored records
//! against the anchor observed now. Records live in one
//! confined `.reviews/<task>.json` file beside the evidence
//! store, with the same symlink refusals, per-task directory
//! lock, and atomic rename writes as the evidence store.
//! Opening, dictating and consulting never mutate the task
//! file or its status: a review never closes a task by itself.
//!
//! The acting principal is the explicitly declared local actor,
//! validated exactly like an evidence acceptor; neither an
//! assignee nor a claim holder substitutes it. This is a
//! local-profile surface: the CLI refuses hosted mode through
//! its existing gate, the stdio MCP server likewise, and the
//! local API answers hosted scopes as not composed.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use hodei_boards_backlog::claims::task_revision;
use hodei_boards_backlog::evidence::current_criteria;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{
    build_package, build_show, check_open_allowed, check_verdict_allowed, criterion_identity,
    sha256_hex, CriterionAnchor, FreshnessState, PackageChange, PackageConflict, PackageCriterion,
    PackageEvidence, PackageGap, PackageLimit, PackageQuestion, PackageReceipt, ReviewAnchor,
    ReviewError, ReviewPackage, ReviewPackageInput, ReviewSessionRecord, ReviewSessionView,
    ReviewShow, ReviewVerdict, ReviewVerdictRecord, ReviewVerdictView, REVIEW_SCHEMA_VERSION,
};
use serde::{Deserialize, Serialize};

use crate::task_context;
use crate::task_execution;

/// Failure of a review use case at the application seam. Every
/// variant carries the stable code its core counterpart owns,
/// so CLI, MCP and the local API answer with the same codes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReviewServiceError {
    /// The task does not exist in this scope: one uniform
    /// absence, never an existence oracle.
    TaskNotFound,
    /// The declared actor is missing or malformed.
    InvalidActor,
    /// A pure core review rule refused the transition.
    Core(ReviewError),
    /// The review store could not be read or written.
    Store(String),
}

impl ReviewServiceError {
    /// Stable machine code shared by every surface.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::TaskNotFound => "REVIEW_TASK_NOT_FOUND",
            Self::InvalidActor => "REVIEW_INVALID_ACTOR",
            Self::Core(error) => error.code(),
            Self::Store(_) => "REVIEW_STORE_UNAVAILABLE",
        }
    }
}

impl fmt::Display for ReviewServiceError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TaskNotFound => formatter.write_str("task not found"),
            Self::InvalidActor => {
                formatter.write_str("actor is required and must be a valid declared principal")
            }
            Self::Core(error) => error.fmt(formatter),
            Self::Store(detail) => write!(formatter, "review store unavailable: {detail}"),
        }
    }
}

impl std::error::Error for ReviewServiceError {}

impl From<ReviewError> for ReviewServiceError {
    fn from(error: ReviewError) -> Self {
        Self::Core(error)
    }
}

fn store_io(path: &Path, error: impl fmt::Display) -> ReviewServiceError {
    ReviewServiceError::Store(format!("{}: {error}", path.display()))
}

fn store_message(message: &str) -> ReviewServiceError {
    ReviewServiceError::Store(message.to_string())
}

/// On-disk shape of one task's review file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReviewStoreFile {
    schema_version: u32,
    task_id: String,
    sessions: Vec<ReviewSessionRecord>,
    verdicts: Vec<ReviewVerdictRecord>,
}

/// Stored records of one task, in recording order.
#[derive(Debug, Clone, Default)]
pub struct ReviewRecords {
    /// Opened review rounds.
    pub sessions: Vec<ReviewSessionRecord>,
    /// Recorded verdicts.
    pub verdicts: Vec<ReviewVerdictRecord>,
}

static WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

struct ReviewMutex {
    dir: PathBuf,
}

impl ReviewMutex {
    fn acquire(dir: PathBuf) -> Result<Self, ReviewServiceError> {
        // A planted symlink at the lock path must never redirect
        // lock creation outside the reviews directory.
        if let Ok(metadata) = fs::symlink_metadata(&dir) {
            if metadata.file_type().is_symlink() {
                return Err(store_io(&dir, "review lock path is a symbolic link"));
            }
        }
        if let Some(parent) = dir.parent() {
            fs::create_dir_all(parent).map_err(|error| store_io(parent, error))?;
        }
        let started = Instant::now();
        loop {
            match fs::create_dir(&dir) {
                Ok(()) => return Ok(Self { dir }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    if started.elapsed() >= Duration::from_secs(5) {
                        return Err(store_message("review lock timed out"));
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(store_io(&dir, error)),
            }
        }
    }
}

impl Drop for ReviewMutex {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.dir);
    }
}

/// Durable local review store under one backlog directory,
/// mirroring the evidence store confinement: `.reviews` must be
/// a real directory directly inside the backlog directory and
/// record files must never be symbolic links.
#[derive(Debug, Clone)]
pub struct FileReviewStore {
    backlog_path: PathBuf,
}

impl FileReviewStore {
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

    fn reviews_dir(&self) -> PathBuf {
        self.backlog_path.join(".reviews")
    }

    fn confined_reviews_dir(&self, create: bool) -> Result<PathBuf, ReviewServiceError> {
        let dir = self.reviews_dir();
        match fs::symlink_metadata(&dir) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(store_io(&dir, "reviews directory is a symbolic link"));
                }
                if !metadata.is_dir() {
                    return Err(store_io(&dir, "reviews path is not a directory"));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Ok(dir);
                }
                fs::create_dir_all(&dir).map_err(|error| store_io(&dir, error))?;
            }
            Err(error) => return Err(store_io(&dir, error)),
        }
        let canonical_dir = fs::canonicalize(&dir).map_err(|error| store_io(&dir, error))?;
        let canonical_backlog = fs::canonicalize(&self.backlog_path)
            .map_err(|error| store_io(&self.backlog_path, error))?;
        if canonical_dir != canonical_backlog.join(".reviews") {
            return Err(store_io(
                &dir,
                "reviews directory resolves outside the backlog directory",
            ));
        }
        Ok(dir)
    }

    fn ensure_record_not_symlink(&self, task_id: &str) -> Result<(), ReviewServiceError> {
        let path = self.record_path(task_id);
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            if metadata.file_type().is_symlink() {
                return Err(store_io(&path, "review record path is a symbolic link"));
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

    /// Path of the record file of one task (`.reviews/<task>.json`).
    #[must_use]
    pub fn record_path(&self, task_id: &str) -> PathBuf {
        self.reviews_dir().join(Self::file_name(task_id))
    }

    /// Reviews directory of this store (`.reviews`).
    #[must_use]
    pub fn reviews_dir_path(&self) -> PathBuf {
        self.reviews_dir()
    }

    fn mutex_path(&self, task_id: &str) -> PathBuf {
        self.reviews_dir()
            .join(format!("{}.mutex", Self::file_name(task_id)))
    }

    /// Acquires the per-task lock guarding load-check-write.
    pub fn acquire_lock(&self, task_id: &str) -> Result<ReviewMutexGuard, ReviewServiceError> {
        self.confined_reviews_dir(true)?;
        let mutex = ReviewMutex::acquire(self.mutex_path(task_id))?;
        Ok(ReviewMutexGuard { _mutex: mutex })
    }

    /// Reads all review records of one task. A missing file
    /// means no reviews yet; corrupt or tampered content fails
    /// closed instead of being presented as history.
    pub fn load(&self, task_id: &str) -> Result<ReviewRecords, ReviewServiceError> {
        self.confined_reviews_dir(false)?;
        self.ensure_record_not_symlink(task_id)?;
        let path = self.record_path(task_id);
        let content = match fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(ReviewRecords::default());
            }
            Err(error) => return Err(store_io(&path, error)),
        };
        let file: ReviewStoreFile =
            serde_json::from_str(&content).map_err(|error| store_io(&path, error))?;
        if file.schema_version != REVIEW_SCHEMA_VERSION || file.task_id != task_id {
            return Err(store_io(&path, "review file identity mismatch"));
        }
        let mut session_ids = BTreeSet::new();
        for session in &file.sessions {
            session.validate().map_err(ReviewServiceError::from)?;
            if !session_ids.insert(session.id.clone()) {
                return Err(store_message("duplicate review session identity"));
            }
            if !hodei_boards_core::verify_package(&session.package) {
                return Err(store_message("review package fingerprint mismatch"));
            }
        }
        let mut verdict_ids = BTreeSet::new();
        for verdict in &file.verdicts {
            verdict.validate().map_err(ReviewServiceError::from)?;
            if !verdict_ids.insert(verdict.id.clone()) {
                return Err(store_message("duplicate review verdict identity"));
            }
            let Some(session) = file
                .sessions
                .iter()
                .find(|session| session.id == verdict.session_id)
            else {
                return Err(store_message(
                    "review verdict references an unknown session",
                ));
            };
            if session.anchor != verdict.anchor {
                return Err(store_message(
                    "review verdict anchor diverges from its session",
                ));
            }
        }
        Ok(ReviewRecords {
            sessions: file.sessions,
            verdicts: file.verdicts,
        })
    }

    fn write_all(&self, task_id: &str, records: &ReviewRecords) -> Result<(), ReviewServiceError> {
        let dir = self.confined_reviews_dir(true)?;
        self.ensure_record_not_symlink(task_id)?;
        let path = self.record_path(task_id);
        let counter = WRITE_COUNTER.fetch_add(1, Ordering::SeqCst);
        let tmp = dir.join(format!(
            ".{}.{task_id}.{}.{}-{counter}.tmp",
            Self::file_name(task_id),
            std::process::id(),
            crate::task_claims::claim_now()
        ));
        let file = ReviewStoreFile {
            schema_version: REVIEW_SCHEMA_VERSION,
            task_id: task_id.to_string(),
            sessions: records.sessions.clone(),
            verdicts: records.verdicts.clone(),
        };
        let content =
            serde_json::to_string_pretty(&file).map_err(|error| store_io(&path, error))?;
        fs::write(&tmp, content).map_err(|error| store_io(&tmp, error))?;
        if let Err(error) = fs::rename(&tmp, &path) {
            let _ = fs::remove_file(&tmp);
            return Err(store_io(&path, error));
        }
        Ok(())
    }

    /// Persists records already loaded and extended under the
    /// per-task lock (`acquire_lock`).
    pub fn save(&self, task_id: &str, records: &ReviewRecords) -> Result<(), ReviewServiceError> {
        self.write_all(task_id, records)
    }
}

/// Guard keeping the per-task review lock held.
pub struct ReviewMutexGuard {
    _mutex: ReviewMutex,
}

/// Cap on changed worktree paths carried by one package.
const CHANGED_FILES_CAP: usize = 100;

/// Git probe of the project root: HEAD revision, dirtiness and
/// the capped changed-file list. Mirrors the capsule probe
/// (`task_context`): any failure declares the dimension
/// unknown instead of inventing a revision.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChangeProbe {
    code_revision: Option<String>,
    worktree_dirty: Option<bool>,
    changed_files: Vec<String>,
    changed_files_truncated: bool,
}

fn run_git(root: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn probe_change(root: &Path) -> ChangeProbe {
    let unknown = ChangeProbe {
        code_revision: None,
        worktree_dirty: None,
        changed_files: Vec::new(),
        changed_files_truncated: false,
    };
    let Some(head) = run_git(root, &["rev-parse", "--verify", "HEAD"]) else {
        return unknown;
    };
    let sha = head.trim().to_string();
    if sha.is_empty()
        || !sha
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    {
        return unknown;
    }
    let Some(porcelain) = run_git(root, &["status", "--porcelain"]) else {
        return ChangeProbe {
            code_revision: Some(sha),
            ..unknown
        };
    };
    let mut changed_files = Vec::new();
    let mut truncated = false;
    for line in porcelain.lines() {
        let Some(path) = line.get(3..) else {
            continue;
        };
        if changed_files.len() >= CHANGED_FILES_CAP {
            truncated = true;
            break;
        }
        changed_files.push(path.to_string());
    }
    ChangeProbe {
        code_revision: Some(sha),
        worktree_dirty: Some(!porcelain.trim().is_empty()),
        changed_files,
        changed_files_truncated: truncated,
    }
}

fn file_revision_of(task: &Task) -> String {
    task_revision(task).unwrap_or_else(|| sha256_hex(&task_context::task_file_bytes(task)))
}

/// Anchor observed now for one loaded task: local identity,
/// task-file revision, criterion identities now, and the code
/// revision from the same probe that feeds the package change.
fn current_anchor(project: &ProjectContext, task: &Task, probe: &ChangeProbe) -> ReviewAnchor {
    let identity = task_execution::resolve_task_identity(project, task);
    ReviewAnchor {
        task_id: task.id.clone(),
        account: identity.account,
        source_id: identity.source_id,
        incarnation: identity.incarnation,
        task_revision: file_revision_of(task),
        code_revision: probe.code_revision.clone(),
        criteria: current_criteria(task)
            .iter()
            .map(|criterion| CriterionAnchor {
                index: criterion.index,
                hash: criterion_identity(&criterion.text),
            })
            .collect(),
    }
}

fn validated_actor(raw: &str) -> Result<String, ReviewServiceError> {
    crate::task_evidence::local_acceptor(raw)
        .map(|principal| principal.subject.clone())
        .map_err(|_| ReviewServiceError::InvalidActor)
}

fn state_label<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|label| label.as_str().map(ToString::to_string))
        .unwrap_or_else(|| "unknown".to_string())
}

/// Collects the package for one anchoring from an already
/// loaded dossier view, the freshness-demanded evidence
/// report and the change probe. Reads never write a task byte.
fn package_from_dossier(
    project: &ProjectContext,
    task: &Task,
    anchor: &ReviewAnchor,
    probe: &ChangeProbe,
    opened_by: &str,
    now_unix: i64,
    dossier: &hodei_boards_core::DossierView,
) -> ReviewPackage {
    let freshness_report = crate::task_evidence::view_with_freshness(
        project,
        task,
        anchor.code_revision.clone(),
        true,
    );
    let mut evidence = Vec::new();
    let mut limits: Vec<PackageLimit> = Vec::new();
    match &freshness_report {
        Ok(report) => {
            // Derived state comes from the dossier's plain
            // evidence report (no freshness demand): demanding
            // freshness collapses unverifiable provenance to
            // `stale-revision`, which would hide a verified
            // support behind an uncomparable code dimension.
            // Freshness itself comes from the demanded report.
            let mut plain_states: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            for group in dossier
                .evidence
                .criteria
                .iter()
                .chain(dossier.evidence.historical.iter())
            {
                for support in &group.supports {
                    plain_states.insert(
                        support.record.id.clone(),
                        state_label(&support.derived_state),
                    );
                }
            }
            for group in report.criteria.iter().chain(report.historical.iter()) {
                for support in &group.supports {
                    evidence.push(PackageEvidence {
                        record_id: support.record.id.clone(),
                        criterion_hash: support.record.criterion_hash.clone(),
                        derived_state: plain_states
                            .get(&support.record.id)
                            .cloned()
                            .unwrap_or_else(|| state_label(&support.derived_state)),
                        freshness: state_label(&support.freshness),
                    });
                }
            }
        }
        Err(error) => limits.push(PackageLimit {
            dimension: "evidence".to_string(),
            status: "unknown".to_string(),
            detail: Some(error.to_string()),
        }),
    }
    // Coverage dimensions the dossier could not fully prove are
    // declared, never silently dropped. A complete dossier
    // declares an empty limit list; `code_revision` joins when
    // no git HEAD anchors the change.
    let coverage = &dossier.coverage;
    for (dimension, status) in [
        ("capsule", &coverage.capsule_status),
        ("evidence", &coverage.evidence_status),
        ("executions", &coverage.executions_status),
        ("claims", &coverage.claims_status),
        ("decisions", &coverage.decisions_status),
        ("external_findings", &coverage.external_findings_status),
        ("operational_cost", &coverage.operational_cost_status),
    ] {
        if status != "present" && status != "absent" {
            limits.push(PackageLimit {
                dimension: dimension.to_string(),
                status: status.clone(),
                detail: None,
            });
        }
    }
    if coverage.withheld_executions > 0 {
        limits.push(PackageLimit {
            dimension: "executions".to_string(),
            status: "withheld".to_string(),
            detail: Some(format!(
                "{} withheld execution(s)",
                coverage.withheld_executions
            )),
        });
    }
    if anchor.code_revision.is_none() {
        limits.push(PackageLimit {
            dimension: "code_revision".to_string(),
            status: "unknown".to_string(),
            detail: Some("no git HEAD at the project root".to_string()),
        });
    }
    if probe.changed_files_truncated {
        limits.push(PackageLimit {
            dimension: "changed_files".to_string(),
            status: "truncated".to_string(),
            detail: Some(format!("capped at {CHANGED_FILES_CAP} paths")),
        });
    }
    let criteria = dossier
        .native
        .criteria
        .iter()
        .map(|native| {
            let derived = dossier
                .criteria
                .iter()
                .find(|candidate| candidate.criterion_hash == native.hash);
            PackageCriterion {
                index: native.index,
                hash: native.hash.clone(),
                text: native.text.clone(),
                checked: native.checked,
                fulfilled_by_verified_support: derived
                    .is_some_and(|candidate| candidate.fulfilled_by_verified_support),
                support_record_ids: derived
                    .map(|candidate| candidate.support_record_ids.clone())
                    .unwrap_or_default(),
                gaps: derived
                    .map(|candidate| {
                        candidate
                            .gaps
                            .iter()
                            .map(|gap| PackageGap {
                                code: gap.code.clone(),
                                explanation: gap.explanation.clone(),
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            }
        })
        .collect::<Vec<_>>();
    let receipts = dossier
        .observed
        .executions
        .iter()
        .flat_map(|execution| {
            execution
                .receipts
                .iter()
                .map(move |receipt| PackageReceipt {
                    request_id: execution.request_id.clone(),
                    receipt_id: receipt.receipt_id.clone(),
                    verdict: receipt.verdict.clone(),
                    result: receipt.result.clone(),
                    task_revision: receipt.task_revision.clone(),
                    issued_at_unix: receipt.issued_at_unix,
                })
        })
        .collect();
    let open_questions = dossier
        .observed
        .questions
        .iter()
        .filter(|question| !question.answered)
        .map(|question| PackageQuestion {
            index: question.index,
            created_date: question.created_date.clone(),
        })
        .collect();
    let conflicts = dossier
        .interventions
        .iter()
        .map(|intervention| PackageConflict {
            id: intervention.id.clone(),
            kind: intervention.kind.clone(),
            cause_code: intervention.cause_code.clone(),
            cause: intervention.cause.clone(),
            next_action: intervention.next_action.clone(),
            criterion_hash: intervention.criterion_hash.clone(),
            revision: intervention.revision.clone(),
        })
        .collect();
    let criteria_total = criteria.len();
    let criteria_checked = criteria
        .iter()
        .filter(|criterion| criterion.checked)
        .count();
    build_package(ReviewPackageInput {
        anchor: anchor.clone(),
        opened_by: opened_by.to_string(),
        opened_at_unix: now_unix,
        criteria,
        evidence,
        receipts,
        open_questions,
        conflicts,
        limits,
        change: PackageChange {
            task_status: dossier.native.status.clone(),
            task_revision: anchor.task_revision.clone(),
            code_revision: anchor.code_revision.clone(),
            worktree_dirty: probe.worktree_dirty,
            changed_files: probe.changed_files.clone(),
            changed_files_truncated: probe.changed_files_truncated,
            criteria_checked,
            criteria_total,
        },
    })
}

fn dossier_error(error: crate::task_dossier::DossierError) -> ReviewServiceError {
    match error {
        crate::task_dossier::DossierError::NotFound => ReviewServiceError::TaskNotFound,
        other => ReviewServiceError::Store(other.to_string()),
    }
}

/// Synchronous package collection for the CLI and MCP surfaces
/// (the synchronous dossier builds its own runtime).
fn collect_package(
    project: &ProjectContext,
    task: &Task,
    anchor: &ReviewAnchor,
    probe: &ChangeProbe,
    opened_by: &str,
    now_unix: i64,
) -> Result<ReviewPackage, ReviewServiceError> {
    let dossier = crate::task_dossier::dossier_local(project, &task.id, &[], now_unix)
        .map_err(dossier_error)?;
    Ok(package_from_dossier(
        project, task, anchor, probe, opened_by, now_unix, &dossier,
    ))
}

/// Asynchronous package collection for the local API handlers,
/// which already run inside a runtime.
async fn collect_package_async(
    project: &ProjectContext,
    task: &Task,
    anchor: &ReviewAnchor,
    probe: &ChangeProbe,
    opened_by: &str,
    now_unix: i64,
) -> Result<ReviewPackage, ReviewServiceError> {
    let dossier = crate::task_dossier::dossier_local_async(project, &task.id, &[], now_unix)
        .await
        .map_err(dossier_error)?;
    Ok(package_from_dossier(
        project, task, anchor, probe, opened_by, now_unix, &dossier,
    ))
}

/// Outcome of opening a review: the derived session view plus
/// the sealed package captured at opening.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviewOpenOutcome {
    /// Derived session presentation.
    pub session: ReviewSessionView,
    /// Sealed opening package.
    pub package: ReviewPackage,
}

fn mint_id(prefix: &str, existing: usize) -> String {
    format!("{prefix}-{}", existing + 1)
}

/// Opens a review round for `task` anchored at the revisions
/// observed now. Fails closed on an unauthorized actor and on
/// a duplicate undecided round at the current anchor. The
/// package is collected before the lock (read-only) and the
/// transition is re-checked under it before anything persists.
pub fn open_review(
    project: &ProjectContext,
    task: &Task,
    actor_raw: &str,
    now_unix: i64,
) -> Result<ReviewOpenOutcome, ReviewServiceError> {
    let opened_by = validated_actor(actor_raw)?;
    let store = FileReviewStore::for_project(project);
    let probe = probe_change(&project.root);
    let anchor = current_anchor(project, task, &probe);
    let existing = store.load(&task.id)?;
    check_open_allowed(&existing.sessions, &existing.verdicts, &anchor)?;
    let package = collect_package(project, task, &anchor, &probe, &opened_by, now_unix)?;
    persist_open(project, task, &anchor, package, &opened_by, now_unix)
}

/// Asynchronous opening for the local API handlers, which
/// already run inside a runtime: the dossier is awaited
/// instead of building a second one. Persistence is the same
/// locked tail as the synchronous path.
pub async fn open_review_async(
    project: &ProjectContext,
    task: &Task,
    actor_raw: &str,
    now_unix: i64,
) -> Result<ReviewOpenOutcome, ReviewServiceError> {
    let opened_by = validated_actor(actor_raw)?;
    let store = FileReviewStore::for_project(project);
    let probe = probe_change(&project.root);
    let anchor = current_anchor(project, task, &probe);
    let existing = store.load(&task.id)?;
    check_open_allowed(&existing.sessions, &existing.verdicts, &anchor)?;
    let package =
        collect_package_async(project, task, &anchor, &probe, &opened_by, now_unix).await?;
    persist_open(project, task, &anchor, package, &opened_by, now_unix)
}

/// Locked persistence tail shared by both opening paths: the
/// transition is re-checked under the per-task lock before
/// anything is written, so a concurrent duplicate round that
/// landed while the package was collected still fails closed.
fn persist_open(
    project: &ProjectContext,
    task: &Task,
    anchor: &ReviewAnchor,
    package: ReviewPackage,
    opened_by: &str,
    now_unix: i64,
) -> Result<ReviewOpenOutcome, ReviewServiceError> {
    let store = FileReviewStore::for_project(project);
    let _lock = store.acquire_lock(&task.id)?;
    let mut records = store.load(&task.id)?;
    check_open_allowed(&records.sessions, &records.verdicts, anchor)?;
    let record = ReviewSessionRecord {
        id: mint_id("rev", records.sessions.len()),
        task_id: task.id.clone(),
        anchor: anchor.clone(),
        opened_by: opened_by.to_string(),
        opened_at_unix: now_unix,
        package,
    };
    record.validate()?;
    records.sessions.push(record.clone());
    store.save(&task.id, &records)?;
    let show = build_show(anchor.clone(), &records.sessions, &records.verdicts);
    let session = show
        .sessions
        .into_iter()
        .find(|view| view.id == record.id)
        .unwrap_or_else(|| unreachable!("the just-saved session is in the show"));
    Ok(ReviewOpenOutcome {
        session,
        package: record.package,
    })
}

/// Records a verdict over the latest undecided round, only
/// while its anchor is still current. The verdict copies the
/// session anchor; recording never changes the task.
pub fn record_verdict(
    project: &ProjectContext,
    task: &Task,
    actor_raw: &str,
    verdict_raw: &str,
    reason_raw: &str,
    now_unix: i64,
) -> Result<ReviewVerdictView, ReviewServiceError> {
    let actor = validated_actor(actor_raw)?;
    let verdict = ReviewVerdict::parse(verdict_raw)?;
    let reason = reason_raw.trim().to_string();
    let store = FileReviewStore::for_project(project);
    let probe = probe_change(&project.root);
    let anchor = current_anchor(project, task, &probe);
    let _lock = store.acquire_lock(&task.id)?;
    let mut records = store.load(&task.id)?;
    let session_id = check_verdict_allowed(&records.sessions, &records.verdicts, &anchor)?;
    let session_anchor = records
        .sessions
        .iter()
        .find(|session| session.id == session_id)
        .map(|session| session.anchor.clone())
        .unwrap_or_else(|| unreachable!("the checked session exists"));
    let record = ReviewVerdictRecord {
        id: mint_id("verdict", records.verdicts.len()),
        session_id,
        task_id: task.id.clone(),
        anchor: session_anchor,
        actor,
        verdict,
        reason,
        recorded_at_unix: now_unix,
    };
    record.validate()?;
    records.verdicts.push(record.clone());
    store.save(&task.id, &records)?;
    let show = build_show(anchor, &records.sessions, &records.verdicts);
    show.verdicts
        .into_iter()
        .find(|view| view.id == record.id)
        .ok_or_else(|| store_message("recorded verdict missing from the derived show"))
}

/// Consults the review history of `task` with every state
/// derived against the anchor observed now. An empty history
/// is a valid `none` consultation, not an error.
pub fn show_review(
    project: &ProjectContext,
    task: &Task,
) -> Result<ReviewShow, ReviewServiceError> {
    let store = FileReviewStore::for_project(project);
    let records = store.load(&task.id)?;
    let probe = probe_change(&project.root);
    let anchor = current_anchor(project, task, &probe);
    Ok(build_show(anchor, &records.sessions, &records.verdicts))
}

/// Latest sealed opening package of `task`, for portable
/// export. Fails with `REVIEW_NO_OPEN` when nothing opened yet.
pub fn latest_package(
    project: &ProjectContext,
    task: &Task,
) -> Result<ReviewPackage, ReviewServiceError> {
    let store = FileReviewStore::for_project(project);
    let records = store.load(&task.id)?;
    records
        .sessions
        .last()
        .map(|session| session.package.clone())
        .ok_or(ReviewServiceError::Core(ReviewError::NoOpenReview))
}

fn freshness_suffix(freshness: FreshnessState, reasons: &[String]) -> String {
    match freshness {
        FreshnessState::Current => "current".to_string(),
        FreshnessState::Stale | FreshnessState::Unknown => {
            format!("{} ({})", state_label(&freshness), reasons.join(", "))
        }
    }
}

/// Plain-text rendering of an opening outcome for CLI and MCP.
#[must_use]
pub fn render_open_plain(outcome: &ReviewOpenOutcome) -> String {
    let package = &outcome.package;
    let current = package
        .evidence
        .iter()
        .filter(|entry| entry.freshness == "current")
        .count();
    let stale = package
        .evidence
        .iter()
        .filter(|entry| entry.freshness.starts_with("stale"))
        .count();
    let unknown = package.evidence.len() - current - stale;
    let mut out = String::new();
    out.push_str(&format!(
        "review {} open for {}\n",
        outcome.session.id, package.task_id
    ));
    out.push_str(&format!(
        "anchor: task_revision {} code_revision {} incarnation {}\n",
        short_revision(&package.anchor.task_revision),
        package
            .anchor
            .code_revision
            .as_deref()
            .map(short_revision)
            .unwrap_or("unknown"),
        package.anchor.incarnation.as_deref().unwrap_or("unknown")
    ));
    out.push_str(&format!(
        "criteria: {} ({} checked)\n",
        package.criteria.len(),
        package.change.criteria_checked
    ));
    out.push_str(&format!(
        "evidence: {} supports ({} current, {} stale, {} unknown)\n",
        package.evidence.len(),
        current,
        stale,
        unknown
    ));
    out.push_str(&format!("receipts: {}\n", package.receipts.len()));
    out.push_str(&format!(
        "open questions: {}\n",
        package.open_questions.len()
    ));
    out.push_str(&format!("conflicts: {}\n", package.conflicts.len()));
    if package.limits.is_empty() {
        out.push_str("limits: none declared\n");
    } else {
        let limits: Vec<String> = package
            .limits
            .iter()
            .map(|limit| format!("{}={}", limit.dimension, limit.status))
            .collect();
        out.push_str(&format!("limits: {}\n", limits.join(", ")));
    }
    out.push_str(&format!("fingerprint: {}\n", package.fingerprint));
    out
}

fn short_revision(revision: &str) -> &str {
    revision.get(..12).unwrap_or(revision)
}

/// Plain-text rendering of one recorded verdict.
#[must_use]
pub fn render_verdict_plain(view: &ReviewVerdictView) -> String {
    format!(
        "verdict {} {} on {} for {}\nactor: {}\nfreshness: {}\nauthorizes_close: {}\n",
        view.id,
        view.verdict.as_str(),
        view.session_id,
        view.anchor.task_id,
        view.actor,
        freshness_suffix(view.freshness, &view.stale_reasons),
        view.authorizes_close
    )
}

/// Plain-text rendering of a review consultation.
#[must_use]
pub fn render_show_plain(show: &ReviewShow) -> String {
    let mut out = String::new();
    out.push_str(&format!("review for {}\n", show.task_id));
    out.push_str(&format!(
        "current: task_revision {} code_revision {} incarnation {}\n",
        short_revision(&show.current_anchor.task_revision),
        show.current_anchor
            .code_revision
            .as_deref()
            .map(short_revision)
            .unwrap_or("unknown"),
        show.current_anchor
            .incarnation
            .as_deref()
            .unwrap_or("unknown")
    ));
    if show.sessions.is_empty() {
        out.push_str("sessions: none\n");
    } else {
        out.push_str(&format!("sessions: {}\n", show.sessions.len()));
        for session in &show.sessions {
            out.push_str(&format!(
                "  {} [{}] freshness {} opened_by {}\n",
                session.id,
                state_label(&session.state),
                freshness_suffix(session.freshness, &session.stale_reasons),
                session.opened_by
            ));
        }
    }
    if show.verdicts.is_empty() {
        out.push_str("verdicts: none\n");
    } else {
        out.push_str(&format!("verdicts: {}\n", show.verdicts.len()));
        for verdict in &show.verdicts {
            out.push_str(&format!(
                "  {} {} by {} freshness {} authorizes_close {}\n",
                verdict.id,
                verdict.verdict.as_str(),
                verdict.actor,
                freshness_suffix(verdict.freshness, &verdict.stale_reasons),
                verdict.authorizes_close
            ));
        }
    }
    out
}
