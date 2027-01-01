//! Create, update, archive, restore and delete orchestration.

use std::fs;

use super::io_error;
use super::locator::{
    document_id_key, document_ids_equal, documentation_entry_names_file,
    extract_doc_id_from_filename, get_document_sub_path_from_relative_path,
    is_document_file_selector, join_relative, normalize_document_id, normalize_document_sub_path,
    normalize_stored_timestamp, require_record_filename, walk_markdown_files,
};
use super::parse::{
    markdown_header, normalize_document_type, normalize_string_list, parse_document,
};
use super::render::{serialize_document, update_markdown_file, validate_document_frontmatter};
use super::{
    Document, DocumentChange, DocumentCreateInput, DocumentError, DocumentKind,
    DocumentSelectorKind, DocumentStore, DocumentUpdateInput, DOCUMENT_LOCK_SCOPE,
    DOCUMENT_OWNED_KEYS,
};
use crate::locks::{
    acquire_content_record_lock, acquire_create_lock_at, sha256_hex, utc_now_timestamp,
    ContentRecordLockGuard,
};
use crate::mutate::{
    collect_unknown_frontmatter_with, move_to_new_path, sanitize_filename,
    write_document_atomically, write_new_file_owned, AtomicWrite, MutationError,
};
use crate::task::parse_task;

impl DocumentStore {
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
        let saved = self.write_managed_document(document, sub_path, None, None, false)?;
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
            let current_revision = sha256_hex(original.as_bytes());
            if let Some(expected) = input.expected_revision.as_deref() {
                if current_revision != expected {
                    return Err(DocumentError::Conflict {
                        id: existing.path.clone(),
                        expected_revision: expected.to_string(),
                        current_revision,
                    });
                }
            }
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
                let expected_preimage = current_revision;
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
        if let Some(expected) = input.expected_revision.as_deref() {
            match original_source.as_deref() {
                Some(source) => {
                    let current_revision = sha256_hex(source.as_bytes());
                    if current_revision != expected {
                        return Err(DocumentError::Conflict {
                            id: existing.id.clone(),
                            expected_revision: expected.to_string(),
                            current_revision,
                        });
                    }
                }
                // Fenced update but the stored bytes vanished or cannot be
                // read as text in this window: fail closed as a conflict
                // instead of skipping the fence and recreating the file.
                // The current revision is unknown (no bytes were read).
                None => {
                    return Err(DocumentError::Conflict {
                        id: existing.id.clone(),
                        expected_revision: expected.to_string(),
                        current_revision: String::new(),
                    });
                }
            }
        }
        if let Some(source) = original_source.as_deref() {
            validate_document_frontmatter(guard, existing, &updated, source)?;
        }
        let keep_existing_path = updated.title == existing.title
            && sub_path == get_document_sub_path_from_relative_path(&existing.path)?;
        let saved = self.write_managed_document(
            updated,
            sub_path,
            original_source.as_deref(),
            guard,
            keep_existing_path,
        )?;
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
        keep_existing_path: bool,
    ) -> Result<Document, DocumentError> {
        let canonical_id = normalize_document_id(&document.id);
        // A Backlog.md 2.x document file may omit the ID prefix. When the
        // title and folder are unchanged, keep the existing relative path
        // so the edit rewrites bytes in place instead of renaming the file.
        let relative_path = if keep_existing_path && !document.path.is_empty() {
            let existing_path = document.path.clone();
            let existing_name = existing_path
                .rsplit_once('/')
                .map(|(_, name)| name.to_string())
                .unwrap_or_else(|| existing_path.clone());
            require_record_filename(&existing_name, "Document")?;
            existing_path
        } else {
            let filename = format!(
                "{} - {}.md",
                canonical_id,
                sanitize_filename(&document.title)
            );
            require_record_filename(&filename, "Document")?;
            if sub_path.is_empty() {
                filename
            } else {
                format!("{sub_path}/{filename}")
            }
        };
        document.id = canonical_id;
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
    /// Lists task, archived task and draft IDs that link to this document in `documentation`.
    pub fn linking_record_ids(&self, record: &Document) -> Vec<String> {
        let project_path = self.content_record_project_path(record);
        let mut alternate = record.clone();
        alternate.archived = !record.archived;
        let alternate_project_path = self.content_record_project_path(&alternate);
        self.list_records_documenting(&[project_path, alternate_project_path])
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
}
