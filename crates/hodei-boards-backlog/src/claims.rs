//! Native claim reservations and eligibility explanation (HDB-29 / AG-01).
//!
//! The compatible profile keeps the incumbent file-lock provider of
//! [`crate::locks`]: a claim is a durable record under the backlog
//! `.locks` directory, serialized by a short-lived mutex directory so
//! competing processes never both observe a free scope. Generations,
//! leases and quarantine follow the shared pure contract in
//! `hodei_boards_core::claims`; this module only persists records and
//! runs the confirmation point that fences mutations.
//!
//! Declared seam: the HDB-22 operation journal is NOT composed into
//! the local CLI task-mutation flows. `confirm_mutation` is therefore
//! the real confirmation point for claim-gated mutations in this
//! profile (generation, holder, lease, quarantine and observed
//! revision revalidated while the claim mutex is held, before the
//! mutation closure runs); plain `task edit` without a claim keeps its
//! incumbent lock semantics and does not claim journal atomicity.
//!
//! Delegation: the compatible provider has no verified-principal
//! channel, so it declares verified delegation unsupported
//! (`delegation_supported = false` in every report) and refuses grant
//! presentations instead of treating a context reference as a grant.
//!
//! Shared exclusivity across sibling worktrees (HDB-72 / DIST-CLA1):
//! a store built for a project whose session pinned a Git checkout
//! identity (HDB-69) keeps its records under the clone's common Git
//! directory — the same anchor the create lock uses — discriminated
//! by the project-relative backlog location, so linked worktrees of
//! one clone contend for one reservation per source and task while
//! independent clones and distinct projects in one clone reserve
//! the same human task ID independently. Records written before the
//! shared location existed keep governing the checkout that wrote
//! them through a read fallback to its legacy `.locks` directory —
//! honored at home (holder, generation and lease continue
//! uninterrupted) without being converted into global reservations:
//! the first shared write for a scope becomes the record every
//! sibling worktree shares (new writes also mirror to the legacy
//! directory best-effort for older binaries in the same checkout),
//! and mutating operations revalidate the pinned checkout before
//! touching the store, mirroring the task locks.
//!
//! The implementation is split by reason to change into private
//! submodules: `file_store` (the durable reservation: shared
//! location, source discriminator, record persistence and the
//! reservation operations), `locking` (the mutex directory
//! primitive), `eligibility` (the shared eligibility explanation,
//! which counts hidden dependencies without naming them) and
//! `presentation` (JSON and plain-text forms). This module keeps
//! the public facade: the shared helpers and the error type, plus
//! re-exports of every submodule item at its original path. The
//! coordination of a reservation (pinned-checkout revalidation,
//! mutex acquisition, decision, write) stays in `FileClaimStore`.

mod eligibility;
mod file_store;
mod locking;
mod presentation;

use std::fmt;
use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_core::ClaimError;

use crate::locks::sha256_hex;
use crate::task::Task;

pub use eligibility::{
    claim_summary_fields, dependents_impact, explain_eligibility, AuthorizationVerdict,
    ClaimLookup, EligibilityInput, EligibilityReport,
};
pub use file_store::{
    claim_scope_visibility_for_project, claim_source_key, FileClaimStore, CLAIM_SCOPE_LOCAL,
    CLAIM_SCOPE_SHARED_CLONE, CLAIM_SCOPE_SHARED_SERVICE, CLAIM_SCOPE_UNKNOWN,
};
pub use presentation::{claim_record_json, eligibility_json, render_eligibility_plain};

/// Failure of a file claim store operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimStoreError {
    /// Shared claim-contract failure.
    Claim(ClaimError),
    /// Filesystem failure (including a corrupt claim record; a record
    /// that cannot be read never counts as a free scope).
    Io {
        /// Path involved.
        path: String,
        /// Message.
        message: String,
    },
    /// The claim mutex was held past the acquisition timeout.
    LockTimeout {
        /// Scope whose mutex timed out.
        scope: String,
    },
    /// The checkout pinned when the session opened changed before
    /// the write (branch change, detached HEAD, or moved worktree).
    CheckoutChanged {
        /// Pinned-versus-current differences, in plain words.
        detail: String,
    },
}

impl fmt::Display for ClaimStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Claim(error) => write!(f, "{error}"),
            Self::Io { path, message } => write!(f, "Cannot access {path}: {message}"),
            Self::LockTimeout { scope } => {
                write!(f, "claim lock for {scope} was held past the timeout; retry")
            }
            Self::CheckoutChanged { detail } => write!(
                f,
                "Checkout changed since this session was opened: {detail}. Refusing to write; reopen the session in the intended checkout and retry."
            ),
        }
    }
}

impl std::error::Error for ClaimStoreError {}

impl From<ClaimError> for ClaimStoreError {
    fn from(error: ClaimError) -> Self {
        Self::Claim(error)
    }
}

fn io(path: &Path, error: impl fmt::Display) -> ClaimStoreError {
    ClaimStoreError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Current time as Unix seconds.
#[must_use]
pub fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

/// SHA-256 revision of a file's bytes, when readable. This is the
/// revision a claim observes: an external writer moving it is detected
/// at confirmation without acquiring fencing for the mover.
#[must_use]
pub fn file_revision(path: &Path) -> Option<String> {
    fs::read(path).ok().map(|bytes| sha256_hex(&bytes))
}

/// Observed revision of one loaded task file, when it has one.
#[must_use]
pub fn task_revision(task: &Task) -> Option<String> {
    task.file_path.as_deref().and_then(file_revision)
}
