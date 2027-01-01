//! Durable sidecar store for change proposals (HDB-34 / AG-04).
//!
//! Previews, preserved local drafts and per-item operation receipts live
//! under `<backlog>/.proposals/`, outside the canonical task tree. A
//! preview writes only this sidecar: it never touches task files, task
//! locks or claim reservations. Every directory and record file is
//! confined to the backlog directory and refuses planted symbolic links
//! (same fail-closed pattern as the evidence store, HDB-33).

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use hodei_boards_core::{
    sha256_hex, ClaimSnapshot, ItemReceipt, ProposalBinding, CHANGE_CAPABILITY,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::claims::now_unix;

/// Schema version of the sidecar documents.
pub const PROPOSALS_SCHEMA_VERSION: u32 = 1;

/// Typed failures of the proposal sidecar store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProposalStoreError {
    /// The requested token or identifier is not a safe sidecar key.
    InvalidKey(String),
    /// A filesystem operation failed or resolved outside the sidecar.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system or confinement message.
        message: String,
    },
    /// The per-key mutex could not be acquired in time.
    LockTimeout {
        /// Mutex key.
        key: String,
    },
    /// A stored document does not match the requested identity.
    IdentityMismatch {
        /// Path of the offending file.
        path: String,
    },
}

impl fmt::Display for ProposalStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidKey(key) => write!(f, "invalid proposal store key: {key}"),
            Self::Io { path, message } => write!(f, "cannot access {path}: {message}"),
            Self::LockTimeout { key } => write!(f, "timed out waiting for proposal lock {key}"),
            Self::IdentityMismatch { path } => {
                write!(f, "stored proposal document identity mismatch at {path}")
            }
        }
    }
}

impl std::error::Error for ProposalStoreError {}

fn io(path: &Path, message: impl ToString) -> ProposalStoreError {
    ProposalStoreError::Io {
        path: path.display().to_string(),
        message: message.to_string(),
    }
}

/// One previewed target with its exact original and proposed documents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredPreviewItem {
    /// Visible task identifier targeted.
    pub task_id: String,
    /// Raw edit payload (surfaced back to the same edit adapter on apply).
    pub edit: Value,
    /// Revision expected before applying.
    pub expected_revision: String,
    /// Exact original content observed at preview.
    pub original_content: String,
    /// Exact proposed content (absent when the edit is a no-op).
    pub proposed_content: Option<String>,
    /// SHA-256 of the proposed content.
    pub proposed_revision: Option<String>,
    /// Fields the edit changes.
    pub changed_fields: Vec<String>,
    /// Whether the edit changes anything.
    pub mutated: bool,
    /// Claim snapshot observed for the scope at preview.
    pub claim: ClaimSnapshot,
}

/// Record of a proposal withdrawn without applying it (HDB-328).
/// The preview document is kept so the rejected change stays
/// readable in the bandeja with its withdrawn state; it never
/// applies afterwards.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WithdrawnProposal {
    /// Actor that withdrew the proposal.
    pub by_actor: String,
    /// Withdrawal instant (Unix seconds).
    pub at_unix: i64,
}

/// Stored preview bound to its token and binder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredPreview {
    /// Sidecar schema version.
    pub schema_version: u32,
    /// Capability identifier.
    pub capability: String,
    /// Opaque preview token.
    pub token: String,
    /// Nonce mixed into the token fingerprint.
    pub nonce: String,
    /// Binder that produced the preview.
    pub binding: ProposalBinding,
    /// Creation instant (Unix seconds).
    pub created_at_unix: i64,
    /// Frozen `updated_date` value so apply reproduces the proposal byte
    /// for byte when it reruns the shared edit validation.
    pub frozen_updated_date: String,
    /// Previewed targets in request order.
    pub items: Vec<StoredPreviewItem>,
    /// Withdrawal record when the proposal was retired without
    /// applying (HDB-328). Absent on proposals written before the
    /// bandeja existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withdrawn: Option<WithdrawnProposal>,
    /// Token that replaced this proposal through a redo
    /// (HDB-328), when the candidate was rebuilt against a newer
    /// revision. Absent on proposals written before the bandeja.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub superseded_by_token: Option<String>,
    /// Original proposer actor preserved across a local review
    /// take (HDB-328 corrector): when a third party takes the
    /// proposal into review, the re-bound preview keeps the actor
    /// that first proposed it here (and in `previous_token` /
    /// `replaced_at_unix`), so later list, review and apply reads
    /// still name who originally proposed the change alongside
    /// the current binding holder (the taker). Set only by the
    /// first take; successive takes keep the earliest original.
    /// Absent until the first take.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_proposer_actor: Option<String>,
    /// Token retired by that first take, which the preserved
    /// original proposer held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_token: Option<String>,
    /// Instant of that first take (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_at_unix: Option<i64>,
}

impl StoredPreview {
    /// Builds a stored preview with the current schema and capability.
    #[must_use]
    pub fn new(
        token: String,
        nonce: String,
        binding: ProposalBinding,
        created_at_unix: i64,
        frozen_updated_date: String,
        items: Vec<StoredPreviewItem>,
    ) -> Self {
        Self {
            schema_version: PROPOSALS_SCHEMA_VERSION,
            capability: CHANGE_CAPABILITY.to_string(),
            token,
            nonce,
            binding,
            created_at_unix,
            frozen_updated_date,
            items,
            withdrawn: None,
            superseded_by_token: None,
            previous_proposer_actor: None,
            previous_token: None,
            replaced_at_unix: None,
        }
    }
}

/// Locally preserved candidate when apply/conflict failed or a response
/// was lost. Never overwrites the canonical task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredDraft {
    /// Sidecar schema version.
    pub schema_version: u32,
    /// Stable draft identity.
    pub draft_id: String,
    /// Preview token that produced the candidate.
    pub token: String,
    /// Binder that preserved it.
    pub binding: ProposalBinding,
    /// Targeted task identifier.
    pub task_id: String,
    /// Candidate content preserved.
    pub proposed_content: String,
    /// Revision the preview expected.
    pub expected_revision: String,
    /// Current revision observed when preserving, when known.
    pub current_revision: Option<String>,
    /// Reason the candidate was preserved (conflict, failure, lost response).
    pub reason: String,
    /// Preservation instant (Unix seconds).
    pub preserved_at_unix: i64,
}

/// Durable record of one conflicted task's common base, local
/// candidate and observed remote candidate. Stored separately from the
/// local proposal preview so resolving after a restart still sees all
/// three versions, including a remote deletion tombstone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredConflict {
    /// Sidecar schema version.
    pub schema_version: u32,
    /// Stable deterministic identity of this observed conflict.
    pub conflict_id: String,
    /// Preview token of the local proposal that conflicts.
    pub token: String,
    /// Targeted task identifier.
    pub task_id: String,
    /// Merge outcome reported for the conflict.
    pub outcome: String,
    /// Observation instant (Unix seconds).
    pub recorded_at_unix: i64,
    /// Revision of the common base content.
    pub base_revision: String,
    /// Revision of the local candidate content.
    pub local_revision: String,
    /// Revision of the observed remote content when present.
    pub remote_revision: Option<String>,
    /// Whether the observed remote side is a deletion tombstone.
    pub remote_deleted: bool,
    /// Common base document.
    pub base_content: String,
    /// Local candidate document.
    pub local_content: String,
    /// Observed remote document, absent on a tombstone.
    pub remote_content: Option<String>,
    /// Per-field conflicts as reported to the caller.
    pub conflicts: Value,
}

/// Durable attributed decision that resolved conflicted fields of a
/// proposal, kept apart from the local proposal it resolves. The
/// identity derives from the inputs (token, task, actor, expected
/// remote revision and chosen sides), so a retry after a restart reuses
/// the stored decision instead of minting another event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredResolution {
    /// Sidecar schema version.
    pub schema_version: u32,
    /// Stable deterministic decision identity.
    pub decision_id: String,
    /// Preview token of the resolved proposal.
    pub token: String,
    /// Binder that presented the resolution.
    pub binding: ProposalBinding,
    /// Attributed deciding actor.
    pub actor: String,
    /// Decision instant (Unix seconds).
    pub decided_at_unix: i64,
    /// Remote revision the decision was validated against.
    pub expected_remote_revision: String,
    /// Targeted task identifier.
    pub task_id: String,
    /// Chosen side per field (local or remote).
    pub fields: BTreeMap<String, String>,
    /// Merge outcome after applying the decision.
    pub outcome: String,
    /// Decision lifecycle: decided until publication confirms it,
    /// confirmed afterwards.
    pub state: String,
    /// Merged preview token produced by the decision, when converged.
    pub merged_preview_token: Option<String>,
    /// Revision of the merged document when converged.
    pub proposed_revision: Option<String>,
    /// Common base revision.
    pub base_revision: String,
    /// Local candidate revision.
    pub local_revision: String,
    /// Observed remote revision, when present.
    pub remote_revision: Option<String>,
    /// Whether the remote side was a deletion tombstone.
    pub remote_deleted: bool,
    /// Common base document preserved with the decision.
    pub base_content: String,
    /// Local candidate document preserved with the decision.
    pub local_content: String,
    /// Observed remote document preserved with the decision.
    pub remote_content: Option<String>,
    /// Per-item report produced when the decision was computed.
    pub item_report: Value,
    /// Publication instant when confirmed (Unix seconds).
    pub confirmed_at_unix: Option<i64>,
    /// Resulting task revision once publication confirmed the decision.
    pub resulting_revision: Option<String>,
    /// Related stored conflict identity, when one was observed.
    pub conflict_id: Option<String>,
}

/// Durable per-item operation record used to reconcile a lost response
/// before repeating any effect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredOperation {
    /// Sidecar schema version.
    pub schema_version: u32,
    /// Stable operation identity (operationId).
    pub operation_id: String,
    /// Batch identity the item belongs to.
    pub batch_id: String,
    /// Preview token that started the batch.
    pub token: String,
    /// Binder that applied the batch.
    pub binding: ProposalBinding,
    /// Targeted task identifier.
    pub task_id: String,
    /// Revision expected before the effect.
    pub expected_revision: String,
    /// Revision proposed by the preview.
    pub proposed_revision: String,
    /// Raw edit payload.
    pub edit: Value,
    /// Exact proposed content when the item mutates the task, kept so a
    /// failure or lost response never loses the candidate.
    pub proposed_content: Option<String>,
    /// `prepared` while in flight, `done` once a receipt exists.
    pub state: String,
    /// Receipt once confirmed or terminally decided.
    pub receipt: Option<ItemReceipt>,
    /// Last update instant (Unix seconds).
    pub updated_at_unix: i64,
}

/// Whether `key` is a safe single-component sidecar key.
fn safe_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 160
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && key != "."
        && key != ".."
        && !key.contains("..")
}

static WRITE_COUNTER: AtomicU64 = AtomicU64::new(0);

struct ProposalMutex {
    dir: PathBuf,
}

impl ProposalMutex {
    fn acquire(dir: PathBuf, key: &str) -> Result<Self, ProposalStoreError> {
        if let Ok(metadata) = fs::symlink_metadata(&dir) {
            if metadata.file_type().is_symlink() {
                return Err(io(&dir, "proposal lock path is a symbolic link"));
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
                        return Err(ProposalStoreError::LockTimeout {
                            key: key.to_string(),
                        });
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(io(&dir, error)),
            }
        }
    }
}

impl Drop for ProposalMutex {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.dir);
    }
}

/// Durable sidecar store under one backlog directory.
#[derive(Debug, Clone)]
pub struct FileProposalStore {
    backlog_path: PathBuf,
}

impl FileProposalStore {
    /// Builds a store for an explicit backlog path.
    #[must_use]
    pub fn new(backlog_path: impl Into<PathBuf>) -> Self {
        Self {
            backlog_path: backlog_path.into(),
        }
    }

    /// Builds a store for a project context.
    #[must_use]
    pub fn for_project(project: &crate::project::ProjectContext) -> Self {
        Self::new(project.backlog_path.clone())
    }

    /// Root directory of the sidecar store.
    #[must_use]
    pub fn proposals_dir_path(&self) -> PathBuf {
        self.backlog_path.join(".proposals")
    }

    fn subdir(&self, name: &str) -> PathBuf {
        self.proposals_dir_path().join(name)
    }

    /// Validates that `.proposals` and a subdirectory are real
    /// directories directly inside the backlog directory. A planted
    /// symlink fails closed instead of being followed.
    fn confined_dir(&self, sub: &str, create: bool) -> Result<PathBuf, ProposalStoreError> {
        let root = self.proposals_dir_path();
        self.ensure_confined(&root, ".proposals", create)?;
        let dir = root.join(sub);
        self.ensure_confined(&dir, &format!(".proposals/{sub}"), create)?;
        Ok(dir)
    }

    fn ensure_confined(
        &self,
        dir: &Path,
        expected_suffix: &str,
        create: bool,
    ) -> Result<(), ProposalStoreError> {
        match fs::symlink_metadata(dir) {
            Ok(metadata) => {
                if metadata.file_type().is_symlink() {
                    return Err(io(dir, "proposal path is a symbolic link"));
                }
                if !metadata.is_dir() {
                    return Err(io(dir, "proposal path is not a directory"));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if !create {
                    return Ok(());
                }
                fs::create_dir_all(dir).map_err(|error| io(dir, error))?;
            }
            Err(error) => return Err(io(dir, error)),
        }
        let canonical_dir = fs::canonicalize(dir).map_err(|error| io(dir, error))?;
        let canonical_backlog =
            fs::canonicalize(&self.backlog_path).map_err(|error| io(&self.backlog_path, error))?;
        if canonical_dir != canonical_backlog.join(expected_suffix) {
            return Err(io(
                dir,
                "proposal directory resolves outside the backlog directory",
            ));
        }
        Ok(())
    }

    fn record_path(&self, sub: &str, key: &str) -> Result<PathBuf, ProposalStoreError> {
        if !safe_key(key) {
            return Err(ProposalStoreError::InvalidKey(key.to_string()));
        }
        Ok(self.subdir(sub).join(format!("{key}.json")))
    }

    fn read_json<T: for<'de> Deserialize<'de>>(
        &self,
        sub: &str,
        key: &str,
    ) -> Result<Option<T>, ProposalStoreError> {
        self.confined_dir(sub, false)?;
        let path = self.record_path(sub, key)?;
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            if metadata.file_type().is_symlink() {
                return Err(io(&path, "proposal record path is a symbolic link"));
            }
        }
        match fs::read_to_string(&path) {
            Ok(content) => serde_json::from_str(&content)
                .map(Some)
                .map_err(|error| io(&path, error)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(io(&path, error)),
        }
    }

    fn write_json<T: Serialize>(
        &self,
        sub: &str,
        key: &str,
        value: &T,
    ) -> Result<(), ProposalStoreError> {
        let dir = self.confined_dir(sub, true)?;
        let path = self.record_path(sub, key)?;
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            if metadata.file_type().is_symlink() {
                return Err(io(&path, "proposal record path is a symbolic link"));
            }
        }
        let counter = WRITE_COUNTER.fetch_add(1, Ordering::SeqCst);
        let tmp = dir.join(format!(
            ".{key}.{}.{}-{counter}.tmp",
            std::process::id(),
            now_unix()
        ));
        let content = serde_json::to_string_pretty(value).map_err(|error| io(&path, error))?;
        fs::write(&tmp, content).map_err(|error| io(&tmp, error))?;
        fs::rename(&tmp, &path).map_err(|error| {
            let _ = fs::remove_file(&tmp);
            io(&path, error)
        })
    }

    fn lock_path(&self, sub: &str, key: &str) -> Result<PathBuf, ProposalStoreError> {
        if !safe_key(key) {
            return Err(ProposalStoreError::InvalidKey(key.to_string()));
        }
        Ok(self.subdir("locks").join(format!("{sub}-{key}.mutex")))
    }

    /// Saves one preview document atomically.
    pub fn save_preview(&self, preview: &StoredPreview) -> Result<(), ProposalStoreError> {
        let key = preview.token.clone();
        self.write_json("previews", &key, preview)
    }

    /// Loads a preview by token, or `None` when unknown.
    pub fn load_preview(&self, token: &str) -> Result<Option<StoredPreview>, ProposalStoreError> {
        let Some(preview) = self.read_json::<StoredPreview>("previews", token)? else {
            return Ok(None);
        };
        if preview.token != token {
            let path = self.record_path("previews", token)?;
            return Err(ProposalStoreError::IdentityMismatch {
                path: path.display().to_string(),
            });
        }
        Ok(Some(preview))
    }

    /// Saves a preserved candidate draft atomically under its mutex.
    pub fn save_draft(&self, draft: &StoredDraft) -> Result<(), ProposalStoreError> {
        self.confined_dir("drafts", true)?;
        let key = draft.draft_id.clone();
        let lock = self.lock_path("drafts", &key)?;
        let _guard = ProposalMutex::acquire(lock, &key)?;
        self.write_json("drafts", &key, draft)
    }

    /// Loads one draft by identity.
    pub fn load_draft(&self, draft_id: &str) -> Result<Option<StoredDraft>, ProposalStoreError> {
        self.read_json("drafts", draft_id)
    }

    /// Finds the latest preserved draft for a token and task, if any.
    pub fn latest_draft(
        &self,
        token: &str,
        task_id: &str,
    ) -> Result<Option<StoredDraft>, ProposalStoreError> {
        let dir = self.confined_dir("drafts", false)?;
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io(&dir, error)),
        };
        let mut best: Option<StoredDraft> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            if let Ok(metadata) = fs::symlink_metadata(&path) {
                if metadata.file_type().is_symlink() {
                    return Err(io(&path, "proposal draft path is a symbolic link"));
                }
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(draft) = serde_json::from_str::<StoredDraft>(&content) else {
                continue;
            };
            if draft.token == token && draft.task_id == task_id {
                let replace = match &best {
                    None => true,
                    Some(current) => {
                        (draft.preserved_at_unix, draft.draft_id.clone())
                            > (current.preserved_at_unix, current.draft_id.clone())
                    }
                };
                if replace {
                    best = Some(draft);
                }
            }
        }
        Ok(best)
    }

    /// Saves one observed conflict candidate record atomically under
    /// its mutex. Rewriting the same deterministic identity is
    /// idempotent and preserves the record's content.
    pub fn save_conflict(&self, conflict: &StoredConflict) -> Result<(), ProposalStoreError> {
        self.confined_dir("conflicts", true)?;
        let key = conflict.conflict_id.clone();
        let lock = self.lock_path("conflicts", &key)?;
        let _guard = ProposalMutex::acquire(lock, &key)?;
        if self.read_json::<StoredConflict>("conflicts", &key)?.is_some() {
            return Ok(());
        }
        self.write_json("conflicts", &key, conflict)
    }

    /// Loads one stored conflict record by identity.
    pub fn load_conflict(
        &self,
        conflict_id: &str,
    ) -> Result<Option<StoredConflict>, ProposalStoreError> {
        let Some(conflict) = self.read_json::<StoredConflict>("conflicts", conflict_id)? else {
            return Ok(None);
        };
        if conflict.conflict_id != conflict_id {
            let path = self.record_path("conflicts", conflict_id)?;
            return Err(ProposalStoreError::IdentityMismatch {
                path: path.display().to_string(),
            });
        }
        Ok(Some(conflict))
    }

    /// Finds the latest stored conflict for a token and task.
    pub fn latest_conflict(
        &self,
        token: &str,
        task_id: &str,
    ) -> Result<Option<StoredConflict>, ProposalStoreError> {
        let dir = self.confined_dir("conflicts", false)?;
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io(&dir, error)),
        };
        let mut best: Option<StoredConflict> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(conflict) = serde_json::from_str::<StoredConflict>(&content) else {
                continue;
            };
            if conflict.token == token && conflict.task_id == task_id {
                let replace = match &best {
                    None => true,
                    Some(current) => {
                        (conflict.recorded_at_unix, conflict.conflict_id.clone())
                            > (current.recorded_at_unix, current.conflict_id.clone())
                    }
                };
                if replace {
                    best = Some(conflict);
                }
            }
        }
        Ok(best)
    }

    /// Saves one attributed resolution decision atomically under its
    /// mutex. An existing decision with the same deterministic identity
    /// is reused unchanged, so a retry after a restart emits no new
    /// decision.
    pub fn save_resolution(&self, resolution: &StoredResolution) -> Result<(), ProposalStoreError> {
        self.confined_dir("resolutions", true)?;
        let key = resolution.decision_id.clone();
        let lock = self.lock_path("resolutions", &key)?;
        let _guard = ProposalMutex::acquire(lock, &key)?;
        if self.read_json::<StoredResolution>("resolutions", &key)?.is_some() {
            return Ok(());
        }
        self.write_json("resolutions", &key, resolution)
    }

    /// Replaces an existing resolution decision under its own mutex
    /// (used only to confirm the same decision after publication).
    pub fn update_resolution(&self, resolution: &StoredResolution) -> Result<(), ProposalStoreError> {
        self.confined_dir("resolutions", true)?;
        let key = resolution.decision_id.clone();
        let lock = self.lock_path("resolutions", &key)?;
        let _guard = ProposalMutex::acquire(lock, &key)?;
        self.write_json("resolutions", &key, resolution)
    }

    /// Loads one resolution decision by identity.
    pub fn load_resolution(
        &self,
        decision_id: &str,
    ) -> Result<Option<StoredResolution>, ProposalStoreError> {
        let Some(resolution) = self.read_json::<StoredResolution>("resolutions", decision_id)? else {
            return Ok(None);
        };
        if resolution.decision_id != decision_id {
            let path = self.record_path("resolutions", decision_id)?;
            return Err(ProposalStoreError::IdentityMismatch {
                path: path.display().to_string(),
            });
        }
        Ok(Some(resolution))
    }

    /// Lists every stored resolution decision bound to a merged preview
    /// token (publication confirms them by task identity).
    pub fn resolutions_for_preview(
        &self,
        merged_preview_token: &str,
    ) -> Result<Vec<StoredResolution>, ProposalStoreError> {
        let dir = self.confined_dir("resolutions", false)?;
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io(&dir, error)),
        };
        let mut resolutions = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(resolution) = serde_json::from_str::<StoredResolution>(&content) else {
                continue;
            };
            if resolution.merged_preview_token.as_deref() == Some(merged_preview_token) {
                resolutions.push(resolution);
            }
        }
        resolutions.sort_by(|left, right| left.decision_id.cmp(&right.decision_id));
        Ok(resolutions)
    }

    /// Deterministic conflict identity over the three candidate
    /// revisions and the reported outcome.
    #[must_use]
    pub fn conflict_id(
        token: &str,
        task_id: &str,
        base_revision: &str,
        local_revision: &str,
        remote_revision: Option<&str>,
        remote_deleted: bool,
        outcome: &str,
    ) -> String {
        let remote_key = remote_revision.unwrap_or(if remote_deleted {
            "<deleted>"
        } else {
            "<absent>"
        });
        let seed = format!(
            "{token}|{task_id}|{base_revision}|{local_revision}|{remote_key}|{remote_deleted}|{outcome}"
        );
        format!("conflict-{}", &sha256_hex(seed.as_bytes())[..32])
    }

    /// Deterministic decision identity over the resolution inputs. The
    /// chosen sides are serialized in sorted field order.
    #[must_use]
    pub fn resolution_id(
        token: &str,
        task_id: &str,
        actor: &str,
        expected_remote_revision: &str,
        fields: &BTreeMap<String, String>,
    ) -> String {
        let chosen = fields
            .iter()
            .map(|(field, side)| format!("{field}={side}"))
            .collect::<Vec<_>>()
            .join(",");
        let seed = format!("{token}|{task_id}|{actor}|{expected_remote_revision}|{chosen}");
        format!("decision-{}", &sha256_hex(seed.as_bytes())[..32])
    }

    /// Saves (creates or updates) one item operation record under its
    /// mutex so a lost response is reconciled by operation identity.
    pub fn save_operation(&self, operation: &StoredOperation) -> Result<(), ProposalStoreError> {
        self.confined_dir("operations", true)?;
        let key = operation.operation_id.clone();
        let lock = self.lock_path("operations", &key)?;
        let _guard = ProposalMutex::acquire(lock, &key)?;
        self.write_json("operations", &key, operation)
    }

    /// Loads one operation record by identity.
    pub fn load_operation(
        &self,
        operation_id: &str,
    ) -> Result<Option<StoredOperation>, ProposalStoreError> {
        let Some(operation) = self.read_json::<StoredOperation>("operations", operation_id)? else {
            return Ok(None);
        };
        if operation.operation_id != operation_id {
            let path = self.record_path("operations", operation_id)?;
            return Err(ProposalStoreError::IdentityMismatch {
                path: path.display().to_string(),
            });
        }
        Ok(Some(operation))
    }

    /// Lists every stored preview in creation order (HDB-328
    /// bandeja). Records whose stored token does not match the
    /// file name fail closed with an identity mismatch, exactly as
    /// a direct load would.
    pub fn list_previews(&self) -> Result<Vec<StoredPreview>, ProposalStoreError> {
        let dir = self.confined_dir("previews", false)?;
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(io(&dir, error)),
        };
        let mut previews = Vec::new();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            if let Ok(metadata) = fs::symlink_metadata(&path) {
                if metadata.file_type().is_symlink() {
                    return Err(io(&path, "proposal record path is a symbolic link"));
                }
            }
            let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
                continue;
            };
            let Some(preview) = self.load_preview(stem)? else {
                continue;
            };
            previews.push(preview);
        }
        previews.sort_by(|left, right| {
            (left.created_at_unix, left.token.as_str())
                .cmp(&(right.created_at_unix, right.token.as_str()))
        });
        Ok(previews)
    }

    /// Removes one preview record by token (HDB-328 review
    /// transfer: the old token file is retired once the re-bound
    /// preview is stored under its new token).
    pub fn remove_preview(&self, token: &str) -> Result<(), ProposalStoreError> {
        let dir = self.confined_dir("previews", false)?;
        let path = self.record_path("previews", token)?;
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            if metadata.file_type().is_symlink() {
                return Err(io(&path, "proposal record path is a symbolic link"));
            }
        }
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(io(&dir, error)),
        }
    }

    /// Finds the latest operation record for one preview token and
    /// task (HDB-328 bandeja receipt lookup). Preference order is
    /// last updated, then operation identity, mirroring
    /// [`Self::latest_draft`].
    pub fn latest_operation_for(
        &self,
        token: &str,
        task_id: &str,
    ) -> Result<Option<StoredOperation>, ProposalStoreError> {
        let dir = self.confined_dir("operations", false)?;
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(io(&dir, error)),
        };
        let mut best: Option<StoredOperation> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|value| value.to_str()) != Some("json") {
                continue;
            }
            if let Ok(metadata) = fs::symlink_metadata(&path) {
                if metadata.file_type().is_symlink() {
                    return Err(io(&path, "proposal operation path is a symbolic link"));
                }
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            let Ok(operation) = serde_json::from_str::<StoredOperation>(&content) else {
                continue;
            };
            if operation.token == token && operation.task_id == task_id {
                let replace = match &best {
                    None => true,
                    Some(current) => {
                        (operation.updated_at_unix, operation.operation_id.clone())
                            > (current.updated_at_unix, current.operation_id.clone())
                    }
                };
                if replace {
                    best = Some(operation);
                }
            }
        }
        Ok(best)
    }

    /// Saves one versioned plan-proposal document (HDB-92 /
    /// DIST-PLAN1) atomically under its plan identity. The
    /// document is opaque JSON owned by the caller layer; this
    /// store only confines it to the `plans` sidecar subdir.
    pub fn save_plan(&self, plan_id: &str, document: &Value) -> Result<(), ProposalStoreError> {
        self.write_json("plans", plan_id, document)
    }

    /// Loads one plan-proposal document by plan identity, or
    /// `None` when unknown.
    pub fn load_plan(&self, plan_id: &str) -> Result<Option<Value>, ProposalStoreError> {
        self.read_json::<Value>("plans", plan_id)
    }

    /// Deterministic draft identity for a token, task and candidate body.
    #[must_use]
    pub fn draft_id(token: &str, task_id: &str, proposed_content: &str) -> String {
        let seed = format!("{token}|{task_id}|{proposed_content}");
        format!("draft-{}", &sha256_hex(seed.as_bytes())[..32])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::ProjectContext;
    use hodei_boards_core::EffectState;

    fn temp_backlog(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "hodei-proposals-{tag}-{}-{}",
            std::process::id(),
            now_unix()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("temp backlog");
        dir
    }

    fn preview(token: &str) -> StoredPreview {
        StoredPreview::new(
            token.to_string(),
            "nonce-1".to_string(),
            ProposalBinding {
                tenant: "local".to_string(),
                actor: "alice".to_string(),
                scope: "backlog".to_string(),
            },
            100,
            "2026-01-01T00:00:00Z".to_string(),
            vec![StoredPreviewItem {
                task_id: "TASK-1".to_string(),
                edit: serde_json::json!({ "title": "New" }),
                expected_revision: "a".repeat(64),
                original_content: "original".to_string(),
                proposed_content: Some("proposed".to_string()),
                proposed_revision: Some("b".repeat(64)),
                changed_fields: vec!["title".to_string()],
                mutated: true,
                claim: ClaimSnapshot {
                    provider: String::new(),
                    status: "none".to_string(),
                    was_active: false,
                    holder_subject: None,
                    generation: None,
                    quarantined: false,
                    unresolved_operations: 0,
                },
            }],
        )
    }

    #[test]
    fn preview_draft_and_operation_round_trip() {
        let backlog = temp_backlog("roundtrip");
        let store = FileProposalStore::new(&backlog);
        let token = format!("hdbprev1-{}", "c".repeat(64));
        store.save_preview(&preview(&token)).expect("save preview");
        let loaded = store.load_preview(&token).expect("load").expect("present");
        assert_eq!(
            loaded.items[0].proposed_content.as_deref(),
            Some("proposed")
        );
        assert_eq!(loaded.binding.actor, "alice");

        let draft = StoredDraft {
            schema_version: PROPOSALS_SCHEMA_VERSION,
            draft_id: FileProposalStore::draft_id(&token, "TASK-1", "proposed"),
            token: token.clone(),
            binding: loaded.binding.clone(),
            task_id: "TASK-1".to_string(),
            proposed_content: "proposed".to_string(),
            expected_revision: "a".repeat(64),
            current_revision: Some("d".repeat(64)),
            reason: "conflict".to_string(),
            preserved_at_unix: 120,
        };
        store.save_draft(&draft).expect("save draft");
        assert_eq!(
            store
                .latest_draft(&token, "TASK-1")
                .expect("latest")
                .expect("present")
                .draft_id,
            draft.draft_id
        );

        let operation = StoredOperation {
            schema_version: PROPOSALS_SCHEMA_VERSION,
            operation_id: "op-1".to_string(),
            batch_id: "batch-1".to_string(),
            token: token.clone(),
            binding: loaded.binding.clone(),
            task_id: "TASK-1".to_string(),
            expected_revision: "a".repeat(64),
            proposed_revision: "b".repeat(64),
            edit: serde_json::json!({ "title": "New" }),
            proposed_content: Some("proposed".to_string()),
            state: "prepared".to_string(),
            receipt: None,
            updated_at_unix: 130,
        };
        store.save_operation(&operation).expect("save operation");
        let mut loaded_operation = store
            .load_operation("op-1")
            .expect("load operation")
            .expect("present");
        assert_eq!(loaded_operation.state, "prepared");
        loaded_operation.receipt = Some(ItemReceipt::confirmed(
            "op-1",
            "TASK-1",
            Some("a".repeat(64)),
            &"b".repeat(64),
            true,
        ));
        loaded_operation.state = "done".to_string();
        store
            .save_operation(&loaded_operation)
            .expect("update operation");
        let done = store
            .load_operation("op-1")
            .expect("load")
            .expect("present");
        assert_eq!(done.state, "done");
        assert_eq!(done.receipt.expect("receipt").state, EffectState::Confirmed);
        let _ = fs::remove_dir_all(&backlog);
    }

    #[test]
    fn invalid_keys_and_symlinked_sidecar_fail_closed() {
        let backlog = temp_backlog("confinement");
        let store = FileProposalStore::new(&backlog);
        assert_eq!(
            store.load_preview("../escape"),
            Err(ProposalStoreError::InvalidKey("../escape".to_string()))
        );
        assert_eq!(
            store.load_operation(".."),
            Err(ProposalStoreError::InvalidKey("..".to_string()))
        );
        // Plant a symlinked .proposals pointing outside the backlog.
        let outside = temp_backlog("outside");
        std::os::unix::fs::symlink(&outside, backlog.join(".proposals")).expect("symlink");
        let token = format!("hdbprev1-{}", "e".repeat(64));
        let error = store
            .save_preview(&preview(&token))
            .expect_err("fail closed");
        assert!(
            matches!(error, ProposalStoreError::Io { .. }),
            "unexpected {error:?}"
        );
        let _ = fs::remove_dir_all(&backlog);
        let _ = fs::remove_dir_all(&outside);
    }

    #[test]
    fn preview_does_not_create_proposals_or_canonical_files() {
        let backlog = temp_backlog("nopreview");
        let store = FileProposalStore::new(&backlog);
        assert!(store.load_preview("missing").expect("missing").is_none());
        assert!(!backlog.join(".proposals").exists());
        let _ = fs::remove_dir_all(&backlog);
    }
}
