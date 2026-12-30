//! Backlog.md-compatible Markdown document records.
//!
//! This module owns the local document surface: managed documents identified
//! by frontmatter ID, ordinary Markdown files selected by their exact
//! docs-relative path, nested folders, archive moves and preserving edits.
//! The document store accepts an explicit backlog root so future workspace
//! records reuse these rules without copying them.

//! The implementation is split by reason to change into private
//! submodules: `locator` (selector, path and ID resolution plus file
//! discovery), `parse` (frontmatter and Markdown reading), `render`
//! (preserving serialization and plain-file rewriting) and `lifecycle`
//! (create, update, archive, restore and delete orchestration). This
//! module keeps the public facade: the shared types, the store roots and
//! the errors every submodule reports through.

mod lifecycle;
mod locator;
mod parse;
mod render;

use std::fmt;
use std::path::{Path, PathBuf};

use crate::config::ConfigNumber;
use crate::locks::{create_lock_path, LockError};
use crate::mutate::MutationError;
use crate::project::{CheckoutIdentity, ProjectContext};

pub use locator::{
    document_id_key, document_ids_equal, document_selector,
    get_document_sub_path_from_relative_path, is_document_file_selector, normalize_document_id,
    normalize_document_relative_path, normalize_document_sub_path,
};

use locator::join_relative;

/// Line printed above an archived document by doc view.
pub const ARCHIVED_DOCUMENT_NOTICE: &str = "This document is archived and read-only.";

/// Accepted document type values.
pub const DOCUMENT_TYPE_VALUES: [&str; 4] = ["readme", "guide", "specification", "other"];

const DOCUMENT_OWNED_KEYS: [&str; 6] = [
    "id",
    "title",
    "type",
    "created_date",
    "updated_date",
    "tags",
];
const DOCUMENT_ALWAYS_SERIALIZED: [&str; 4] = ["id", "title", "type", "created_date"];
const DOCUMENT_LOCK_SCOPE: &str = "document";

/// Whether a document record is managed by ID or is an ordinary Markdown file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentKind {
    /// Managed record with an id in frontmatter and an ID-prefixed filename.
    Managed,
    /// Ordinary Markdown file without an id, addressed by its exact path.
    File,
}

/// Explicit selector namespace accepted by document reads and edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DocumentSelectorKind {
    /// Resolve only a managed document by ID.
    Managed,
    /// Resolve only an ordinary Markdown file by docs-relative path.
    File,
}

/// A managed or ordinary Markdown document record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Document {
    /// Managed or ordinary file record.
    pub kind: DocumentKind,
    /// Managed ID; empty for ordinary Markdown files.
    pub id: String,
    /// Docs-relative path (archive-relative for archived records), forward slashes.
    pub path: String,
    /// Display title.
    pub title: String,
    /// Document type, defaulting to other.
    pub doc_type: String,
    /// Creation date or timestamp as stored.
    pub created_date: String,
    /// Last update timestamp when recorded.
    pub updated_date: Option<String>,
    /// Tags in order.
    pub tags: Vec<String>,
    /// Markdown body without the frontmatter header.
    pub raw_content: String,
    /// True when the file currently lives under archive/docs.
    pub archived: bool,
}

impl Document {
    /// Managed records carry an ID; ordinary files do not.
    #[must_use]
    pub fn is_managed(&self) -> bool {
        self.kind == DocumentKind::Managed
    }
}

/// Lightweight document metadata returned without retaining the Markdown body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentSummary {
    /// Managed or ordinary file record.
    pub kind: DocumentKind,
    /// Managed ID; empty for ordinary Markdown files.
    pub id: String,
    /// Docs-relative path (archive-relative for archived records), forward slashes.
    pub path: String,
    /// Display title.
    pub title: String,
    /// Document type, defaulting to other.
    pub doc_type: String,
    /// Creation date or timestamp as stored.
    pub created_date: String,
    /// Last update timestamp when recorded.
    pub updated_date: Option<String>,
    /// Tags in order.
    pub tags: Vec<String>,
    /// True when the file currently lives under archive/docs.
    pub archived: bool,
}

impl From<&Document> for DocumentSummary {
    fn from(document: &Document) -> Self {
        Self {
            kind: document.kind,
            id: document.id.clone(),
            path: document.path.clone(),
            title: document.title.clone(),
            doc_type: document.doc_type.clone(),
            created_date: document.created_date.clone(),
            updated_date: document.updated_date.clone(),
            tags: document.tags.clone(),
            archived: document.archived,
        }
    }
}

/// Input for creating a managed document.
#[derive(Debug, Clone, Default)]
pub struct DocumentCreateInput {
    /// Document title; must be non-empty after trimming.
    pub title: String,
    /// Initial Markdown body.
    pub content: Option<String>,
    /// Document type, defaulting to other.
    pub doc_type: Option<String>,
    /// Optional docs-relative subdirectory.
    pub path: Option<String>,
    /// Optional initial tags.
    pub tags: Option<Vec<String>>,
}

/// Input for updating a managed document or ordinary Markdown file.
#[derive(Debug, Clone, Default)]
pub struct DocumentUpdateInput {
    /// Managed ID or docs-relative path selector.
    pub id: String,
    /// Explicit selector namespace; None resolves managed IDs first.
    pub selector_kind: Option<DocumentSelectorKind>,
    /// Replacement title.
    pub title: Option<String>,
    /// Replacement Markdown body.
    pub content: Option<String>,
    /// Replacement document type (managed only).
    pub doc_type: Option<String>,
    /// Move the managed document under this docs-relative subdirectory.
    pub path: Option<String>,
    /// Replacement tags (managed only); an empty vector clears them.
    pub tags: Option<Vec<String>>,
    /// Expected SHA-256 hex revision of the stored file before editing.
    /// When provided and the file changed concurrently, the update fails with
    /// [`DocumentError::Conflict`] without overwriting the file or discarding
    /// the caller's draft.
    pub expected_revision: Option<String>,
}

/// Result of archiving, restoring or deleting a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DocumentChange {
    /// Canonical document ID.
    pub id: String,
    /// Task and draft IDs whose documentation list still names a moved path.
    pub listed_as_documenting_by: Vec<String>,
}

/// Typed failures of the document surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocumentError {
    /// No document claims the ID or file selector.
    NotFound {
        /// Requested selector.
        id: String,
    },
    /// The document is archived and therefore read-only.
    Archived {
        /// Document ID.
        id: String,
    },
    /// Restore or delete needs an archived document.
    NotArchived {
        /// Document ID.
        id: String,
        /// Requested operation.
        operation: &'static str,
    },
    /// Several files claim one document ID.
    Ambiguous {
        /// Canonical ID shown in the message.
        id: String,
        /// Conflicting project-relative paths.
        candidates: Vec<String>,
    },
    /// The document changed on disk since the caller loaded its revision.
    Conflict {
        /// Document ID or docs-relative file path.
        id: String,
        /// Revision expected by the caller.
        expected_revision: String,
        /// Current revision stored on disk.
        current_revision: String,
    },
    /// The destination path already holds another file.
    FileExists {
        /// Document ID.
        id: String,
        /// archive or restore.
        operation: &'static str,
        /// Taken project-relative path.
        path: String,
    },
    /// Validation, path or frontmatter refusal.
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

impl fmt::Display for DocumentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound { id } => write!(f, "Document not found: {id}"),
            Self::Archived { id } => write!(
                f,
                "Document {id} is archived. Archived documents are read-only. Restore it first: backlog doc restore {id}"
            ),
            Self::NotArchived { id, operation } => {
                if *operation == "delete" {
                    write!(
                        f,
                        "Document {id} is not archived. A document must be archived before it can be deleted."
                    )
                } else {
                    write!(f, "Document {id} is not archived, so there is nothing to restore.")
                }
            }
            Self::Ambiguous { id, candidates } => {
                let mut sorted = candidates.clone();
                sorted.sort();
                writeln!(f, "Document ID {id} is ambiguous; {} files match:", sorted.len())?;
                for candidate in &sorted {
                    writeln!(f, "  - {candidate}")?;
                }
                f.write_str("Run 'backlog doctor' to review the conflicting files.")
            }
            Self::Conflict {
                id,
                expected_revision,
                current_revision,
            } => write!(
                f,
                "Document {id} changed concurrently (expected revision {expected_revision}, current revision {current_revision}). Refresh before saving; your draft was preserved."
            ),
            Self::FileExists {
                id,
                operation,
                path,
            } => {
                if *operation == "archive" {
                    write!(
                        f,
                        "Document {id} cannot be archived: the archive already has a file at {path}."
                    )
                } else {
                    write!(
                        f,
                        "Document {id} cannot be restored: the docs folder already has a file at {path}."
                    )
                }
            }
            Self::Validation(message) => f.write_str(message),
            Self::Lock(error) => error.fmt(f),
            Self::Io { path, message } => write!(f, "Cannot access {path}: {message}"),
        }
    }
}

impl std::error::Error for DocumentError {}

impl From<LockError> for DocumentError {
    fn from(error: LockError) -> Self {
        Self::Lock(error)
    }
}

impl From<MutationError> for DocumentError {
    fn from(error: MutationError) -> Self {
        match error {
            MutationError::Validation(message)
            | MutationError::FrontmatterReference { message, .. } => Self::Validation(message),
            // Late CAS race in the atomic write: the stored bytes changed
            // after the fence check above. That is a conflict (409), not a
            // validation refusal; `MutationError::TaskChanged` carries no
            // revisions, so both stay empty here.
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

fn io_error(path: &Path, error: std::io::Error) -> DocumentError {
    DocumentError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

/// Document record port bound to explicit filesystem roots.
///
/// Workspace records build this with [DocumentStore::from_roots] and an
/// explicit backlog directory, so the document rules live in one place.
#[derive(Debug, Clone)]
pub struct DocumentStore {
    project_root: PathBuf,
    backlog_dir_name: String,
    backlog_path: PathBuf,
    create_lock_dir: PathBuf,
    zero_padded_ids: Option<u32>,
    checkout_pin: Option<CheckoutIdentity>,
}

impl DocumentStore {
    /// Binds the document record rules to an opened local project.
    #[must_use]
    pub fn from_project(project: &ProjectContext) -> Self {
        let zero_padded_ids = match project.config.zero_padded_ids {
            Some(ConfigNumber::Int(width)) if width > 0 => Some(width as u32),
            _ => None,
        };
        Self {
            project_root: project.root.clone(),
            backlog_dir_name: project.backlog_dir_name.clone(),
            backlog_path: project.backlog_path.clone(),
            create_lock_dir: create_lock_path(project),
            zero_padded_ids,
            checkout_pin: project.checkout.clone(),
        }
    }

    /// Binds the document record rules to explicit roots.
    ///
    /// The explicit form is the records port for workspace-owned documents:
    /// it does not require a local ProjectContext and never initializes a
    /// project folder. Project-relative messages use the supplied roots.
    #[must_use]
    pub fn from_roots(project_root: &Path, backlog_dir_name: &str, backlog_path: &Path) -> Self {
        Self {
            project_root: project_root.to_path_buf(),
            backlog_dir_name: backlog_dir_name.to_string(),
            backlog_path: backlog_path.to_path_buf(),
            create_lock_dir: backlog_path.join(".locks").join("create"),
            zero_padded_ids: None,
            checkout_pin: None,
        }
    }

    /// Sets the zero-padding width used when allocating document IDs.
    #[must_use]
    pub fn with_zero_padding(mut self, width: Option<u32>) -> Self {
        self.zero_padded_ids = width.filter(|value| *value > 0);
        self
    }

    /// Revalidates the session checkout pinned by `from_project`
    /// before a write (HDB-69); explicit-root stores carry no pin.
    fn ensure_checkout_current(&self) -> Result<(), DocumentError> {
        match &self.checkout_pin {
            None => Ok(()),
            Some(pin) => pin.ensure_current_at(&self.project_root).map_err(|error| {
                DocumentError::Lock(crate::locks::LockError::CheckoutChanged {
                    detail: match error {
                        crate::project::ProjectError::CheckoutChanged { message } => message,
                        other => other.to_string(),
                    },
                })
            }),
        }
    }

    /// Project root used for project-relative report paths.
    #[must_use]
    pub fn project_root(&self) -> &Path {
        &self.project_root
    }

    /// Backlog directory name shown in CLI paths.
    #[must_use]
    pub fn backlog_dir_name(&self) -> &str {
        &self.backlog_dir_name
    }

    /// Absolute backlog directory path.
    #[must_use]
    pub fn backlog_path(&self) -> &Path {
        &self.backlog_path
    }

    /// Absolute active docs directory.
    #[must_use]
    pub fn docs_dir(&self) -> PathBuf {
        self.backlog_path.join("docs")
    }

    /// Absolute archived docs directory.
    #[must_use]
    pub fn archive_docs_dir(&self) -> PathBuf {
        self.backlog_path.join("archive").join("docs")
    }

    /// CLI path line for an active document: backlogDirName/docs/relativePath.
    #[must_use]
    pub fn display_path(&self, document: &Document) -> String {
        format!("{}/docs/{}", self.backlog_dir_name, document.path)
    }

    /// Filesystem path of a document according to its archived flag.
    #[must_use]
    pub fn file_path(&self, document: &Document) -> PathBuf {
        let root = if document.archived {
            self.archive_docs_dir()
        } else {
            self.docs_dir()
        };
        join_relative(&root, &document.path)
    }

    /// Project-relative path with forward slashes for messages and links.
    #[must_use]
    pub fn content_record_project_path(&self, document: &Document) -> String {
        let absolute = self.file_path(document);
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
