//! Selector, path and ID resolution plus document file discovery.

use std::collections::VecDeque;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use super::parse::parse_document;
use super::{
    Document, DocumentError, DocumentKind, DocumentSelectorKind, DocumentStore, DocumentSummary,
    ARCHIVED_DOCUMENT_NOTICE,
};
use crate::locks::sha256_hex;

impl DocumentStore {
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

    /// Lists active document metadata without retaining Markdown bodies.
    ///
    /// For managed documents carrying YAML frontmatter, reading stops at the
    /// closing frontmatter delimiter so the body is only read when selected
    /// or previewed via [`DocumentStore::get_document`] or [`DocumentStore::view_text`].
    pub fn list_document_summaries(&self) -> Result<Vec<DocumentSummary>, DocumentError> {
        let mut unreadable = Vec::new();
        self.read_document_summaries_under(
            &self.docs_dir(),
            &self.archive_docs_dir(),
            false,
            &mut unreadable,
        )
    }

    /// Computes the SHA-256 hex revision of the document bytes on disk.
    #[must_use]
    pub fn document_revision(&self, document: &Document) -> Option<String> {
        let path = self.file_path(document);
        let bytes = fs::read(path).ok()?;
        Some(sha256_hex(&bytes))
    }

    /// Exports the exact stored bytes of a document without altering content.
    pub fn export_document_bytes(&self, document: &Document) -> Result<Vec<u8>, DocumentError> {
        let path = self.file_path(document);
        fs::read(&path).map_err(|error| super::io_error(&path, error))
    }

    /// Writes the exact stored bytes of a document to `destination`.
    pub fn export_document_to(
        &self,
        document: &Document,
        destination: &Path,
    ) -> Result<(), DocumentError> {
        let bytes = self.export_document_bytes(document)?;
        if let Some(parent) = destination.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent).map_err(|error| super::io_error(parent, error))?;
            }
        }
        fs::write(destination, bytes).map_err(|error| super::io_error(destination, error))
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
    pub(super) fn read_documents_under(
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

    fn read_document_summaries_under(
        &self,
        directory: &Path,
        other_directory: &Path,
        archived: bool,
        unreadable: &mut Vec<String>,
    ) -> Result<Vec<DocumentSummary>, DocumentError> {
        let relative_paths = discover_document_files(directory, other_directory, unreadable);
        let mut summaries = Vec::new();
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
            let source = match read_frontmatter_or_file(&absolute) {
                Ok(text) => text,
                Err(_) => {
                    unreadable.push(relative_path);
                    continue;
                }
            };
            let parsed = if archived {
                parse_document(&source, None).map(|mut document| {
                    document.path = relative_path.clone();
                    document.archived = true;
                    document
                })
            } else {
                parse_document(&source, Some(&relative_path))
            };
            match parsed {
                Ok(document) => summaries.push(DocumentSummary::from(&document)),
                Err(_) => unreadable.push(relative_path),
            }
        }
        summaries.sort_by(|left, right| {
            left.title
                .to_lowercase()
                .cmp(&right.title.to_lowercase())
                .then_with(|| left.title.cmp(&right.title))
                .then_with(|| left.path.to_lowercase().cmp(&right.path.to_lowercase()))
                .then_with(|| left.path.cmp(&right.path))
        });
        Ok(summaries)
    }
}

/// Reads only the YAML frontmatter header when present so summary listings
/// avoid loading large managed document bodies into memory.
fn read_frontmatter_or_file(path: &Path) -> std::io::Result<String> {
    let file = fs::File::open(path)?;
    let mut reader = BufReader::new(file);
    let mut first_line = String::new();
    let read = reader.read_line(&mut first_line)?;
    if read == 0 {
        return Ok(String::new());
    }
    let first_trimmed = first_line
        .strip_prefix('\u{feff}')
        .unwrap_or(&first_line)
        .trim_end_matches(['\r', '\n']);
    let starts_yaml = first_trimmed
        .strip_prefix("---")
        .is_some_and(|tail| !tail.starts_with('-'));
    if !starts_yaml {
        let mut content = first_line;
        reader.read_to_string(&mut content)?;
        return Ok(content);
    }
    let mut out = first_line;
    let mut line = String::new();
    while reader.read_line(&mut line)? > 0 {
        let is_closing = line
            .trim_end_matches(['\r', '\n'])
            .trim_end_matches([' ', '\t'])
            .strip_prefix("---")
            .is_some_and(|tail| {
                tail.is_empty()
                    || (tail.starts_with([' ', '\t']) && tail.trim_start().starts_with('#'))
            });
        out.push_str(&line);
        line.clear();
        if is_closing {
            break;
        }
    }
    Ok(out)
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
        && !selector.contains('\\')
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

pub(super) fn require_record_filename(name: &str, record_kind: &str) -> Result<(), DocumentError> {
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err(DocumentError::Validation(format!(
            "{record_kind} path must be one file name in its folder: {name}"
        )));
    }
    Ok(())
}

pub(super) fn join_relative(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for segment in relative.split('/') {
        if !segment.is_empty() {
            path.push(segment);
        }
    }
    path
}

pub(super) fn normalize_stored_timestamp(value: &str) -> String {
    if !value.contains(':') {
        return value.to_string();
    }
    value.trim().to_string()
}

pub(super) fn extract_doc_id_from_filename(filename: &str) -> Option<String> {
    let lower = filename.to_lowercase();
    let rest = lower.strip_prefix("doc-")?;
    let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        Some(format!("doc-{digits}"))
    }
}

pub(super) fn discover_document_files(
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

pub(super) fn walk_markdown_files(directory: &Path) -> Vec<PathBuf> {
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

pub(super) fn documentation_entry_names_file(entry: &str, project_path: &str) -> bool {
    let trimmed = entry.trim();
    let path = trimmed.strip_prefix("./").unwrap_or(trimmed);
    path == project_path
        || path
            .strip_prefix(project_path)
            .is_some_and(|rest| rest.starts_with('#'))
}
