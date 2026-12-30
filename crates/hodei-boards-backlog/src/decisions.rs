//! Backlog.md-compatible project decision records.
//!
//! Decisions live as flat Markdown files under backlog/decisions and move to
//! backlog/archive/decisions when archived. The store accepts explicit roots so
//! future workspace records reuse the same rules without copying them.
//!
//! The implementation is split by reason to change into private
//! submodules: `parse` (reading decision files and listing stored
//! records), `questions` (the source-question reference), `links`
//! (canonical decision identity, ordering, and the promoted
//! question-decision link criterion) and `write` (create, update,
//! archive, restore and delete, plus serialization and rendering).
//! This module keeps the public facade: the shared types, the store
//! roots and the errors every submodule reports through, and it
//! re-exports the submodule items at their original paths.

mod links;
mod parse;
mod questions;
mod write;

#[cfg(test)]
mod tests;

use std::fmt;
use std::path::{Path, PathBuf};

use crate::config::{decision_status_values, BacklogConfig, ConfigNumber};
use crate::locks::{create_lock_path, LockError};
use crate::mutate::MutationError;
use crate::project::{CheckoutIdentity, ProjectContext};

pub use links::{
    decision_id_key, decision_ids_equal, decision_matches_answer, linked_promoted_decision,
    normalize_decision_id, validated_question_decision_links, PromotedDecisionRejection,
};
pub use parse::parse_decision;
pub use questions::{format_source_question, parse_source_question, SourceQuestion};
pub use write::{
    format_decision_plain_text, format_decision_plain_text_with_chain, render_decision_list_json,
    render_decision_view_json, render_decision_view_json_with_chain, serialize_decision,
    strip_decision_section_markers,
};

const DECISION_LOCK_SCOPE: &str = "decision";
const DECISION_PREFIX: &str = "decision-";

/// One project decision record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// Decision identifier such as decision-1.
    pub id: String,
    /// Decision title.
    pub title: String,
    /// Creation date or timestamp as stored.
    pub date: String,
    /// Decision status.
    pub status: String,
    /// Last update timestamp when recorded.
    pub updated_date: Option<String>,
    /// Replacing decision ID when superseded.
    pub superseded_by: Option<String>,
    /// Resolution, rejection, or supersession reason when recorded.
    pub resolution_reason: Option<String>,
    /// Context section body.
    pub context: String,
    /// Decision section body.
    pub decision: String,
    /// Consequences section body.
    pub consequences: String,
    /// Alternatives section body when present.
    pub alternatives: Option<String>,
    /// Originating task question for promoted decisions.
    pub source_question: Option<SourceQuestion>,
    /// Source project for workspace-scoped decisions.
    pub source_project: Option<String>,
    /// Source decision for workspace-scoped copies.
    pub source_decision_id: Option<String>,
    /// Promotion identity shared with the originating question.
    pub promotion_id: Option<String>,
    /// Markdown body without the frontmatter header.
    pub raw_content: String,
    /// True when the file lives under archive/decisions.
    pub archived: bool,
    /// File name inside the decisions or archive/decisions folder.
    pub path: String,
}

/// Input for creating a decision.
#[derive(Debug, Clone, Default)]
pub struct DecisionCreateInput {
    /// Decision title; must be non-empty after trimming.
    pub title: String,
    /// Requested status; defaults to proposed or the first configured status.
    pub status: Option<String>,
    /// Context body.
    pub context: Option<String>,
    /// Decision body.
    pub decision: Option<String>,
    /// Consequences body.
    pub consequences: Option<String>,
    /// Alternatives body when supplied.
    pub alternatives: Option<String>,
}

/// Input for updating a decision; absent fields keep their current value.
#[derive(Debug, Clone, Default)]
pub struct DecisionUpdateInput {
    /// Decision selector.
    pub id: String,
    /// Replacement title.
    pub title: Option<String>,
    /// Replacement status.
    pub status: Option<String>,
    /// Replacing decision ID; an empty string clears the link.
    pub superseded_by: Option<String>,
    /// Resolution, rejection, or supersession reason; an empty string clears it.
    pub resolution_reason: Option<String>,
    /// Explicit policy allowing substantive edits to keep an existing approval status.
    pub preserve_approval: bool,
    /// Replacement Context body.
    pub context: Option<String>,
    /// Replacement Decision body.
    pub decision: Option<String>,
    /// Replacement Consequences body.
    pub consequences: Option<String>,
    /// Replacement Alternatives body.
    pub alternatives: Option<String>,
    /// Expected SHA-256 hex revision of the stored file before editing.
    /// When provided and the file changed concurrently, the update fails
    /// with [`DecisionError::Conflict`] without overwriting the file or
    /// discarding the caller's draft. Absent keeps the legacy unfenced
    /// write (HDB-326 fence, mirroring documents/HDB-322).
    pub expected_revision: Option<String>,
}

/// One link in a decision's forward supersession chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionChainLink {
    /// Canonical decision ID.
    pub id: String,
    /// Decision title.
    pub title: String,
    /// Decision status.
    pub status: String,
    /// Resolution or supersession reason when recorded.
    pub resolution_reason: Option<String>,
    /// True when the linked decision is archived.
    pub archived: bool,
}

/// Result of archiving, restoring or deleting a decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecisionChange {
    /// Canonical decision ID.
    pub id: String,
    /// Task and draft IDs whose documentation list still names a moved path.
    pub listed_as_documenting_by: Vec<String>,
}

/// Typed failures of the decision surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecisionError {
    /// No decision claims the ID.
    NotFound {
        /// Requested selector.
        id: String,
    },
    /// The decision is archived and therefore read-only.
    Archived {
        /// Decision ID.
        id: String,
    },
    /// Restore or delete needs an archived decision.
    NotArchived {
        /// Decision ID.
        id: String,
        /// Requested operation.
        operation: &'static str,
    },
    /// Several files claim one decision ID.
    Ambiguous {
        /// Canonical ID shown in the message.
        id: String,
        /// Conflicting project-relative paths.
        candidates: Vec<String>,
    },
    /// The destination path already holds another file.
    FileExists {
        /// Decision ID.
        id: String,
        /// archive or restore.
        operation: &'static str,
        /// Taken project-relative path.
        path: String,
    },
    /// The decision changed on disk since the caller loaded its revision.
    Conflict {
        /// Decision ID.
        id: String,
        /// Revision expected by the caller.
        expected_revision: String,
        /// Current revision stored on disk.
        current_revision: String,
    },
    /// Validation or frontmatter refusal.
    Validation(String),
    /// A lock operation failed.
    Lock(LockError),
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
}

impl fmt::Display for DecisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { id } => write!(f, "Decision {id} not found"),
            Self::Archived { id } => write!(
                f,
                "Decision {id} is archived. Archived decisions are read-only. Restore it first: backlog decision restore {id}"
            ),
            Self::NotArchived { id, operation } => {
                if *operation == "delete" {
                    write!(
                        f,
                        "Decision {id} is not archived. A decision must be archived before it can be deleted."
                    )
                } else {
                    write!(f, "Decision {id} is not archived, so there is nothing to restore.")
                }
            }
            Self::Ambiguous { id, candidates } => {
                let mut sorted = candidates.clone();
                sorted.sort();
                writeln!(f, "Decision ID {id} is ambiguous; {} files match:", sorted.len())?;
                for candidate in &sorted {
                    writeln!(f, "  - {candidate}")?;
                }
                f.write_str("Run 'backlog doctor' to review the conflicting files.")
            }
            Self::FileExists {
                id,
                operation,
                path,
            } => {
                if *operation == "archive" {
                    write!(
                        f,
                        "Decision {id} cannot be archived: the archive already has a file at {path}."
                    )
                } else {
                    write!(
                        f,
                        "Decision {id} cannot be restored: the decisions folder already has a file at {path}."
                    )
                }
            }
            Self::Conflict {
                id,
                expected_revision,
                current_revision,
            } => write!(
                f,
                "Decision {id} changed concurrently (expected revision {expected_revision}, current revision {current_revision}). Refresh before saving; your draft was preserved."
            ),
            Self::Validation(message) => f.write_str(message),
            Self::Lock(error) => error.fmt(f),
            Self::Io { path, message } => write!(f, "Cannot access {path}: {message}"),
        }
    }
}

impl std::error::Error for DecisionError {}

impl From<LockError> for DecisionError {
    fn from(error: LockError) -> Self {
        Self::Lock(error)
    }
}

impl From<MutationError> for DecisionError {
    fn from(error: MutationError) -> Self {
        match error {
            MutationError::Validation(message)
            | MutationError::FrontmatterReference { message, .. } => Self::Validation(message),
            // Late CAS race in the atomic write: the stored bytes changed
            // after the fence check above. That is a conflict (409), not a
            // validation refusal; `MutationError::TaskChanged` carries no
            // revisions, so both stay empty here (mirrors documents).
            MutationError::TaskChanged { id } => Self::Conflict {
                id,
                expected_revision: String::new(),
                current_revision: String::new(),
            },
            MutationError::Lock(error) => Self::Lock(error),
            MutationError::Io { path, message } => Self::Io { path, message },
            other => Self::Validation(other.to_string()),
        }
    }
}

fn io_error(path: &Path, error: std::io::Error) -> DecisionError {
    DecisionError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Decision record port bound to explicit filesystem roots.
#[derive(Debug, Clone)]
pub struct DecisionStore {
    project_root: PathBuf,
    backlog_path: PathBuf,
    create_lock_dir: PathBuf,
    zero_padded_ids: Option<u32>,
    decision_statuses: Vec<String>,
    checkout_pin: Option<CheckoutIdentity>,
}

impl DecisionStore {
    /// Binds decision rules to an opened local project.
    #[must_use]
    pub fn from_project(project: &ProjectContext) -> Self {
        let zero_padded_ids = match project.config.zero_padded_ids {
            Some(ConfigNumber::Int(width)) if width > 0 => Some(width as u32),
            _ => None,
        };
        Self {
            project_root: project.root.clone(),
            backlog_path: project.backlog_path.clone(),
            create_lock_dir: create_lock_path(project),
            zero_padded_ids,
            decision_statuses: decision_status_values(&project.config),
            checkout_pin: project.checkout.clone(),
        }
    }

    /// Binds decision rules to explicit roots for future workspace records.
    #[must_use]
    pub fn from_roots(project_root: &Path, _backlog_dir_name: &str, backlog_path: &Path) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            backlog_path: backlog_path.to_path_buf(),
            create_lock_dir: backlog_path.join(".locks").join("create"),
            zero_padded_ids: None,
            decision_statuses: crate::config::DEFAULT_DECISION_STATUSES
                .iter()
                .map(|value| (*value).to_string())
                .collect(),
            checkout_pin: None,
        }
    }

    /// Sets the decision statuses accepted by this store.
    #[must_use]
    pub fn with_decision_statuses(mut self, statuses: Vec<String>) -> Self {
        if !statuses.is_empty() {
            self.decision_statuses = statuses;
        }
        self
    }

    /// Sets the zero-padding width used when allocating decision IDs.
    #[must_use]
    pub fn with_zero_padding(mut self, width: Option<u32>) -> Self {
        self.zero_padded_ids = width.filter(|value| *value > 0);
        self
    }

    /// Builds a store from the project config.
    #[must_use]
    pub fn with_config(mut self, config: &BacklogConfig) -> Self {
        let statuses = decision_status_values(config);
        if !statuses.is_empty() {
            self.decision_statuses = statuses;
        }
        self
    }

    /// Revalidates the session checkout pinned by `from_project`
    /// before a write (HDB-69); explicit-root stores carry no pin.
    fn ensure_checkout_current(&self) -> Result<(), DecisionError> {
        match &self.checkout_pin {
            None => Ok(()),
            Some(pin) => pin.ensure_current_at(&self.project_root).map_err(|error| {
                DecisionError::Lock(crate::locks::LockError::CheckoutChanged {
                    detail: match error {
                        crate::project::ProjectError::CheckoutChanged { message } => message,
                        other => other.to_string(),
                    },
                })
            }),
        }
    }

    /// Project root used for project-relative messages.
    #[must_use]
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// Absolute backlog directory path.
    #[must_use]
    pub fn backlog_path(&self) -> &Path {
        &self.backlog_path
    }

    /// Absolute active decisions directory.
    #[must_use]
    pub fn decisions_dir(&self) -> PathBuf {
        self.backlog_path.join("decisions")
    }

    /// Configured decision statuses accepted by this store.
    #[must_use]
    pub fn configured_statuses(&self) -> Vec<String> {
        if self.decision_statuses.is_empty() {
            crate::config::DEFAULT_DECISION_STATUSES
                .iter()
                .map(|value| (*value).to_string())
                .collect()
        } else {
            self.decision_statuses.clone()
        }
    }

    /// Absolute archived decisions directory.
    #[must_use]
    pub fn archive_decisions_dir(&self) -> PathBuf {
        self.backlog_path.join("archive").join("decisions")
    }

    /// Filesystem path of a decision according to its archived flag.
    #[must_use]
    pub fn file_path(&self, decision: &Decision) -> PathBuf {
        let root = if decision.archived {
            self.archive_decisions_dir()
        } else {
            self.decisions_dir()
        };
        root.join(&decision.path)
    }

    /// Project-relative path with forward slashes for messages.
    #[must_use]
    pub fn content_record_project_path(&self, decision: &Decision) -> String {
        let absolute = self.file_path(decision);
        match absolute.strip_prefix(&self.project_root) {
            Ok(relative) => relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/"),
            Err(_) => absolute.to_string_lossy().replace('\\', "/"),
        }
    }
}
