//! Trusted corpus loading and per-record authorization filtering:
//! the corpus struct, anonymous withheld counts, clone-filter
//! helpers, reference scrubbing and the corpus loaders. Split
//! verbatim from `hosted.rs` (HDB-157).

use std::collections::BTreeMap;
use std::sync::Mutex;

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::decisions::Decision;
use hodei_boards_backlog::documents::Document;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::search::document_key;
use hodei_boards_backlog::task::{self, Task};
use hodei_hrn::Hrn;
use serde_json::{json, Value};

use super::authorization::{HostedAuthorizer, HostedError, TrustedScope};

/// Corpus loaded by a trusted loader for one scope. Loading happens
/// outside the evaluator; the corpus is never serialized unfiltered
/// in the hosted profile.
#[derive(Debug, Clone, Default)]
pub struct HostedCorpus {
    /// Project configuration captured by the trusted loader.
    pub config: BacklogConfig,
    /// Tasks of the trusted source (active unless a loader adds archived).
    pub tasks: Vec<Task>,
    /// Documents of the trusted source.
    pub documents: Vec<Document>,
    /// Decisions of the trusted source.
    pub decisions: Vec<Decision>,
}

/// Anonymous withheld counts by kind. They never name, title or count
/// in a way that identifies a denied resource beyond its kind (AC4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WithheldCounts {
    /// Tasks withheld from this principal.
    pub tasks: usize,
    /// Documents withheld.
    pub documents: usize,
    /// Decisions withheld.
    pub decisions: usize,
}

impl WithheldCounts {
    /// Total withheld across kinds.
    #[must_use]
    pub fn total(self) -> usize {
        self.tasks + self.documents + self.decisions
    }

    /// Whether anything was withheld.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.total() == 0
    }

    /// Kind-keyed JSON form used by exports and diagnostics.
    #[must_use]
    pub fn to_json(self) -> Value {
        json!({
            "tasks": self.tasks,
            "documents": self.documents,
            "decisions": self.decisions,
        })
    }
}

/// Corpus after per-record authorization, owned by the caller.
#[derive(Debug, Clone, Default)]
pub struct FilteredOwned {
    /// Visible tasks.
    pub tasks: Vec<Task>,
    /// Visible documents.
    pub documents: Vec<Document>,
    /// Visible decisions.
    pub decisions: Vec<Decision>,
    /// Anonymous withheld counts.
    pub withheld: WithheldCounts,
}

/// Filters a loaded corpus to the records this principal may read.
/// Authorization runs before any search, count, facet, readiness or
/// serialization derived from the corpus (AC1/AC2).
#[must_use]
pub fn filter_owned(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    corpus: &HostedCorpus,
) -> FilteredOwned {
    let mut filtered = FilteredOwned::default();
    for task in &corpus.tasks {
        if authorizer.can_read_task(context, scope, &task.id) {
            filtered.tasks.push(task.clone());
        } else {
            filtered.withheld.tasks += 1;
        }
    }
    for document in &corpus.documents {
        if authorizer.can_read_document(context, scope, document) {
            filtered.documents.push(document.clone());
        } else {
            filtered.withheld.documents += 1;
        }
    }
    for decision in &corpus.decisions {
        if authorizer.can_read_decision(context, scope, decision) {
            filtered.decisions.push(decision.clone());
        } else {
            filtered.withheld.decisions += 1;
        }
    }
    filtered
}

/// Clone-filter helper for surfaces that already hold a task slice
/// (the local compat API in hosted mode).
#[must_use]
pub fn visible_tasks(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    tasks: &[Task],
) -> Vec<Task> {
    tasks
        .iter()
        .filter(|task| authorizer.can_read_task(context, scope, &task.id))
        .cloned()
        .collect()
}

/// Percent-decodes one documentation entry for key matching (a
/// literal `+` stays a plus: entries are paths, not query strings).
fn percent_decode_entry(entry: &str) -> String {
    let bytes = entry.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        let decoded_byte = if bytes[index] == b'%' && index + 2 < bytes.len() {
            std::str::from_utf8(&bytes[index + 1..index + 3])
                .ok()
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
        } else {
            None
        };
        match decoded_byte {
            Some(byte) => {
                out.push(byte);
                index += 3;
            }
            None => {
                out.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Normalizes one `documentation` entry to the document key it
/// names, or `None` for an external URL (which names no record and
/// is always kept). Entries may be a managed id (`doc-1`), a
/// docs-relative path (`Plain Note.md`), or `docs/...` prefixed
/// forms (optionally project-relative `backlog/docs/...`).
fn documentation_entry_key(entry: &str) -> Option<String> {
    let trimmed = entry.trim();
    if trimmed.contains("://") {
        return None;
    }
    let without_suffix = trimmed.split(['#', '?']).next().unwrap_or_default().trim();
    let decoded = percent_decode_entry(without_suffix);
    let mut normalized = decoded.trim().replace('\\', "/");
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_string();
    }
    let normalized = normalized.trim_start_matches('/').to_string();
    if let Some(rest) = normalized.strip_prefix("docs/") {
        return Some(rest.to_string());
    }
    if let Some(position) = normalized.rfind("/docs/") {
        return Some(normalized[position + "/docs/".len()..].to_string());
    }
    Some(normalized)
}

/// Whether one `documentation` entry names a visible document (or
/// no record at all). Local entries that match no visible document
/// fail closed: a withheld document may not be named.
fn documentation_entry_visible(entry: &str, visible_keys: &[String]) -> bool {
    let Some(key) = documentation_entry_key(entry) else {
        return true;
    };
    if key.is_empty() {
        return false;
    }
    visible_keys.iter().any(|visible| {
        visible == &key
            || (!key.contains('/')
                && !key.contains('.')
                && !key.contains(' ')
                && visible.to_lowercase() == key.to_lowercase())
    })
}

/// Document keys a visible document may be named by in
/// `documentation` entries: its decision key, its id, and its
/// docs-relative path (with and without the `.md` suffix).
fn visible_document_keys(documents: &[Document]) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    let mut push = |candidate: &str| {
        if !candidate.is_empty() && !keys.iter().any(|existing| existing == candidate) {
            keys.push(candidate.to_string());
        }
    };
    for document in documents {
        push(&document_key(document));
        push(&document.id);
        push(&document.path);
        if let Some(stem) = document.path.strip_suffix(".md") {
            push(stem);
        }
        if let Some(stem) = document.path.strip_suffix(".MD") {
            push(stem);
        }
    }
    keys
}

/// Scrubs references to withheld tasks from one serialized task value.
///
/// Shared by the hosted HTTP surface, the hosted MCP entry, the
/// hosted export and the gated local compat API (HDB-27 reopening
/// criteria 4-5): `dependencies` and `subtasks` keep only visible
/// ids, a withheld `parentTaskId` becomes null, and a detail value's
/// `readiness`/`dependencyGraph` lose every entry that names a
/// withheld id (including `missingDependencies` and the graph's
/// `missing` node). The task itself is never resolved by a hidden
/// dependency: readiness booleans computed over the visible corpus
/// are left untouched. `documentation` entries keep only documents
/// inside `visible_documents` (external URLs always stay). Only
/// call this in the hosted profile; the local profile serializes
/// verbatim.
pub fn scrub_task_references(
    value: &mut Value,
    visible_ids: &[String],
    visible_documents: &[Document],
    prefix: &str,
) {
    let is_visible = |candidate: &str| -> bool {
        visible_ids
            .iter()
            .any(|visible| task::task_ids_equal(candidate, visible, prefix))
    };
    let retain_visible = |entries: &mut Vec<Value>| {
        entries.retain(|entry| entry.as_str().is_some_and(|id| is_visible(id)));
    };
    let Value::Object(map) = value else {
        return;
    };
    if let Some(Value::Array(deps)) = map.get_mut("dependencies") {
        retain_visible(deps);
    }
    if let Some(Value::Array(subtasks)) = map.get_mut("subtasks") {
        retain_visible(subtasks);
    }
    if let Some(Value::Array(documentation)) = map.get_mut("documentation") {
        let visible_keys = visible_document_keys(visible_documents);
        documentation.retain(|entry| {
            entry
                .as_str()
                .is_some_and(|text| documentation_entry_visible(text, &visible_keys))
        });
    }
    if let Some(Value::String(parent)) = map.get("parentTaskId").cloned() {
        if !is_visible(&parent) {
            map.insert("parentTaskId".to_string(), Value::Null);
        }
    }
    if let Some(Value::Object(readiness)) = map.get_mut("readiness") {
        if let Some(Value::Array(missing)) = readiness.get_mut("missingDependencies") {
            retain_visible(missing);
        }
        if let Some(Value::Array(blocking)) = readiness.get_mut("blockingDependencies") {
            retain_visible(blocking);
        }
    }
    if let Some(Value::Object(graph)) = map.get_mut("dependencyGraph") {
        let root_id = graph
            .get("rootId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let keep = |candidate: &str| -> bool {
            is_visible(candidate)
                || root_id
                    .as_deref()
                    .is_some_and(|root| task::task_ids_equal(candidate, root, prefix))
        };
        if let Some(Value::Array(nodes)) = graph.get_mut("nodes") {
            nodes.retain(|node| {
                node.get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| keep(id))
            });
        }
        if let Some(Value::Array(edges)) = graph.get_mut("edges") {
            edges.retain(|edge| {
                let from_ok = edge
                    .get("from")
                    .and_then(Value::as_str)
                    .is_some_and(|id| keep(id));
                let to_ok = edge
                    .get("to")
                    .and_then(Value::as_str)
                    .is_some_and(|id| keep(id));
                from_ok && to_ok
            });
        }
    }
}

/// Clone-filter helper for documents.
#[must_use]
pub fn visible_documents(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    documents: &[Document],
) -> Vec<Document> {
    documents
        .iter()
        .filter(|document| authorizer.can_read_document(context, scope, document))
        .cloned()
        .collect()
}

/// Clone-filter helper for decisions.
#[must_use]
pub fn visible_decisions(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    decisions: &[Decision],
) -> Vec<Decision> {
    decisions
        .iter()
        .filter(|decision| authorizer.can_read_decision(context, scope, decision))
        .cloned()
        .collect()
}

/// Trusted corpus loader port. Implementations load outside the
/// evaluator, bound to the trusted scope; they must fail closed
/// (error, never a partial corpus for another scope).
pub trait TrustedCorpusLoader: Send + Sync {
    /// Loads the corpus of one trusted scope.
    fn load_corpus(&self, scope: &TrustedScope) -> Result<HostedCorpus, HostedError>;

    /// Configured project root backing a trusted scope, when the
    /// loader reads a filesystem checkout. Surfaces that resolve a
    /// store outside the task corpus (evidence reads) derive its
    /// location from this configured root instead of guessing from
    /// a task file path.
    fn project_root(&self, _scope: &TrustedScope) -> Option<std::path::PathBuf> {
        None
    }
}

/// In-memory loader used by composition tests and seeded deployments.
#[derive(Debug, Default)]
pub struct InMemoryCorpusLoader {
    corpora: Mutex<BTreeMap<String, HostedCorpus>>,
}

impl InMemoryCorpusLoader {
    /// Builds an empty loader.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the corpus of one source HRN.
    pub fn insert(&self, source_hrn: &Hrn, corpus: HostedCorpus) {
        self.corpora
            .lock()
            .expect("loader lock")
            .insert(source_hrn.canonical(), corpus);
    }
}

impl TrustedCorpusLoader for InMemoryCorpusLoader {
    fn load_corpus(&self, scope: &TrustedScope) -> Result<HostedCorpus, HostedError> {
        self.corpora
            .lock()
            .expect("loader lock")
            .get(&scope.source_hrn().canonical())
            .cloned()
            .ok_or(HostedError::Storage)
    }
}

/// Filesystem loader: opens the project rooted at the trusted source
/// location captured at composition time. In hosted mode the HDB-21
/// disk cache is bypassed by `HODEI_BOARDS_HOSTED_MODE`, so loads read
/// the current files for this scope only.
#[derive(Debug, Default)]
pub struct FilesystemCorpusLoader {
    roots: Mutex<BTreeMap<String, std::path::PathBuf>>,
}

impl FilesystemCorpusLoader {
    /// Builds an empty loader.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds a source HRN to a project root directory.
    pub fn insert(&self, source_hrn: &Hrn, root: impl Into<std::path::PathBuf>) {
        self.roots
            .lock()
            .expect("loader lock")
            .insert(source_hrn.canonical(), root.into());
    }
}

impl TrustedCorpusLoader for FilesystemCorpusLoader {
    fn project_root(&self, scope: &TrustedScope) -> Option<std::path::PathBuf> {
        self.roots
            .lock()
            .expect("loader lock")
            .get(&scope.source_hrn().canonical())
            .cloned()
    }

    fn load_corpus(&self, scope: &TrustedScope) -> Result<HostedCorpus, HostedError> {
        let root = self
            .roots
            .lock()
            .expect("loader lock")
            .get(&scope.source_hrn().canonical())
            .cloned()
            .ok_or(HostedError::Storage)?;
        let project = ProjectContext::open(&root).map_err(|_| HostedError::Storage)?;
        // Store confinement (HDB-33 fix wave): a store directory
        // that canonicalizes outside the trusted project root
        // refuses the whole corpus load instead of letting the
        // hosted queries read through a planted symlink. Missing
        // directories that can be created inside the root pass.
        let document_store = hodei_boards_backlog::documents::DocumentStore::from_project(&project);
        let decision_store = hodei_boards_backlog::decisions::DecisionStore::from_project(&project);
        let store_dirs = [
            project.tasks_dir(),
            project.archived_tasks_dir(),
            project.backlog_path.join("completed"),
            project.drafts_dir(),
            project.archived_drafts_dir(),
            project.backlog_path.join("milestones"),
            project.backlog_path.join("archive").join("milestones"),
            document_store.docs_dir(),
            document_store.archive_docs_dir(),
            decision_store.decisions_dir(),
            decision_store.archive_decisions_dir(),
            project.backlog_path.join(".locks"),
            project.backlog_path.join(".locks").join("create"),
        ];
        if store_dirs
            .iter()
            .any(|dir| !crate::hosted_isolation::dir_confined_or_creatable(&project.root, dir))
        {
            return Err(HostedError::Storage);
        }
        let mut tasks = task::load_tasks(&project).map_err(|_| HostedError::Storage)?;
        tasks.extend(
            hodei_boards_backlog::task::load_archived_tasks(&project)
                .map_err(|_| HostedError::Storage)?,
        );
        // One shared canonical criterion at this loader seam
        // (fourth fix wave, P1-1): every record this loader
        // puts in the corpus must pass the same test the
        // compat-API visible loaders apply — final component
        // not a symlink, canonical file and containing
        // directory inside the canonical project root, and
        // canonical file under the canonical store directory
        // for its kind. The document walker follows symlinked
        // subdirectories of `docs/`, so a final-component-only
        // check let an outside record with an authorized id
        // into the corpus and out through list/search/export
        // and MCP; the canonical test drops it here, once, for
        // every surface over this corpus. Tasks: the active,
        // archived and legacy completed directories this
        // loader reads, plus the draft directories whose
        // records share the task shape. Decisions: the walker
        // is flat today, but the uniform criterion applies
        // regardless. This loader loads no drafts-as-such, no
        // milestones and no evidence records: milestones are
        // filtered in `hosted_export` with the same criterion,
        // and evidence reads go through the gated compat seam.
        let task_dirs = [
            project.tasks_dir(),
            project.archived_tasks_dir(),
            project.backlog_path.join("completed"),
            project.drafts_dir(),
            project.archived_drafts_dir(),
        ];
        tasks.retain(|task| {
            task.file_path.as_ref().is_none_or(|path| {
                crate::hosted_isolation::file_confined_to_root(&project.root, path, &task_dirs)
            })
        });
        let mut documents = document_store
            .list_documents()
            .map_err(|_| HostedError::Storage)?;
        let document_dirs = [document_store.docs_dir(), document_store.archive_docs_dir()];
        documents.retain(|document| {
            crate::hosted_isolation::file_confined_to_root(
                &project.root,
                &document_store.file_path(document),
                &document_dirs,
            )
        });
        let mut decisions = decision_store
            .list_decisions()
            .map_err(|_| HostedError::Storage)?;
        let decision_dirs = [
            decision_store.decisions_dir(),
            decision_store.archive_decisions_dir(),
        ];
        decisions.retain(|decision| {
            crate::hosted_isolation::file_confined_to_root(
                &project.root,
                &decision_store.file_path(decision),
                &decision_dirs,
            )
        });
        Ok(HostedCorpus {
            config: project.config.clone(),
            tasks,
            documents,
            decisions,
        })
    }
}
