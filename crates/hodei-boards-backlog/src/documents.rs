//! Backlog.md-compatible Markdown document records.
//!
//! This module owns the local document surface: managed documents identified
//! by frontmatter ID, ordinary Markdown files selected by their exact
//! docs-relative path, nested folders, archive moves and preserving edits.
//! The document store accepts an explicit backlog root so future workspace
//! records reuse these rules without copying them.

use std::collections::VecDeque;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::config::ConfigNumber;
use crate::locks::{
    acquire_content_record_lock, acquire_create_lock_at, create_lock_path, sha256_hex,
    utc_now_timestamp, ContentRecordLockGuard, LockError,
};
use crate::mutate::{
    collect_unknown_frontmatter_with, move_to_new_path, preserved_merge_conflict_with,
    sanitize_filename, validate_merged_owned_fields_with, validate_owned_yaml_fields_with,
    validate_preserved_yaml_with, write_document_atomically, write_new_file_owned, yaml_list,
    yaml_scalar, AtomicWrite, MutationError,
};
use crate::project::{CheckoutIdentity, ProjectContext};
use crate::task::parse_task;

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
            MutationError::TaskChanged { id } => Self::Validation(format!(
                "Document {id} has changed. Refresh and discard your edits before saving."
            )),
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

    /// Lists active documents under docs, skipping unreadable files.
    pub fn list_documents(&self) -> Result<Vec<Document>, DocumentError> {
        let mut unreadable = Vec::new();
        self.read_documents_under(
            &self.docs_dir(),
            &self.archive_docs_dir(),
            false,
            &mut unreadable,
        )
    }

    /// Lists archived documents, each marked archived.
    pub fn list_archived_documents(&self) -> Result<Vec<Document>, DocumentError> {
        let mut unreadable = Vec::new();
        let mut docs = self.read_documents_under(
            &self.archive_docs_dir(),
            &self.docs_dir(),
            true,
            &mut unreadable,
        )?;
        for document in &mut docs {
            document.archived = true;
        }
        Ok(docs)
    }

    /// Resolves a managed ID or ordinary Markdown path across docs and archive.
    ///
    /// A leading ./ forces an ordinary file selector even when a managed ID
    /// has the same spelling. Multiple files claiming one ID fail closed.
    pub fn get_document(
        &self,
        selector: &str,
        kind: Option<DocumentSelectorKind>,
    ) -> Result<Option<Document>, DocumentError> {
        let mut documents = self.list_documents()?;
        documents.extend(self.list_archived_documents()?);
        self.find_document_in(&documents, selector, kind)
    }

    fn find_document_in(
        &self,
        documents: &[Document],
        selector: &str,
        kind: Option<DocumentSelectorKind>,
    ) -> Result<Option<Document>, DocumentError> {
        if kind == Some(DocumentSelectorKind::Managed) {
            return self.find_document_by_id(documents, selector);
        }
        let qualified_file = kind.is_none() && selector.starts_with("./");
        if kind.is_none() && !qualified_file {
            if let Some(managed) = self.find_document_by_id(documents, selector)? {
                return Ok(Some(managed));
            }
        }
        let path = if qualified_file {
            &selector[2..]
        } else {
            selector
        };
        if !is_document_file_selector(path) {
            return Ok(None);
        }
        Ok(documents
            .iter()
            .find(|document| {
                document.kind == DocumentKind::File && !document.archived && document.path == path
            })
            .cloned())
    }

    fn find_document_by_id(
        &self,
        documents: &[Document],
        id: &str,
    ) -> Result<Option<Document>, DocumentError> {
        let matches: Vec<&Document> = documents
            .iter()
            .filter(|document| document_ids_equal(id, &document.id))
            .collect();
        if matches.len() > 1 {
            let mut candidates: Vec<String> = matches
                .iter()
                .map(|document| self.content_record_project_path(document))
                .collect();
            candidates.sort();
            return Err(DocumentError::Ambiguous {
                id: normalize_document_id(id),
                candidates,
            });
        }
        Ok(matches.first().map(|document| (*document).clone()))
    }

    /// Text printed by doc view: stored source, prefixed for archived records.
    pub fn view_text(&self, document: &Document) -> Option<String> {
        let path = self.file_path(document);
        let bytes = fs::read(path).ok()?;
        let source = String::from_utf8(bytes).ok()?;
        if document.archived {
            Some(format!("{ARCHIVED_DOCUMENT_NOTICE}\n\n{source}"))
        } else {
            Some(source)
        }
    }

    /// Creates one managed document with a fresh document ID.
    pub fn create_document(&self, input: DocumentCreateInput) -> Result<Document, DocumentError> {
        let title = input.title.trim().to_string();
        if title.is_empty() {
            return Err(DocumentError::Validation(
                "Title is required to create a document.".to_string(),
            ));
        }
        let sub_path = normalize_document_sub_path(input.path.as_deref())?;
        let tags = normalize_string_list(input.tags.as_deref());
        let doc_type = normalize_document_type(input.doc_type.as_deref())?
            .unwrap_or("other")
            .to_string();
        self.ensure_checkout_current()?;
        let guard = acquire_create_lock_at(&self.create_lock_dir)?;
        let id = self.generate_next_doc_id()?;
        guard.ensure_owned()?;
        let document = Document {
            kind: DocumentKind::Managed,
            id: normalize_document_id(&id),
            path: String::new(),
            title,
            doc_type,
            created_date: utc_now_timestamp(),
            updated_date: None,
            tags: tags.unwrap_or_default(),
            raw_content: input.content.unwrap_or_default(),
            archived: false,
        };
        let saved = self.write_managed_document(document, sub_path, None, None)?;
        drop(guard);
        Ok(self
            .get_document(&saved.id, Some(DocumentSelectorKind::Managed))?
            .unwrap_or(saved))
    }

    /// Updates a managed document or ordinary Markdown file under its record lock.
    pub fn update_document(&self, input: DocumentUpdateInput) -> Result<Document, DocumentError> {
        let mut selector = input.id.clone();
        let mut kind = input.selector_kind;
        if kind.is_none() && selector.starts_with("./") {
            selector = selector[2..].to_string();
            kind = Some(DocumentSelectorKind::File);
        } else if kind.is_none() && is_document_file_selector(&selector) {
            let resolved = self.get_document(&selector, None)?;
            kind = Some(
                if resolved.map(|document| document.kind) == Some(DocumentKind::File) {
                    DocumentSelectorKind::File
                } else {
                    DocumentSelectorKind::Managed
                },
            );
        }
        let lock_key = match kind {
            Some(DocumentSelectorKind::File) => Some(format!("file:{selector}")),
            Some(DocumentSelectorKind::Managed) | None => document_id_key(&selector),
        };
        self.ensure_checkout_current()?;
        let guard = match lock_key {
            Some(key) => Some(acquire_content_record_lock(
                &self.backlog_path,
                DOCUMENT_LOCK_SCOPE,
                &key,
            )?),
            None => None,
        };
        let existing =
            self.get_document(&selector, kind)?
                .ok_or_else(|| DocumentError::NotFound {
                    id: selector.clone(),
                })?;
        if existing.archived {
            return Err(DocumentError::Archived {
                id: existing.id.clone(),
            });
        }
        self.apply_document_changes(&existing, input, guard.as_ref())
    }

    fn apply_document_changes(
        &self,
        existing: &Document,
        input: DocumentUpdateInput,
        guard: Option<&ContentRecordLockGuard>,
    ) -> Result<Document, DocumentError> {
        let normalized_title = input.title.as_deref().map(str::trim);
        if input.title.is_some() && normalized_title.unwrap_or("").is_empty() {
            return Err(DocumentError::Validation(
                "Document title cannot be empty.".to_string(),
            ));
        }
        if existing.kind == DocumentKind::File {
            if input.tags.is_some() || input.doc_type.is_some() || input.path.is_some() {
                return Err(DocumentError::Validation(
                    "Only the title and body of a Markdown file can be edited.".to_string(),
                ));
            }
            if input.title.is_none() && input.content.is_none() {
                return Ok(existing.clone());
            }
            let file_path = self.file_path(existing);
            let original =
                fs::read_to_string(&file_path).map_err(|error| io_error(&file_path, error))?;
            let current = parse_document(&original, Some(&existing.path))?;
            if current.kind != DocumentKind::File {
                return Err(DocumentError::Validation(
                    "This file now belongs to a managed document.".to_string(),
                ));
            }
            let updated = update_markdown_file(
                &original,
                &current.title,
                normalized_title,
                input.content.as_deref(),
            )?;
            if updated != original {
                let expected_preimage = sha256_hex(original.as_bytes());
                let verify_owner = || -> Result<(), MutationError> {
                    if let Some(guard) = guard {
                        guard.ensure_owned().map_err(MutationError::Lock)?;
                    }
                    Ok(())
                };
                let document_key = if existing.id.is_empty() {
                    existing.path.clone()
                } else {
                    existing.id.clone()
                };
                let changed = || MutationError::TaskChanged {
                    id: document_key.clone(),
                };
                let spec = AtomicWrite {
                    expected_preimage: &expected_preimage,
                    verify_owner: &verify_owner,
                    changed: &changed,
                };
                write_document_atomically(&file_path, &file_path, &updated, &spec)?;
            }
            return parse_document(&updated, Some(&existing.path));
        }
        let tags = match input.tags.as_deref() {
            Some(values) => normalize_string_list(Some(values)).unwrap_or_default(),
            None => existing.tags.clone(),
        };
        let doc_type = match normalize_document_type(input.doc_type.as_deref())? {
            Some(value) => value.to_string(),
            None => existing.doc_type.clone(),
        };
        let sub_path = match input.path.as_deref() {
            Some(value) => normalize_document_sub_path(Some(value))?,
            None => get_document_sub_path_from_relative_path(&existing.path)?,
        };
        let mut updated = existing.clone();
        updated.id = normalize_document_id(&existing.id);
        if let Some(title) = normalized_title {
            updated.title = title.to_string();
        }
        updated.doc_type = doc_type;
        if let Some(content) = input.content {
            updated.raw_content = content;
        }
        updated.updated_date = Some(utc_now_timestamp());
        updated.tags = tags;
        let old_path = self.file_path(existing);
        let original_source = fs::read_to_string(&old_path).ok();
        if let Some(source) = original_source.as_deref() {
            validate_document_frontmatter(guard, existing, &updated, source)?;
        }
        let saved =
            self.write_managed_document(updated, sub_path, original_source.as_deref(), guard)?;
        Ok(self
            .get_document(&saved.id, Some(DocumentSelectorKind::Managed))?
            .unwrap_or(saved))
    }

    fn write_managed_document(
        &self,
        mut document: Document,
        sub_path: String,
        original_source: Option<&str>,
        guard: Option<&ContentRecordLockGuard>,
    ) -> Result<Document, DocumentError> {
        let canonical_id = normalize_document_id(&document.id);
        let filename = format!(
            "{} - {}.md",
            canonical_id,
            sanitize_filename(&document.title)
        );
        require_record_filename(&filename, "Document")?;
        document.id = canonical_id;
        let relative_path = if sub_path.is_empty() {
            filename
        } else {
            format!("{sub_path}/{filename}")
        };
        let docs_dir = self.docs_dir();
        let target = join_relative(&docs_dir, &relative_path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }
        let loaded_from = if document.path.is_empty() {
            None
        } else {
            Some(join_relative(&docs_dir, &document.path))
        };
        let original = match original_source {
            Some(source) => Some(source.to_string()),
            None => loaded_from
                .as_ref()
                .and_then(|path| fs::read_to_string(path).ok()),
        };
        let unknown = match original
            .as_deref()
            .and_then(|source| markdown_header(source).ok().flatten())
        {
            Some(header) => {
                let eol = if header.fields.contains("\r\n") {
                    "\r\n"
                } else if original
                    .as_deref()
                    .is_some_and(|source| source.contains("\r\n"))
                {
                    "\r\n"
                } else {
                    "\n"
                };
                collect_unknown_frontmatter_with(header.fields, eol, &DOCUMENT_OWNED_KEYS)
            }
            None => String::new(),
        };
        document.created_date = normalize_stored_timestamp(&document.created_date);
        if let Some(updated) = document.updated_date.as_deref() {
            document.updated_date = Some(normalize_stored_timestamp(updated));
        }
        let serialized = serialize_document(&document, &unknown);
        let expected_preimage = match original.as_deref() {
            Some(source) => Some(sha256_hex(source.as_bytes())),
            None => match loaded_from.as_deref() {
                Some(path) if path.exists() || fs::symlink_metadata(path).is_ok() => {
                    let bytes = fs::read(path).map_err(|error| io_error(path, error))?;
                    Some(sha256_hex(&bytes))
                }
                _ => None,
            },
        };
        let document_id = document.id.clone();
        let verify_owner = || -> Result<(), MutationError> {
            if let Some(guard) = guard {
                guard.ensure_owned().map_err(MutationError::Lock)?;
            }
            Ok(())
        };
        let changed = || MutationError::TaskChanged {
            id: document_id.clone(),
        };
        match loaded_from {
            Some(old_path) if old_path.exists() || fs::symlink_metadata(&old_path).is_ok() => {
                let Some(expected) = expected_preimage.as_deref() else {
                    return Err(DocumentError::Io {
                        path: old_path.display().to_string(),
                        message:
                            "the previous document bytes could not be read for revision fencing"
                                .to_string(),
                    });
                };
                let spec = AtomicWrite {
                    expected_preimage: expected,
                    verify_owner: &verify_owner,
                    changed: &changed,
                };
                write_document_atomically(&old_path, &target, &serialized, &spec)?;
            }
            _ => {
                if fs::symlink_metadata(&target).is_ok() {
                    return Err(MutationError::Validation(format!(
                        "Cannot write {}: another file already exists at that path and was left unchanged. Move or rename the existing file, then try again.",
                        target.display()
                    ))
                    .into());
                }
                verify_owner()?;
                write_new_file_owned(&target, &serialized, &verify_owner)?;
            }
        }
        document.path = relative_path;
        Ok(document)
    }

    /// Archives a managed document by moving its file unchanged.
    pub fn archive_document(&self, id: &str) -> Result<Option<DocumentChange>, DocumentError> {
        self.move_document(id, "archive")
    }

    /// Restores an archived document to the same relative path under docs.
    pub fn restore_document(&self, id: &str) -> Result<Option<DocumentChange>, DocumentError> {
        self.move_document(id, "restore")
    }

    fn move_document(
        &self,
        id: &str,
        direction: &'static str,
    ) -> Result<Option<DocumentChange>, DocumentError> {
        self.ensure_checkout_current()?;
        let guard = match document_id_key(id) {
            Some(key) => Some(acquire_content_record_lock(
                &self.backlog_path,
                DOCUMENT_LOCK_SCOPE,
                &key,
            )?),
            None => None,
        };
        let record = match self.get_document(id, None)? {
            Some(document) if document.kind == DocumentKind::Managed => document,
            _ => return Ok(None),
        };
        if direction == "archive" && record.archived {
            return Err(DocumentError::Archived { id: record.id });
        }
        if direction != "archive" && !record.archived {
            return Err(DocumentError::NotArchived {
                id: record.id,
                operation: "restore",
            });
        }
        let from_path = self.file_path(&record);
        let listed_as_documenting_by =
            self.list_records_documenting(&[self.content_record_project_path(&record)]);
        let mut moved = record.clone();
        moved.archived = direction == "archive";
        let to_path = self.file_path(&moved);
        if fs::symlink_metadata(&to_path).is_ok() {
            return Err(DocumentError::FileExists {
                id: record.id,
                operation: direction,
                path: self.content_record_project_path(&moved),
            });
        }
        if let Some(parent) = to_path.parent() {
            fs::create_dir_all(parent).map_err(|error| io_error(parent, error))?;
        }
        if let Some(guard) = guard.as_ref() {
            guard.ensure_owned()?;
        }
        match move_to_new_path(&from_path, &to_path) {
            Ok(()) => {}
            Err(MutationError::Validation(_)) => {
                return Err(DocumentError::FileExists {
                    id: record.id,
                    operation: direction,
                    path: self.content_record_project_path(&moved),
                });
            }
            Err(error) => return Err(error.into()),
        }
        Ok(Some(DocumentChange {
            id: record.id,
            listed_as_documenting_by,
        }))
    }

    /// Permanently deletes an archived document file and releases its ID.
    pub fn delete_document(&self, id: &str) -> Result<Option<DocumentChange>, DocumentError> {
        self.ensure_checkout_current()?;
        let guard = match document_id_key(id) {
            Some(key) => Some(acquire_content_record_lock(
                &self.backlog_path,
                DOCUMENT_LOCK_SCOPE,
                &key,
            )?),
            None => None,
        };
        let record = match self.get_document(id, None)? {
            Some(document) if document.kind == DocumentKind::Managed => document,
            _ => return Ok(None),
        };
        if !record.archived {
            return Err(DocumentError::NotArchived {
                id: record.id,
                operation: "delete",
            });
        }
        let archived_path = self.file_path(&record);
        let project_path = self.content_record_project_path(&record);
        let mut active = record.clone();
        active.archived = false;
        let active_project_path = self.content_record_project_path(&active);
        let listed_as_documenting_by =
            self.list_records_documenting(&[project_path.clone(), active_project_path.clone()]);
        let content = match fs::read_to_string(&archived_path) {
            Ok(content) => content,
            Err(_) => {
                return Err(DocumentError::Validation(format!(
                    "The file of document {} was not removed: {project_path} cannot be read as a document.",
                    record.id
                )));
            }
        };
        let stored = match parse_document(&content, None) {
            Ok(document) => document,
            Err(_) => {
                return Err(DocumentError::Validation(format!(
                    "The file of document {} was not removed: {project_path} cannot be read as a document.",
                    record.id
                )));
            }
        };
        if !document_ids_equal(&stored.id, &record.id) {
            return Err(DocumentError::Validation(format!(
                "The file of document {} was not removed: {project_path} is the file of {}.",
                record.id, stored.id
            )));
        }
        if let Some(guard) = guard.as_ref() {
            guard.ensure_owned()?;
        }
        fs::remove_file(&archived_path).map_err(|error| io_error(&archived_path, error))?;
        Ok(Some(DocumentChange {
            id: record.id,
            listed_as_documenting_by,
        }))
    }

    fn generate_next_doc_id(&self) -> Result<String, DocumentError> {
        let mut ids: Vec<String> = Vec::new();
        let mut unreadable = Vec::new();
        let docs = self.read_documents_under(
            &self.docs_dir(),
            &self.archive_docs_dir(),
            false,
            &mut unreadable,
        )?;
        let archived = self.read_documents_under(
            &self.archive_docs_dir(),
            &self.docs_dir(),
            true,
            &mut unreadable,
        )?;
        for document in docs.iter().chain(archived.iter()) {
            ids.push(document.id.clone());
            if let Some(file_name) = document.path.rsplit('/').next() {
                if let Some(id) = extract_doc_id_from_filename(file_name) {
                    ids.push(id);
                }
            }
        }
        for path in &unreadable {
            if let Some(file_name) = path.rsplit('/').next() {
                if let Some(id) = extract_doc_id_from_filename(file_name) {
                    ids.push(id);
                }
            }
        }
        let mut max: u128 = 0;
        for id in &ids {
            let lower = id.to_lowercase();
            let Some(rest) = lower.strip_prefix("doc-") else {
                continue;
            };
            if rest.is_empty() || !rest.chars().all(|ch| ch.is_ascii_digit()) {
                continue;
            }
            if let Ok(value) = rest.parse::<u128>() {
                if value > max {
                    max = value;
                }
            }
        }
        let next = max + 1;
        let formatted = match self.zero_padded_ids {
            Some(width) if width > 0 => format!("{:0width$}", next, width = width as usize),
            _ => next.to_string(),
        };
        Ok(format!("doc-{formatted}"))
    }

    fn list_records_documenting(&self, project_paths: &[String]) -> Vec<String> {
        let mut ids: Vec<String> = Vec::new();
        let directories = vec![
            (self.backlog_path.join("tasks"), false),
            (self.backlog_path.join("archive").join("tasks"), true),
            (self.backlog_path.join("drafts"), false),
        ];
        for (directory, _archived) in directories {
            for path in walk_markdown_files(&directory) {
                let Ok(content) = fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(task) = parse_task(&content, Some(&path)) else {
                    continue;
                };
                if task.documentation.iter().any(|entry| {
                    project_paths
                        .iter()
                        .any(|project_path| documentation_entry_names_file(entry, project_path))
                }) && !ids.contains(&task.id)
                {
                    ids.push(task.id);
                }
            }
        }
        ids
    }

    fn read_documents_under(
        &self,
        directory: &Path,
        other_directory: &Path,
        archived: bool,
        unreadable: &mut Vec<String>,
    ) -> Result<Vec<Document>, DocumentError> {
        let relative_paths = discover_document_files(directory, other_directory, unreadable);
        let mut documents = Vec::new();
        for relative_path in relative_paths {
            if archived
                && relative_path
                    .rsplit('/')
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case("readme.md"))
            {
                continue;
            }
            let absolute = join_relative(directory, &relative_path);
            let content = match fs::read(&absolute) {
                Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
                Err(_) => {
                    unreadable.push(relative_path);
                    continue;
                }
            };
            let parsed = if archived {
                parse_document(&content, None).map(|mut document| {
                    document.path = relative_path.clone();
                    document.archived = true;
                    document
                })
            } else {
                parse_document(&content, Some(&relative_path))
            };
            match parsed {
                Ok(document) => documents.push(document),
                Err(_) => unreadable.push(relative_path),
            }
        }
        documents.sort_by(|left, right| {
            left.title
                .to_lowercase()
                .cmp(&right.title.to_lowercase())
                .then_with(|| left.title.cmp(&right.title))
                .then_with(|| left.path.to_lowercase().cmp(&right.path.to_lowercase()))
                .then_with(|| left.path.cmp(&right.path))
        });
        Ok(documents)
    }
}

fn validate_document_frontmatter(
    guard: Option<&ContentRecordLockGuard>,
    existing: &Document,
    updated: &Document,
    original_source: &str,
) -> Result<(), DocumentError> {
    if let Some(guard) = guard {
        guard.ensure_owned()?;
    }
    let Some(header) = markdown_header(original_source)? else {
        return Ok(());
    };
    let eol = if original_source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let unknown = collect_unknown_frontmatter_with(header.fields, eol, &DOCUMENT_OWNED_KEYS);
    validate_owned_yaml_fields_with(&existing.id, header.fields, &DOCUMENT_OWNED_KEYS)?;
    validate_merged_owned_fields_with(
        &existing.id,
        header.fields,
        &unknown,
        &DOCUMENT_OWNED_KEYS,
        &DOCUMENT_ALWAYS_SERIALIZED,
    )?;
    let mut changed_keys = Vec::new();
    if existing.title != updated.title {
        changed_keys.push("title".to_string());
    }
    if existing.doc_type != updated.doc_type {
        changed_keys.push("type".to_string());
    }
    if existing.tags != updated.tags {
        changed_keys.push("tags".to_string());
    }
    if existing.updated_date != updated.updated_date {
        changed_keys.push("updated_date".to_string());
    }
    if existing.created_date != updated.created_date {
        changed_keys.push("created_date".to_string());
    }
    if existing.id != updated.id {
        changed_keys.push("id".to_string());
    }
    validate_preserved_yaml_with(&existing.id, &unknown, &changed_keys, &DOCUMENT_OWNED_KEYS)?;
    if let Some(key) = preserved_merge_conflict_with(&unknown, &changed_keys, &DOCUMENT_OWNED_KEYS)
    {
        return Err(DocumentError::Validation(format!(
            "Cannot save {}: a preserved YAML reference prevents applying the requested change to \"{key}\". Edit the reference or its anchor in the file, then try again.",
            existing.id
        )));
    }
    Ok(())
}

/// Serializes a managed document header and body.
fn serialize_document(document: &Document, unknown: &str) -> String {
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("id: {}\n", yaml_scalar(&document.id)));
    out.push_str(&format!("title: {}\n", yaml_scalar(&document.title)));
    out.push_str(&format!("type: {}\n", yaml_scalar(&document.doc_type)));
    out.push_str(&format!(
        "created_date: {}\n",
        yaml_scalar(&document.created_date)
    ));
    if let Some(updated) = document
        .updated_date
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        out.push_str(&format!("updated_date: {}\n", yaml_scalar(updated)));
    }
    if !document.tags.is_empty() {
        out.push_str(&yaml_list("tags", &document.tags, "\n"));
    }
    out.push_str(unknown);
    out.push_str("---\n");
    out.push_str(&document.raw_content);
    if document.raw_content.is_empty() || !document.raw_content.ends_with('\n') {
        out.push('\n');
    }
    out
}

fn update_markdown_file(
    source: &str,
    current_title: &str,
    title: Option<&str>,
    content: Option<&str>,
) -> Result<String, DocumentError> {
    let header = markdown_header(source)?;
    let bom = if source.starts_with('\u{feff}') {
        "\u{feff}"
    } else {
        ""
    };
    let body = match content {
        Some(value) => value.to_string(),
        None => match &header {
            Some(header) => header.body.to_string(),
            None => source[bom.len()..].to_string(),
        },
    };
    let newline = if source.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut prefix = match &header {
        None => {
            let effective_title = title.unwrap_or(current_title);
            let header_line = format!(
                "---{newline}title: {}{newline}---{newline}",
                yaml_scalar(effective_title)
            );
            format!("{bom}{header_line}")
        }
        Some(header) if title.is_some() => {
            let updated = update_title_header(header.header, title.unwrap_or_default(), newline)?;
            format!("{bom}{updated}")
        }
        Some(header) => format!("{bom}{}", header.header),
    };
    if !body.is_empty() && !prefix.ends_with('\n') {
        prefix.push_str(newline);
    }
    Ok(format!("{prefix}{body}"))
}

fn update_title_header(header: &str, title: &str, newline: &str) -> Result<String, DocumentError> {
    let fields_start = header
        .find('\n')
        .map(|index| index + 1)
        .unwrap_or(header.len());
    let fields = header_fields(header);
    let parsed = parse_frontmatter(fields)?;
    if parsed.title.as_deref() == Some(title) {
        return Ok(header.to_string());
    }
    let quoted = serde_json::to_string(title).unwrap_or_else(|_| format!("\"{title}\""));
    if let Some((line_start, line_end, value_start, value_end, indent)) =
        find_title_field_span(header, fields_start)
    {
        let mut out = String::new();
        out.push_str(&header[..line_start + value_start]);
        out.push_str(&quoted);
        out.push_str(&header[line_start + value_end..]);
        let _ = (line_end, indent);
        return Ok(out);
    }
    let closing_line_start = closing_delimiter_line_start(header).unwrap_or(header.len());
    let indent = root_indent(fields);
    let mut out = String::new();
    out.push_str(&header[..closing_line_start]);
    if !out.ends_with('\n') {
        out.push_str(newline);
    }
    out.push_str(&indent);
    out.push_str("title: ");
    out.push_str(&quoted);
    out.push_str(newline);
    out.push_str(&header[closing_line_start..]);
    Ok(out)
}

fn find_title_field_span(
    header: &str,
    fields_start: usize,
) -> Option<(usize, usize, usize, usize, String)> {
    let mut cursor = fields_start;
    while cursor < header.len() {
        let line_end_rel = header[cursor..].find('\n').unwrap_or(header.len() - cursor);
        let line_end = cursor + line_end_rel;
        let line = &header[cursor..line_end];
        let raw = line.trim_end_matches('\r');
        let indent_len = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        let trimmed = &raw[indent_len..];
        if trimmed.starts_with("title:") {
            let after_colon = &raw[indent_len + "title:".len()..];
            let value_rel = after_colon.len() - after_colon.trim_start().len();
            let value_start = cursor + indent_len + "title:".len() + value_rel;
            let rest = &raw[value_start - cursor..];
            let value_len = scalar_token_len(rest);
            let value_end = value_start + value_len;
            return Some((
                cursor,
                line_end,
                value_start - cursor,
                value_end - cursor,
                raw[..indent_len].to_string(),
            ));
        }
        if line_end == header.len() {
            break;
        }
        cursor = line_end + 1;
    }
    None
}

fn scalar_token_len(text: &str) -> usize {
    let bytes = text.as_bytes();
    if bytes.is_empty() {
        return 0;
    }
    if bytes[0] == b'"' || bytes[0] == b'\'' {
        let quote = bytes[0];
        let mut index = 1;
        while index < bytes.len() {
            if bytes[index] == quote {
                if quote == b'\'' && index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                    index += 2;
                    continue;
                }
                if quote == b'"' && index > 0 && bytes[index - 1] == b'\\' {
                    index += 1;
                    continue;
                }
                let mut end = index + 1;
                while end < bytes.len() && (bytes[end] == b' ' || bytes[end] == b'\t') {
                    end += 1;
                }
                return end.min(text.len());
            }
            index += 1;
        }
    }
    let mut index = 0;
    let mut quote: Option<u8> = None;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(b'"') => {
                if byte == b'\\' {
                    index += 2;
                    continue;
                }
                if byte == b'"' {
                    quote = None;
                }
            }
            Some(b'\'') => {
                if byte == b'\'' {
                    quote = None;
                }
            }
            _ => {
                if byte == b'"' || byte == b'\'' {
                    quote = Some(byte);
                } else if byte == b'#'
                    && index > 0
                    && (bytes[index - 1] == b' ' || bytes[index - 1] == b'\t')
                {
                    break;
                } else if byte == b'\r' || byte == b'\n' {
                    break;
                }
            }
        }
        index += 1;
    }
    text[..index.min(text.len())].trim_end().len()
}

fn closing_delimiter_line_start(header: &str) -> Option<usize> {
    let trimmed_end = header.trim_end_matches(['\n', '\r']);
    trimmed_end.rfind('\n').map(|index| index + 1)
}

fn root_indent(fields: &str) -> String {
    let mut base: Option<usize> = None;
    for line in fields.split('\n') {
        let raw = line.trim_end_matches('\r');
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        base = Some(match base {
            Some(current) => current.min(indent),
            None => indent,
        });
    }
    let width = base.unwrap_or(0);
    fields
        .split('\n')
        .find_map(|line| {
            let raw = line.trim_end_matches('\r');
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                None
            } else {
                let indent = raw.len() - raw.trim_start_matches([' ', '\t']).len();
                if indent == width {
                    Some(raw[..width].to_string())
                } else {
                    None
                }
            }
        })
        .unwrap_or_default()
}

/// Normalizes a docs-relative subdirectory, rejecting absolute and traversal paths.
pub fn normalize_document_sub_path(path: Option<&str>) -> Result<String, DocumentError> {
    let trimmed = path.unwrap_or("").trim();
    if trimmed.is_empty() || trimmed == "." {
        return Ok(String::new());
    }
    let bytes = trimmed.as_bytes();
    let absolute = trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'/' || bytes[2] == b'\\'));
    if absolute {
        return Err(DocumentError::Validation(
            "Document path must be relative to the docs directory.".to_string(),
        ));
    }
    let replaced = trimmed.replace('\\', "/");
    let mut segments = Vec::new();
    for segment in replaced.split('/') {
        let segment = segment.trim();
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(DocumentError::Validation(
                "Document path cannot include traversal segments.".to_string(),
            ));
        }
        segments.push(segment);
    }
    Ok(segments.join("/"))
}

/// Normalizes a non-empty docs-relative file path.
pub fn normalize_document_relative_path(path: &str) -> Result<String, DocumentError> {
    let normalized = normalize_document_sub_path(Some(path))?;
    if normalized.is_empty() {
        return Err(DocumentError::Validation(
            "Document path cannot be empty.".to_string(),
        ));
    }
    Ok(normalized)
}

/// Subdirectory part of a docs-relative document path.
pub fn get_document_sub_path_from_relative_path(path: &str) -> Result<String, DocumentError> {
    if path.is_empty() {
        return Ok(String::new());
    }
    let directory = path
        .rsplit_once('/')
        .map(|(directory, _)| directory.to_string())
        .unwrap_or_default();
    normalize_document_sub_path(Some(&directory))
}

/// Whether a selector is an exact Markdown file path.
#[must_use]
pub fn is_document_file_selector(selector: &str) -> bool {
    let lower = selector.to_lowercase();
    lower.ends_with(".md")
        && !selector.contains('\0')
        && selector
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Canonical lookup key for a document ID, or None when it has no body.
#[must_use]
pub fn document_id_key(id: &str) -> Option<String> {
    let body = entity_id_body(id);
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    if body.chars().all(|ch| ch.is_ascii_digit()) {
        let trimmed = body.trim_start_matches('0');
        let numeric = if trimmed.is_empty() { "0" } else { trimmed };
        return Some(format!("doc-{numeric}"));
    }
    Some(format!("doc-{}", body.to_lowercase()))
}

/// Adds the lowercase doc prefix if the value does not already carry it.
#[must_use]
pub fn normalize_document_id(id: &str) -> String {
    format!("doc-{}", entity_id_body(id))
}

/// Compares two document IDs by canonical identity.
#[must_use]
pub fn document_ids_equal(left: &str, right: &str) -> bool {
    match (document_id_key(left), document_id_key(right)) {
        (Some(left_key), Some(right_key)) => left_key == right_key,
        _ => false,
    }
}

/// Selector printed by document list: ./path for files, id for managed records.
#[must_use]
pub fn document_selector(document: &Document) -> String {
    if document.kind == DocumentKind::File {
        format!("./{}", document.path)
    } else {
        document.id.clone()
    }
}

fn entity_id_body(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed
        .get(..4)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("doc-"))
    {
        trimmed[4..].to_string()
    } else {
        trimmed.to_string()
    }
}

fn normalize_document_type(value: Option<&str>) -> Result<Option<&str>, DocumentError> {
    let Some(value) = value else {
        return Ok(None);
    };
    if DOCUMENT_TYPE_VALUES.contains(&value) {
        Ok(Some(value))
    } else {
        Err(DocumentError::Validation(format!(
            "Document type must be one of: {}.",
            DOCUMENT_TYPE_VALUES.join(", ")
        )))
    }
}

fn normalize_string_list(values: Option<&[String]>) -> Option<Vec<String>> {
    let values = values?;
    let mut out: Vec<String> = Vec::new();
    for value in values {
        let trimmed = value.trim().to_string();
        if !trimmed.is_empty() && !out.contains(&trimmed) {
            out.push(trimmed);
        }
    }
    if out.is_empty() {
        None
    } else {
        Some(out)
    }
}

fn require_record_filename(name: &str, record_kind: &str) -> Result<(), DocumentError> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(DocumentError::Validation(format!(
            "{record_kind} path must be one file name in its folder: {name}"
        )));
    }
    Ok(())
}

fn join_relative(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for segment in relative.split('/') {
        if !segment.is_empty() {
            path.push(segment);
        }
    }
    path
}

fn normalize_stored_timestamp(value: &str) -> String {
    if !value.contains(':') {
        return value.to_string();
    }
    value.trim().to_string()
}

fn extract_doc_id_from_filename(filename: &str) -> Option<String> {
    let lower = filename.to_lowercase();
    let rest = lower.strip_prefix("doc-")?;
    let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        Some(format!("doc-{digits}"))
    }
}

struct HeaderSpan<'a> {
    header: &'a str,
    fields: &'a str,
    body: &'a str,
}

fn markdown_header(source: &str) -> Result<Option<HeaderSpan<'_>>, DocumentError> {
    let bom = if source.starts_with('\u{feff}') {
        "\u{feff}"
    } else {
        ""
    };
    let rest = &source[bom.len()..];
    let Some(first_line_end) = rest.find('\n') else {
        return Ok(None);
    };
    let first_line = rest[..first_line_end].trim_end_matches('\r');
    let Some(after_dashes) = first_line.strip_prefix("---") else {
        return Ok(None);
    };
    if after_dashes.starts_with('-') {
        return Ok(None);
    }
    let label = after_dashes.trim();
    let labeled = if label.is_empty() {
        false
    } else if label.eq_ignore_ascii_case("yaml") || label.eq_ignore_ascii_case("yml") {
        true
    } else {
        return Err(DocumentError::Validation(
            "Markdown frontmatter must use YAML. Use a plain --- opening line and YAML fields."
                .to_string(),
        ));
    };
    let opening_end = first_line_end + 1;
    let mut cursor = opening_end;
    while cursor <= rest.len() {
        let next_end = rest[cursor..].find('\n').map(|index| cursor + index);
        let line_end = next_end.unwrap_or(rest.len());
        let line = rest[cursor..line_end].trim_end_matches('\r');
        let candidate = line.trim_end_matches([' ', '\t']);
        let is_closing = candidate.strip_prefix("---").is_some_and(|tail| {
            tail.is_empty() || (tail.starts_with([' ', '\t']) && tail.trim_start().starts_with('#'))
        });
        if is_closing {
            let body_start = next_end.map(|index| index + 1).unwrap_or(rest.len());
            let fields = &rest[opening_end..cursor];
            if !labeled && !fields_root_is_mapping(fields) {
                return Ok(None);
            }
            return Ok(Some(HeaderSpan {
                header: &rest[..body_start],
                fields,
                body: &rest[body_start..],
            }));
        }
        match next_end {
            Some(index) => cursor = index + 1,
            None => break,
        }
    }
    Ok(None)
}

fn header_fields(header: &str) -> &str {
    let Some(open_end) = header.find('\n').map(|index| index + 1) else {
        return "";
    };
    let trimmed_end = header.trim_end_matches(['\n', '\r']);
    let Some(close_start) = trimmed_end.rfind('\n').map(|index| index + 1) else {
        return "";
    };
    if close_start <= open_end {
        return "";
    }
    &header[open_end..close_start]
}

fn fields_root_is_mapping(fields: &str) -> bool {
    if fields.trim().is_empty() {
        return true;
    }
    let mut meaningful: Vec<(&str, usize)> = Vec::new();
    for line in fields.split('\n') {
        let raw = line.trim_end_matches('\r');
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        meaningful.push((trimmed, indent));
    }
    if meaningful.is_empty() {
        return true;
    }
    if meaningful[0].0.starts_with('{') {
        return true;
    }
    let base = meaningful
        .iter()
        .map(|(_, indent)| *indent)
        .min()
        .unwrap_or(0);
    for (trimmed, indent) in meaningful {
        if indent != base {
            continue;
        }
        if trimmed.starts_with('?') || trimmed.starts_with(':') {
            continue;
        }
        let Some(_) = mapping_key_end(trimmed) else {
            return false;
        };
    }
    true
}

fn mapping_key_end(line: &str) -> Option<usize> {
    let bytes = line.as_bytes();
    let mut index = 0;
    let mut quote: Option<u8> = None;
    let mut depth = 0i32;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(b'"') => {
                if byte == b'\\' {
                    index += 2;
                    continue;
                }
                if byte == b'"' {
                    quote = None;
                }
            }
            Some(b'\'') => {
                if byte == b'\'' {
                    if index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                        index += 2;
                        continue;
                    }
                    quote = None;
                }
            }
            _ => match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'[' | b'{' => depth += 1,
                b']' | b'}' => depth -= 1,
                b':' if depth == 0 => {
                    let next = bytes.get(index + 1).copied();
                    if next.is_none() || matches!(next, Some(b' ' | b'\t' | b'\r' | b'\n')) {
                        return Some(index);
                    }
                }
                _ => {}
            },
        }
        index += 1;
    }
    None
}

#[derive(Default)]
struct ParsedFrontmatter {
    has_id: bool,
    id: String,
    title: Option<String>,
    doc_type: Option<String>,
    created_date: Option<String>,
    updated_date: Option<String>,
    tags: Option<Vec<String>>,
}

fn parse_frontmatter(fields: &str) -> Result<ParsedFrontmatter, DocumentError> {
    let mut parsed = ParsedFrontmatter::default();
    let meaningful: Vec<&str> = fields
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .filter(|line| {
            let trimmed = line.trim();
            !trimmed.is_empty() && !trimmed.starts_with('#')
        })
        .collect();
    if meaningful.is_empty() {
        return Ok(parsed);
    }
    if meaningful[0].trim().starts_with('{') {
        parse_flow_root(fields.trim(), &mut parsed)?;
        return Ok(parsed);
    }
    let base = meaningful
        .iter()
        .map(|line| line.len() - line.trim_start_matches([' ', '\t']).len())
        .min()
        .unwrap_or(0);
    let lines: Vec<&str> = fields.split('\n').collect();
    let mut index = 0usize;
    while index < lines.len() {
        let raw = lines[index].trim_end_matches('\r');
        let trimmed = raw.trim();
        let indent = raw.len() - raw.trim_start_matches([' ', '\t']).len();
        if trimmed.is_empty() || trimmed.starts_with('#') || indent != base {
            index += 1;
            continue;
        }
        let Some(colon) = mapping_key_end(trimmed) else {
            index += 1;
            continue;
        };
        let raw_key = trimmed[..colon].trim();
        let key = decode_yaml_key(raw_key);
        let remainder = &trimmed[colon + 1..];
        let mut continuation: Vec<&str> = Vec::new();
        let mut next = index + 1;
        while next < lines.len() {
            let candidate = lines[next].trim_end_matches('\r');
            let candidate_trimmed = candidate.trim();
            let candidate_indent =
                candidate.len() - candidate.trim_start_matches([' ', '\t']).len();
            if candidate_trimmed.is_empty() {
                continuation.push(candidate);
                next += 1;
                continue;
            }
            if candidate_indent > base {
                continuation.push(candidate);
                next += 1;
                continue;
            }
            break;
        }
        match key.as_str() {
            "id" => {
                parsed.has_id = true;
                parsed.id = decode_scalar_value(remainder)?.unwrap_or_default();
            }
            "title" => {
                let value = decode_scalar_value(remainder)?;
                parsed.title = value.filter(|value| !value.is_empty());
            }
            "type" => {
                parsed.doc_type = decode_scalar_value(remainder)?;
            }
            "created_date" => {
                parsed.created_date = decode_scalar_value(remainder)?;
            }
            "updated_date" => {
                parsed.updated_date =
                    decode_scalar_value(remainder)?.filter(|value| !value.is_empty());
            }
            "tags" => {
                parsed.tags = parse_tags_value(remainder, &continuation)?;
            }
            _ => {}
        }
        index = next;
    }
    Ok(parsed)
}

fn parse_flow_root(fields: &str, parsed: &mut ParsedFrontmatter) -> Result<(), DocumentError> {
    let trimmed = fields.trim();
    let body = trimmed
        .strip_prefix('{')
        .and_then(|value| value.strip_suffix('}'))
        .unwrap_or("");
    for pair in split_flow_items(body) {
        let Some(colon) = mapping_key_end(pair.trim()) else {
            continue;
        };
        let trimmed_pair = pair.trim();
        let key = decode_yaml_key(trimmed_pair[..colon].trim());
        let remainder = &trimmed_pair[colon + 1..];
        match key.as_str() {
            "id" => {
                parsed.has_id = true;
                parsed.id = decode_scalar_value(remainder)?.unwrap_or_default();
            }
            "title" => {
                parsed.title = decode_scalar_value(remainder)?.filter(|value| !value.is_empty())
            }
            "type" => parsed.doc_type = decode_scalar_value(remainder)?,
            "created_date" => parsed.created_date = decode_scalar_value(remainder)?,
            "updated_date" => {
                parsed.updated_date =
                    decode_scalar_value(remainder)?.filter(|value| !value.is_empty())
            }
            "tags" => parsed.tags = parse_tags_value(remainder, &[])?,
            _ => {}
        }
    }
    Ok(())
}

fn split_flow_items(body: &str) -> Vec<&str> {
    let mut items = Vec::new();
    let bytes = body.as_bytes();
    let mut start = 0usize;
    let mut index = 0usize;
    let mut quote: Option<u8> = None;
    let mut depth = 0i32;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(b'"') => {
                if byte == b'\\' {
                    index += 2;
                    continue;
                }
                if byte == b'"' {
                    quote = None;
                }
            }
            Some(b'\'') => {
                if byte == b'\'' {
                    if index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                        index += 2;
                        continue;
                    }
                    quote = None;
                }
            }
            _ => match byte {
                b'"' | b'\'' => quote = Some(byte),
                b'[' | b'{' => depth += 1,
                b']' | b'}' => depth -= 1,
                b',' if depth == 0 => {
                    items.push(&body[start..index]);
                    start = index + 1;
                }
                _ => {}
            },
        }
        index += 1;
    }
    if start <= body.len() {
        items.push(&body[start..]);
    }
    items
}

fn parse_tags_value(
    remainder: &str,
    continuation: &[&str],
) -> Result<Option<Vec<String>>, DocumentError> {
    let trimmed = strip_yaml_comment(remainder).trim().to_string();
    if trimmed.is_empty() {
        let mut tags = Vec::new();
        for line in continuation {
            let candidate = line.trim();
            if candidate.is_empty() || candidate.starts_with('#') {
                continue;
            }
            if let Some(rest) = candidate.strip_prefix('-') {
                let value = decode_yaml_scalar(rest.trim());
                if !value.is_empty() {
                    tags.push(value);
                }
            }
        }
        return Ok(if tags.is_empty() { None } else { Some(tags) });
    }
    if trimmed == "[]" {
        return Ok(None);
    }
    if let Some(inner) = trimmed
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
    {
        let mut tags = Vec::new();
        for item in split_flow_items(inner) {
            let value = decode_yaml_scalar(item.trim());
            if !value.is_empty() {
                tags.push(value);
            }
        }
        return Ok(if tags.is_empty() { None } else { Some(tags) });
    }
    let value = decode_yaml_scalar(&trimmed);
    Ok(if value.is_empty() {
        None
    } else {
        Some(vec![value])
    })
}

fn decode_scalar_value(remainder: &str) -> Result<Option<String>, DocumentError> {
    let trimmed = remainder.trim_start();
    if trimmed.starts_with('|') || trimmed.starts_with('>') {
        return Ok(Some(String::new()));
    }
    let stripped = strip_yaml_comment(trimmed).trim();
    if stripped.is_empty() {
        return Ok(None);
    }
    Ok(Some(decode_yaml_scalar(stripped)))
}

fn strip_yaml_comment(text: &str) -> &str {
    let bytes = text.as_bytes();
    let mut index = 0usize;
    let mut quote: Option<u8> = None;
    while index < bytes.len() {
        let byte = bytes[index];
        match quote {
            Some(b'"') => {
                if byte == b'\\' {
                    index += 2;
                    continue;
                }
                if byte == b'"' {
                    quote = None;
                }
            }
            Some(b'\'') => {
                if byte == b'\'' {
                    if index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                        index += 2;
                        continue;
                    }
                    quote = None;
                }
            }
            _ => {
                if byte == b'"' || byte == b'\'' {
                    quote = Some(byte);
                } else if byte == b'#' && (index == 0 || matches!(bytes[index - 1], b' ' | b'\t')) {
                    return text[..index].trim_end();
                }
            }
        }
        index += 1;
    }
    text
}

fn decode_yaml_key(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() >= 2 && trimmed.starts_with('\'') && trimmed.ends_with('\'') {
        return trimmed[1..trimmed.len() - 1].replace("''", "'");
    }
    if trimmed.len() >= 2 && trimmed.starts_with('"') && trimmed.ends_with('"') {
        if let Ok(value) = serde_json::from_str::<String>(trimmed) {
            return value;
        }
    }
    trimmed.to_string()
}

fn decode_yaml_scalar(raw: &str) -> String {
    let mut trimmed = raw.trim().to_string();
    loop {
        if trimmed.starts_with('&') || trimmed.starts_with('!') {
            if let Some(space) = trimmed.find(' ') {
                trimmed = trimmed[space + 1..].trim_start().to_string();
                continue;
            }
        }
        break;
    }
    if trimmed.starts_with('\'') {
        let inner = &trimmed[1..];
        if let Some(end) = find_single_quote_end(inner) {
            return inner[..end].replace("''", "'");
        }
        return inner.trim_end_matches('\'').replace("''", "'");
    }
    if trimmed.starts_with('"') {
        let inner = &trimmed[1..];
        if let Some(end) = find_double_quote_end(inner) {
            let token = &trimmed[..end + 2];
            if let Ok(value) = serde_json::from_str::<String>(token) {
                return value;
            }
            return inner[..end].to_string();
        }
        return inner.trim_end_matches('"').to_string();
    }
    trimmed.trim_end().to_string()
}

fn find_single_quote_end(inner: &str) -> Option<usize> {
    let bytes = inner.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\'' {
            if index + 1 < bytes.len() && bytes[index + 1] == b'\'' {
                index += 2;
                continue;
            }
            return Some(index);
        }
        index += 1;
    }
    None
}

fn find_double_quote_end(inner: &str) -> Option<usize> {
    let bytes = inner.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\\' {
            index += 2;
            continue;
        }
        if bytes[index] == b'"' {
            return Some(index);
        }
        index += 1;
    }
    None
}

fn parse_document(source: &str, path: Option<&str>) -> Result<Document, DocumentError> {
    let header = markdown_header(source)?;
    if let Some(header) = header.as_ref() {
        let frontmatter = parse_frontmatter(header.fields)?;
        if path.is_some() && !frontmatter.has_id {
            let title = frontmatter
                .title
                .clone()
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| read_markdown_file_title(header.body, path.unwrap()));
            return Ok(Document {
                kind: DocumentKind::File,
                id: String::new(),
                path: path.unwrap().to_string(),
                title,
                doc_type: "other".to_string(),
                created_date: String::new(),
                updated_date: None,
                tags: Vec::new(),
                raw_content: header.body.to_string(),
                archived: false,
            });
        }
        return Ok(Document {
            kind: DocumentKind::Managed,
            id: frontmatter.id,
            path: path.unwrap_or("").to_string(),
            title: frontmatter.title.unwrap_or_default(),
            doc_type: frontmatter.doc_type.unwrap_or_else(|| "other".to_string()),
            created_date: normalize_date(frontmatter.created_date.as_deref()),
            updated_date: frontmatter
                .updated_date
                .map(|value| normalize_date(Some(&value)))
                .filter(|value| !value.is_empty()),
            tags: frontmatter.tags.unwrap_or_default(),
            raw_content: header.body.trim().to_string(),
            archived: false,
        });
    }
    if let Some(path) = path {
        let body = source.strip_prefix('\u{feff}').unwrap_or(source);
        let title = read_markdown_file_title(body, path);
        return Ok(Document {
            kind: DocumentKind::File,
            id: String::new(),
            path: path.to_string(),
            title,
            doc_type: "other".to_string(),
            created_date: String::new(),
            updated_date: None,
            tags: Vec::new(),
            raw_content: body.to_string(),
            archived: false,
        });
    }
    Ok(Document {
        kind: DocumentKind::Managed,
        id: String::new(),
        path: String::new(),
        title: String::new(),
        doc_type: "other".to_string(),
        created_date: String::new(),
        updated_date: None,
        tags: Vec::new(),
        raw_content: source.trim().to_string(),
        archived: false,
    })
}

fn normalize_date(value: Option<&str>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    let trimmed = value.trim().trim_matches(['\'', '"']);
    if trimmed.is_empty() {
        return String::new();
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[5..7].iter().all(u8::is_ascii_digit)
        && bytes[8..10].iter().all(u8::is_ascii_digit)
    {
        return trimmed.to_string();
    }
    for (pattern, separator) in [(8usize, b'-'), (8, b'/'), (8, b'.')] {
        let _ = pattern;
        if bytes.len() == 8
            && bytes[2] == separator
            && bytes[5] == separator
            && bytes[0..2].iter().all(u8::is_ascii_digit)
            && bytes[3..5].iter().all(u8::is_ascii_digit)
            && bytes[6..8].iter().all(u8::is_ascii_digit)
        {
            let day = &trimmed[0..2];
            let month = &trimmed[3..5];
            let year = &trimmed[6..8];
            return format!("20{year}-{month}-{day}");
        }
    }
    trimmed.to_string()
}

fn read_markdown_file_title(body: &str, path: &str) -> String {
    if let Some(heading) = first_h1(body) {
        if !heading.is_empty() {
            return heading;
        }
    }
    let file_name = path.rsplit('/').next().unwrap_or(path);
    let stem =
        if file_name.len() >= 3 && file_name[file_name.len() - 3..].eq_ignore_ascii_case(".md") {
            &file_name[..file_name.len() - 3]
        } else {
            file_name
        };
    if !stem.is_empty() {
        stem.to_string()
    } else {
        file_name.to_string()
    }
}

fn first_h1(body: &str) -> Option<String> {
    let mut fenced = false;
    let mut fence_marker = String::new();
    for line in body.lines() {
        let trimmed_start = line.trim_start();
        if trimmed_start.starts_with("```") || trimmed_start.starts_with("~~~") {
            let marker = if trimmed_start.starts_with("```") {
                "```"
            } else {
                "~~~"
            };
            if !fenced {
                fenced = true;
                fence_marker = marker.to_string();
            } else if marker == fence_marker.as_str() {
                fenced = false;
            }
            continue;
        }
        if fenced {
            continue;
        }
        let indent = line.len() - line.trim_start_matches(' ').len();
        if indent > 3 {
            continue;
        }
        let rest = &line[indent..];
        let hashes = rest.chars().take_while(|ch| *ch == '#').count();
        if hashes != 1 {
            continue;
        }
        let after = &rest[1..];
        if !(after.is_empty() || after.starts_with(' ') || after.starts_with('\t')) {
            continue;
        }
        let mut text = after.trim().to_string();
        if text.ends_with('#') {
            let without = text.trim_end_matches('#');
            if without.is_empty() || without.ends_with(' ') || without.ends_with('\t') {
                text = without.trim_end().to_string();
            }
        }
        return Some(text);
    }
    None
}

fn discover_document_files(
    directory: &Path,
    other_directory: &Path,
    unreadable: &mut Vec<String>,
) -> Vec<String> {
    let real_directory = fs::canonicalize(directory).ok();
    let other_real = fs::canonicalize(other_directory).ok();
    let foreign = match (&real_directory, &other_real) {
        (Some(real), Some(other)) if !is_within_directory(other, real) => Some(other.clone()),
        _ => None,
    };
    let mut files = Vec::new();
    let mut folders_read = std::collections::BTreeSet::new();
    let mut queue = VecDeque::new();
    queue.push_back(String::new());
    while let Some(relative_folder) = queue.pop_front() {
        let folder = if relative_folder.is_empty() {
            directory.to_path_buf()
        } else {
            join_relative(directory, &relative_folder)
        };
        let real_folder = match fs::canonicalize(&folder) {
            Ok(path) => path,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    unreadable.push(relative_folder);
                }
                continue;
            }
        };
        if folders_read.contains(&real_folder) {
            continue;
        }
        if foreign
            .as_ref()
            .is_some_and(|other| is_within_directory(other, &real_folder))
        {
            continue;
        }
        folders_read.insert(real_folder);
        let entries = match fs::read_dir(&folder) {
            Ok(entries) => entries,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    unreadable.push(relative_folder);
                }
                continue;
            }
        };
        let mut names: Vec<(String, PathBuf)> = entries
            .filter_map(|entry| entry.ok())
            .map(|entry| {
                (
                    entry.file_name().to_string_lossy().into_owned(),
                    entry.path(),
                )
            })
            .collect();
        names.sort_by(|left, right| left.0.cmp(&right.0));
        for (name, path) in names {
            let relative_path = if relative_folder.is_empty() {
                name.clone()
            } else {
                format!("{relative_folder}/{name}")
            };
            let link_meta = fs::symlink_metadata(&path);
            let is_symlink = link_meta
                .as_ref()
                .map(|meta| meta.file_type().is_symlink())
                .unwrap_or(false);
            let link_target = if is_symlink {
                fs::canonicalize(&path).ok()
            } else {
                None
            };
            if let (Some(target), Some(foreign_dir)) = (link_target.as_ref(), foreign.as_ref()) {
                if is_within_directory(foreign_dir, target) {
                    continue;
                }
            }
            let followed = if is_symlink {
                fs::metadata(&path).ok()
            } else {
                link_meta.as_ref().ok().map(|meta| meta.clone())
            };
            let Some(metadata) = followed else {
                continue;
            };
            if metadata.is_file() {
                if is_document_file_selector(&name) {
                    files.push(relative_path);
                }
            } else if metadata.is_dir() {
                let leads_inside = is_symlink
                    && real_directory.as_ref().is_some_and(|real| {
                        is_within_directory(real, link_target.as_ref().unwrap_or(&path))
                    });
                if !leads_inside {
                    queue.push_back(relative_path);
                }
            }
        }
    }
    files
}

fn is_within_directory(directory: &Path, path: &Path) -> bool {
    path == directory || path.starts_with(directory)
}

fn walk_markdown_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = fs::read_dir(directory) else {
        return files;
    };
    let mut entries: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            files.extend(walk_markdown_files(&path));
        } else if path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.to_lowercase().ends_with(".md"))
        {
            files.push(path);
        }
    }
    files
}

fn documentation_entry_names_file(entry: &str, project_path: &str) -> bool {
    let trimmed = entry.trim();
    let path = trimmed.strip_prefix("./").unwrap_or(trimmed);
    path == project_path
        || path
            .strip_prefix(project_path)
            .is_some_and(|rest| rest.starts_with('#'))
}
