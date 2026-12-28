//! Managed local project living outside any Git tree (HDB-70 / DIST-LOC1).
//!
//! A local project keeps its task documents as Markdown files plus the
//! operation journal ([`SqliteOperationStore`]) under one personal
//! directory chosen by the caller - in the composed product that is
//! `<data_home>/hodei/boards/projects/<slug>` from
//! `BoardsDirs::managed_project_path` (DIST-CTX2), never inside a
//! repository: creating and editing need no server and write no file
//! into a checkout, and reopening the same directory after a restart
//! recovers every note, criterion and identifier.
//!
//! Storage decision (measured minimum for these criteria): the full
//! Markdown document is the stored record, one file per task under
//! `tasks/`, kept verbatim so unknown frontmatter and unknown body
//! sections survive edits, export and reimport untouched. The SQLite
//! journal beside them records who prepared and confirmed each
//! mutation; losing the journal loses confirmation evidence, never
//! task content. One SQLite file per project (not per account) keeps
//! each project's authority, replica and cache clearly separate:
//!
//! - **Authority** is the declared [`SourceProfile`] fixed in the
//!   `project.toml` manifest at creation. It never changes
//!   automatically: export and import are data movement, not an
//!   authority change, and reopening a project whose manifest names a
//!   different source or profile is still the same single authority -
//!   there are never two active authorities over one register.
//! - **Replica** is the `tasks/` Markdown beside the journal: the
//!   boards-side copy that export publishes from and import refreshes.
//! - **Cache** is nothing here: no derived state is kept that a
//!   rebuild could not reproduce from `tasks/` plus the journal, so
//!   there is no cache role to confuse with authority.
//!
//! Offline conservation (HDB-74 / DIST-SYN2): preparation persists
//! the document body with its destination in the journal transaction,
//! so a kill between prepare and the replica write (or between the
//! write and a `ServiceManaged` confirm) leaves the change recoverable
//! from the local queue alone. [`LocalProject::recover_pending`]
//! replays those bodies to their files - and completes the
//! `ServiceManaged` confirmations the crash interrupted - without
//! ever guessing an indeterminate outcome.
//!
//! Confirmation follows the journal profile exactly: for
//! [`SourceProfile::ServiceManaged`] Boards itself confirms by
//! advancing its durable ref (`boards:<n>`, publication left
//! `pending` until the caller separately publishes an export); for
//! [`SourceProfile::ExternalRemote`] a mutation stays `Prepared`
//! until the caller presents the Git commit and ref value it
//! observed on the external remote ([`LocalProject::confirm_git_ref`]),
//! so Boards records the Git confirmation and never fabricates one.
//!
//! Path resolution, manifest handling, document storage and
//! Markdown tree export/import live in private submodules
//! (`paths`, `manifest`, `storage`, `export`); this facade keeps
//! the public API and coordinates them, composing the journaled
//! mutation flow over their rules without duplicating them.

mod export;
mod manifest;
mod paths;
mod storage;

#[cfg(test)]
mod tests;

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::journal::{
    canonical_source_key, check_actor, check_ref_value, payload_hash, ActorProvenance,
    AuditOutboxEvent, ConfirmOperation, OpStoreError, OperationRecord, OperationState,
    OperationStore, PrepareOperation, Receipt, SourceProfile, WriterLease,
};
use crate::sqlite::SqliteOperationStore;
use manifest::Manifest;
use paths::{valid_slug, valid_task_id, validate_prefix, DATABASE_FILE, MANIFEST_FILE, TASKS_DIR};
use storage::{
    apply_edit, build_document, extract_section, parse_criteria, parse_view, write_file_atomic,
};

/// Default ref a local project confirms against.
pub const DEFAULT_REF_NAME: &str = "refs/heads/main";
/// Default task identifier prefix.
pub const DEFAULT_TASK_PREFIX: &str = "TASK";
/// Status assigned when a creation does not name one (first default).
pub const DEFAULT_STATUS: &str = "To Do";

/// Parameters for creating a managed local project.
#[derive(Debug, Clone)]
pub struct LocalProjectParams {
    /// Single-segment project slug (directory name below `projects/`).
    pub slug: String,
    /// Canonical source HRN (`BacklogSource` identity).
    pub source_key: String,
    /// Confirmation profile; fixed for the life of the project.
    pub profile: SourceProfile,
    /// Ref under coordination; `None` uses [`DEFAULT_REF_NAME`].
    pub ref_name: Option<String>,
    /// Task ID prefix; `None` uses [`DEFAULT_TASK_PREFIX`].
    pub task_prefix: Option<String>,
    /// Declared writer identity journaled with every mutation.
    pub writer_id: String,
}

/// One acceptance-criterion or checklist entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecklistEntry {
    /// Criterion text (single line).
    pub text: String,
    /// Whether the entry is checked.
    pub checked: bool,
}

impl ChecklistEntry {
    /// Creates an entry with explicit checked state.
    #[must_use]
    pub fn new(text: impl Into<String>, checked: bool) -> Self {
        Self {
            text: text.into(),
            checked,
        }
    }
}

impl From<&str> for ChecklistEntry {
    fn from(text: &str) -> Self {
        Self {
            text: text.to_string(),
            checked: false,
        }
    }
}

impl From<String> for ChecklistEntry {
    fn from(text: String) -> Self {
        Self {
            text,
            checked: false,
        }
    }
}

/// Input for creating a task in a local project.
#[derive(Debug, Clone, Default)]
pub struct NewTask {
    /// Task title (required, non-empty).
    pub title: String,
    /// Requested status; `None` uses [`DEFAULT_STATUS`].
    pub status: Option<String>,
    /// Description body.
    pub description: Option<String>,
    /// Implementation notes body.
    pub notes: Option<String>,
    /// Acceptance criteria, in order.
    pub acceptance_criteria: Vec<ChecklistEntry>,
    /// Dependencies, as existing task IDs.
    pub dependencies: Vec<String>,
}

/// Input for editing a task; absent fields keep the current value.
#[derive(Debug, Clone, Default)]
pub struct TaskEdit {
    /// Replacement title.
    pub title: Option<String>,
    /// Replacement status.
    pub status: Option<String>,
    /// Replacement description body.
    pub description: Option<String>,
    /// Replacement implementation notes body.
    pub notes: Option<String>,
    /// Replacement acceptance criteria.
    pub acceptance_criteria: Option<Vec<ChecklistEntry>>,
    /// Replacement dependencies, as existing task IDs.
    pub dependencies: Option<Vec<String>>,
}

/// A task read back from a local project, with its full document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSnapshot {
    /// Task identifier as stored.
    pub id: String,
    /// Task title.
    pub title: String,
    /// Task status as written.
    pub status: String,
    /// Direct dependency IDs as stored.
    pub dependencies: Vec<String>,
    /// Description section content, when present and non-empty.
    pub description: Option<String>,
    /// Implementation notes section content, when present and non-empty.
    pub notes: Option<String>,
    /// Acceptance criteria in document order.
    pub acceptance_criteria: Vec<ChecklistEntry>,
    /// Full Markdown document, verbatim.
    pub document: String,
}

/// One row of a local project listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskSummary {
    /// Task identifier as stored.
    pub id: String,
    /// Task title.
    pub title: String,
    /// Task status as written.
    pub status: String,
    /// Direct dependency IDs as stored.
    pub dependencies: Vec<String>,
}

/// Authority identity of one local project, as fixed in its manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectAuthority {
    /// Project root directory.
    pub root: PathBuf,
    /// Project slug.
    pub slug: String,
    /// Canonical source HRN.
    pub source_key: String,
    /// Declared confirmation profile.
    pub profile: SourceProfile,
    /// Ref under coordination.
    pub ref_name: String,
    /// Task ID prefix.
    pub task_prefix: String,
}

/// Outcome of exporting a local project to a Markdown tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    /// Directory the tree was written to (`<target>/tasks/*.md`).
    pub directory: PathBuf,
    /// Exported task IDs, in listing order.
    pub task_ids: Vec<String>,
}

/// Outcome of importing a Markdown tree, per task identifier.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Identifiers created by this import.
    pub created: Vec<String>,
    /// Identifiers whose stored document was replaced.
    pub updated: Vec<String>,
    /// Identifiers already stored byte-identical (no duplicate made).
    pub unchanged: Vec<String>,
}

/// Failure of a local-project call. Every variant is returned to the
/// caller; user input never causes a panic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LocalProjectError {
    /// Input does not satisfy the local-project contract.
    InvalidInput(String),
    /// A filesystem operation failed.
    Io {
        /// Path involved.
        path: String,
        /// Operating-system error message.
        message: String,
    },
    /// The project manifest exists but is invalid.
    Manifest {
        /// Manifest path.
        path: String,
        /// Why it was rejected.
        message: String,
    },
    /// A project already exists at the root; create refuses to adopt it.
    ProjectExists {
        /// Root that already holds a project.
        root: String,
    },
    /// No project manifest exists at the root.
    ProjectNotFound {
        /// Root that was opened.
        root: String,
    },
    /// No task exists under the given identifier.
    TaskNotFound {
        /// Identifier that was looked up.
        task_id: String,
    },
    /// No journaled operation exists under the given key.
    OperationNotFound {
        /// Idempotency key that was looked up.
        key: String,
    },
    /// A dependency names a task the project does not hold.
    DependencyNotFound {
        /// Missing dependency identifier, as presented.
        task_id: String,
    },
    /// The same task identifier appears twice in one import source.
    DuplicateTaskId {
        /// Duplicated identifier.
        task_id: String,
    },
    /// The operation only applies to the other confirmation profile.
    WrongProfile {
        /// Operation that was attempted.
        operation: &'static str,
        /// Profile the project actually declares.
        actual: SourceProfile,
    },
    /// The operation journal failed.
    Journal(OpStoreError),
}

impl fmt::Display for LocalProjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => write!(f, "invalid input: {message}"),
            Self::Io { path, message } => write!(f, "cannot access {path}: {message}"),
            Self::Manifest { path, message } => {
                write!(f, "invalid project manifest {path}: {message}")
            }
            Self::ProjectExists { root } => write!(f, "a local project already exists at {root}"),
            Self::ProjectNotFound { root } => write!(f, "no local project at {root}"),
            Self::TaskNotFound { task_id } => write!(f, "no task {task_id} in this local project"),
            Self::OperationNotFound { key } => {
                write!(f, "no operation {key} in this local project")
            }
            Self::DependencyNotFound { task_id } => {
                write!(
                    f,
                    "dependency {task_id} does not exist in this local project"
                )
            }
            Self::DuplicateTaskId { task_id } => {
                write!(f, "task {task_id} appears twice in the import source")
            }
            Self::WrongProfile { operation, actual } => {
                write!(
                    f,
                    "{operation} requires the other profile; this project is {actual}"
                )
            }
            Self::Journal(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for LocalProjectError {}

impl From<OpStoreError> for LocalProjectError {
    fn from(error: OpStoreError) -> Self {
        Self::Journal(error)
    }
}

fn invalid(message: impl Into<String>) -> LocalProjectError {
    LocalProjectError::InvalidInput(message.into())
}

fn io(path: &Path, error: std::io::Error) -> LocalProjectError {
    LocalProjectError::Io {
        path: path.display().to_string(),
        message: error.to_string(),
    }
}

fn validate_single_line(value: &str, field: &str) -> Result<String, LocalProjectError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(invalid(format!("{field} must not be empty")));
    }
    if trimmed
        .chars()
        .any(|ch| ch == '\n' || ch == '\r' || ch.is_control())
    {
        return Err(invalid(format!("{field} must be a single line")));
    }
    Ok(trimmed.to_string())
}

/// A managed local project: Markdown task documents plus the SQLite
/// operation journal under one personal root directory.
///
/// The root is supplied by the caller (composed product code derives
/// it from the XDG data home); this type owns the layout inside it
/// (`project.toml`, `boards.db`, `tasks/*.md`) and the journaled
/// mutation flow, but no XDG policy of its own.
#[derive(Debug)]
pub struct LocalProject {
    root: PathBuf,
    manifest: Manifest,
    store: SqliteOperationStore,
}

impl LocalProject {
    /// Creates a project at `root`, writing its manifest and journal.
    ///
    /// Fails with [`LocalProjectError::ProjectExists`] when a manifest
    /// already sits there: creation never adopts or rewrites an
    /// existing project's authority identity.
    pub fn create(
        root: impl AsRef<Path>,
        params: LocalProjectParams,
    ) -> Result<Self, LocalProjectError> {
        let root = root.as_ref().to_path_buf();
        if !valid_slug(&params.slug) {
            return Err(invalid(format!("invalid project slug {:?}", params.slug)));
        }
        let source_key = canonical_source_key(&params.source_key)
            .map_err(|e| invalid(format!("source_key: {e}")))?;
        let ref_name = params
            .ref_name
            .clone()
            .unwrap_or_else(|| DEFAULT_REF_NAME.to_string());
        check_ref_value(&ref_name, "refName").map_err(|e| invalid(e.to_string()))?;
        check_actor(&params.writer_id, "writerId").map_err(|e| invalid(e.to_string()))?;
        let task_prefix =
            validate_prefix(params.task_prefix.as_deref().unwrap_or(DEFAULT_TASK_PREFIX))?;
        let manifest_path = root.join(MANIFEST_FILE);
        if manifest_path.is_file() {
            return Err(LocalProjectError::ProjectExists {
                root: root.display().to_string(),
            });
        }
        let manifest = Manifest {
            slug: params.slug,
            source_key,
            profile: params.profile,
            ref_name,
            task_prefix,
            writer_id: params.writer_id,
        };
        let tasks_dir = root.join(TASKS_DIR);
        fs::create_dir_all(&tasks_dir).map_err(|e| io(&tasks_dir, e))?;
        write_file_atomic(&manifest_path, manifest.render().as_bytes())?;
        let store = SqliteOperationStore::open_local(&root.join(DATABASE_FILE))?;
        Ok(Self {
            root,
            manifest,
            store,
        })
    }

    /// Opens the project whose manifest sits at `root`.
    pub fn open(root: impl AsRef<Path>) -> Result<Self, LocalProjectError> {
        let root = root.as_ref().to_path_buf();
        let manifest_path = root.join(MANIFEST_FILE);
        if !manifest_path.is_file() {
            return Err(LocalProjectError::ProjectNotFound {
                root: root.display().to_string(),
            });
        }
        let content = fs::read_to_string(&manifest_path).map_err(|e| io(&manifest_path, e))?;
        let manifest = Manifest::parse(&content, &manifest_path)?;
        canonical_source_key(&manifest.source_key).map_err(|e| LocalProjectError::Manifest {
            path: manifest_path.display().to_string(),
            message: format!("source_key: {e}"),
        })?;
        let store = SqliteOperationStore::open_local(&root.join(DATABASE_FILE))?;
        Ok(Self {
            root,
            manifest,
            store,
        })
    }

    /// Project root directory.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Authority identity fixed in the manifest at creation.
    #[must_use]
    pub fn authority(&self) -> ProjectAuthority {
        ProjectAuthority {
            root: self.root.clone(),
            slug: self.manifest.slug.clone(),
            source_key: self.manifest.source_key.clone(),
            profile: self.manifest.profile,
            ref_name: self.manifest.ref_name.clone(),
            task_prefix: self.manifest.task_prefix.clone(),
        }
    }

    fn tasks_dir(&self) -> PathBuf {
        self.root.join(TASKS_DIR)
    }

    fn task_file(&self, task_id: &str) -> PathBuf {
        self.tasks_dir()
            .join(format!("{}.md", task_id.to_lowercase()))
    }

    /// Resolves presented dependency IDs to stored canonical IDs.
    fn resolve_dependencies(
        &self,
        presented: &[String],
        known_ids: &[String],
    ) -> Result<Vec<String>, LocalProjectError> {
        let mut resolved: Vec<String> = Vec::new();
        for dependency in presented {
            let wanted = dependency.trim();
            if wanted.is_empty() {
                continue;
            }
            match known_ids.iter().find(|id| id.eq_ignore_ascii_case(wanted)) {
                Some(id) if !resolved.contains(id) => resolved.push(id.clone()),
                Some(_) => {}
                None => {
                    return Err(LocalProjectError::DependencyNotFound {
                        task_id: wanted.to_string(),
                    })
                }
            }
        }
        Ok(resolved)
    }

    fn known_ids(&self) -> Result<Vec<String>, LocalProjectError> {
        Ok(self
            .load_all()?
            .into_iter()
            .map(|(_, _, view)| view.id)
            .collect())
    }

    fn next_task_id(&self, known_ids: &[String]) -> String {
        let prefix = format!("{}-", self.manifest.task_prefix);
        let mut max = 0u64;
        for id in known_ids {
            // Stored IDs may carry the prefix in any case.
            let upper = id.to_ascii_uppercase();
            if let Some(rest) = upper.strip_prefix(&prefix) {
                if let Ok(number) = rest.trim().parse::<u64>() {
                    max = max.max(number);
                }
            }
        }
        format!("{prefix}{}", max + 1)
    }

    async fn acquire_lease(&self) -> Result<WriterLease, LocalProjectError> {
        let current = self
            .store
            .current_writer(&self.manifest.source_key, &self.manifest.ref_name)
            .await?;
        let lease = self
            .store
            .acquire_writer(
                &self.manifest.source_key,
                &self.manifest.ref_name,
                &self.manifest.writer_id,
                current,
                0,
            )
            .await?;
        Ok(lease)
    }

    fn audit_event(
        &self,
        key: &str,
        suffix: &str,
        action: &str,
        outcome: &str,
        commit: Option<String>,
        ref_value: Option<String>,
    ) -> AuditOutboxEvent {
        AuditOutboxEvent {
            event_id: format!("{key}:{suffix}"),
            operation_key: Some(key.to_string()),
            action: format!("local-task.{action}"),
            provenance: ActorProvenance::ExternalDeclared {
                declared_author: self.manifest.writer_id.clone(),
            },
            source_key: Some(self.manifest.source_key.clone()),
            outcome: outcome.to_string(),
            confirmed_commit: commit,
            confirmed_ref_value: ref_value,
        }
    }

    /// Journals one document mutation: lease, prepare (idempotent by
    /// payload hash bound to the confirmed head it expects), write
    /// the replica file, then confirm at the profile point.
    /// `ExternalRemote` stops at `Prepared` until
    /// [`Self::confirm_git_ref`]; `ServiceManaged` confirms Boards by
    /// advancing its durable ref. The `build` closure runs under the
    /// lease so ID allocation and edit snapshots observe other
    /// writers' documents. Binding the expected head into the
    /// idempotency key keeps an exact retry a replay, while
    /// reapplying earlier bytes after the head moved (rollback by
    /// reimport) is a fresh operation that restores the content
    /// instead of colliding with the original identity.
    async fn journal_mutation<F>(
        &self,
        action: &str,
        build: F,
    ) -> Result<OperationRecord, LocalProjectError>
    where
        F: FnOnce(&Self) -> Result<(String, String), LocalProjectError>,
    {
        let lease = self.acquire_lease().await?;
        let (task_id, document) = build(self)?;
        if !valid_task_id(&task_id) {
            return Err(invalid(format!("invalid task id {task_id:?}")));
        }
        let payload = document.as_bytes();
        let expected_old = self
            .store
            .confirmed_head(&self.manifest.source_key, &self.manifest.ref_name)
            .await?;
        // The journal identity includes the expected head, so the
        // key binds it too (hashed: a ref value may be long). Same
        // payload at the same head replays; the same payload at a
        // later head is a new operation restoring earlier bytes.
        let head_tag = payload_hash(expected_old.as_deref().unwrap_or("").as_bytes());
        let key = format!(
            "local:{}:{}:{}:{}",
            self.manifest.slug,
            task_id.to_lowercase(),
            payload_hash(payload),
            head_tag
        );
        let record = self
            .store
            .prepare_and_enqueue_audit(
                PrepareOperation {
                    idempotency_key: key.clone(),
                    source_key: self.manifest.source_key.clone(),
                    ref_name: self.manifest.ref_name.clone(),
                    payload: payload.to_vec(),
                    profile: self.manifest.profile,
                    expected_old_ref_value: expected_old.clone(),
                    writer_id: self.manifest.writer_id.clone(),
                    generation: lease.generation,
                },
                Some(self.audit_event(&key, "prepare", action, "prepared", None, None)),
            )
            .await?;
        let file = self.task_file(&task_id);
        if record.state == OperationState::Confirmed {
            // Replay of an already-confirmed mutation: restoring the
            // same bytes under the same name is idempotent.
            write_file_atomic(&file, payload)?;
            return Ok(record);
        }
        write_file_atomic(&file, payload)?;
        match self.manifest.profile {
            SourceProfile::ExternalRemote => Ok(record),
            SourceProfile::ServiceManaged => {
                let sequence: i64 = expected_old
                    .as_deref()
                    .and_then(|head| head.strip_prefix("boards:"))
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                let confirmed_ref = format!("boards:{}", sequence + 1);
                let confirmed_commit = format!("local:{}", payload_hash(payload));
                let confirmed = self
                    .store
                    .confirm_and_enqueue_audit(
                        ConfirmOperation {
                            idempotency_key: key.clone(),
                            writer_id: self.manifest.writer_id.clone(),
                            generation: lease.generation,
                            confirmed_commit: confirmed_commit.clone(),
                            confirmed_ref_value: confirmed_ref.clone(),
                            expected_old_ref_value: expected_old,
                        },
                        Some(self.audit_event(
                            &key,
                            "confirm",
                            action,
                            "confirmed",
                            Some(confirmed_commit),
                            Some(confirmed_ref),
                        )),
                    )
                    .await?;
                Ok(confirmed)
            }
        }
    }

    fn validate_criteria(
        &self,
        criteria: &[ChecklistEntry],
    ) -> Result<Vec<ChecklistEntry>, LocalProjectError> {
        let mut out = Vec::with_capacity(criteria.len());
        for entry in criteria {
            out.push(ChecklistEntry {
                text: validate_single_line(&entry.text, "acceptance criterion")?,
                checked: entry.checked,
            });
        }
        Ok(out)
    }

    /// Creates a task with the next identifier under the project
    /// prefix and journals the mutation at the profile point.
    pub async fn create_task(&self, input: NewTask) -> Result<OperationRecord, LocalProjectError> {
        let title = validate_single_line(&input.title, "title")?;
        let status = match &input.status {
            Some(value) => validate_single_line(value, "status")?,
            None => DEFAULT_STATUS.to_string(),
        };
        let criteria = self.validate_criteria(&input.acceptance_criteria)?;
        let known_ids = self.known_ids()?;
        let dependencies = self.resolve_dependencies(&input.dependencies, &known_ids)?;
        let description = input.description;
        let notes = input.notes;
        self.journal_mutation("create", move |project| {
            let known = project.known_ids()?;
            let id = project.next_task_id(&known);
            let document = build_document(
                &id,
                &title,
                &status,
                &dependencies,
                description.as_deref(),
                &criteria,
                notes.as_deref(),
            );
            Ok((id, document))
        })
        .await
    }

    /// Edits one stored task preserving unknown frontmatter and
    /// unknown body sections, and journals the mutation.
    pub async fn edit_task(
        &self,
        task_id: &str,
        edit: TaskEdit,
    ) -> Result<OperationRecord, LocalProjectError> {
        let wanted = task_id.trim();
        let loaded = self.load_all()?;
        let canonical = loaded
            .iter()
            .find(|(_, _, view)| view.id.eq_ignore_ascii_case(wanted))
            .map(|(_, _, view)| view.id.clone())
            .ok_or_else(|| LocalProjectError::TaskNotFound {
                task_id: wanted.to_string(),
            })?;
        if let Some(title) = &edit.title {
            validate_single_line(title, "title")?;
        }
        if let Some(status) = &edit.status {
            validate_single_line(status, "status")?;
        }
        let criteria = match &edit.acceptance_criteria {
            Some(entries) => Some(self.validate_criteria(entries)?),
            None => None,
        };
        let known_ids: Vec<String> = loaded.iter().map(|(_, _, v)| v.id.clone()).collect();
        let dependencies = match &edit.dependencies {
            Some(presented) => {
                let resolved = self.resolve_dependencies(presented, &known_ids)?;
                if resolved
                    .iter()
                    .any(|id| id.eq_ignore_ascii_case(&canonical))
                {
                    return Err(invalid(format!("task {canonical} cannot depend on itself")));
                }
                Some(resolved)
            }
            None => None,
        };
        let normalized = TaskEdit {
            title: edit.title.clone(),
            status: edit.status.clone(),
            description: edit.description.clone(),
            notes: edit.notes.clone(),
            acceptance_criteria: criteria,
            dependencies,
        };
        // The document snapshot is reloaded inside the build
        // closure, under the writer lease, so a concurrent edit
        // cannot be silently overwritten (lost update): the edit
        // applies to the freshest stored bytes.
        self.journal_mutation("edit", move |project| {
            let fresh = project
                .load_all()?
                .into_iter()
                .find(|(_, _, view)| view.id.eq_ignore_ascii_case(&canonical))
                .map(|(_, document, _)| document)
                .ok_or_else(|| LocalProjectError::TaskNotFound {
                    task_id: canonical.clone(),
                })?;
            Ok((canonical.clone(), apply_edit(&fresh, &normalized)))
        })
        .await
    }

    /// Reads one task by identifier (case-insensitive), with its
    /// parsed description, notes and acceptance criteria.
    pub fn get_task(&self, task_id: &str) -> Result<Option<TaskSnapshot>, LocalProjectError> {
        let wanted = task_id.trim();
        for (_, document, view) in self.load_all()? {
            if view.id.eq_ignore_ascii_case(wanted) {
                let lines: Vec<String> = document.lines().map(str::to_string).collect();
                return Ok(Some(TaskSnapshot {
                    id: view.id,
                    title: view.title,
                    status: view.status,
                    dependencies: view.dependencies,
                    description: extract_section(
                        &lines,
                        "<!-- SECTION:DESCRIPTION:BEGIN -->",
                        "<!-- SECTION:DESCRIPTION:END -->",
                        "Description",
                    ),
                    notes: extract_section(
                        &lines,
                        "<!-- SECTION:NOTES:BEGIN -->",
                        "<!-- SECTION:NOTES:END -->",
                        "Implementation Notes",
                    ),
                    acceptance_criteria: parse_criteria(&lines),
                    document,
                }));
            }
        }
        Ok(None)
    }

    /// Lists every stored task in identifier order.
    pub fn list_tasks(&self) -> Result<Vec<TaskSummary>, LocalProjectError> {
        Ok(self
            .load_all()?
            .into_iter()
            .map(|(_, _, view)| TaskSummary {
                id: view.id,
                title: view.title,
                status: view.status,
                dependencies: view.dependencies,
            })
            .collect())
    }

    /// Confirms a prepared `ExternalRemote` mutation at the Git
    /// reference the caller observed (commit and new ref value).
    ///
    /// Boards records that observation; it never invents it. The
    /// expected-old value must match the one declared at preparation,
    /// so a moved remote fails closed with
    /// [`OpStoreError::StaleRef`].
    pub async fn confirm_git_ref(
        &self,
        idempotency_key: &str,
        commit: &str,
        ref_value: &str,
    ) -> Result<OperationRecord, LocalProjectError> {
        let record = self.store.get(idempotency_key).await?.ok_or_else(|| {
            LocalProjectError::OperationNotFound {
                key: idempotency_key.to_string(),
            }
        })?;
        if record.profile != SourceProfile::ExternalRemote {
            return Err(LocalProjectError::WrongProfile {
                operation: "confirm_git_ref",
                actual: record.profile,
            });
        }
        let lease = self.acquire_lease().await?;
        let confirmed = self
            .store
            .confirm_and_enqueue_audit(
                ConfirmOperation {
                    idempotency_key: idempotency_key.to_string(),
                    writer_id: self.manifest.writer_id.clone(),
                    generation: lease.generation,
                    confirmed_commit: commit.to_string(),
                    confirmed_ref_value: ref_value.to_string(),
                    expected_old_ref_value: record.expected_old_ref_value.clone(),
                },
                Some(self.audit_event(
                    idempotency_key,
                    "confirm",
                    "confirm-git",
                    "confirmed",
                    Some(commit.to_string()),
                    Some(ref_value.to_string()),
                )),
            )
            .await?;
        Ok(confirmed)
    }

    /// Marks a confirmed `ServiceManaged` operation externally
    /// published - the separate step after Boards confirmed it.
    /// Exporting never implies this step.
    pub async fn mark_published(
        &self,
        idempotency_key: &str,
    ) -> Result<OperationRecord, LocalProjectError> {
        Ok(self.store.mark_published(idempotency_key).await?)
    }

    /// Returns the recoverable receipt of one journaled operation.
    pub async fn receipt(&self, idempotency_key: &str) -> Result<Receipt, LocalProjectError> {
        Ok(self.store.receipt(idempotency_key).await?)
    }

    /// Looks up one journaled operation by idempotency key.
    pub async fn operation(
        &self,
        idempotency_key: &str,
    ) -> Result<Option<OperationRecord>, LocalProjectError> {
        Ok(self.store.get(idempotency_key).await?)
    }

    /// Durable operation store backing this project (same database
    /// file), so composition code can read unresolved operations and
    /// sync staging without opening a second authority.
    #[must_use]
    pub fn operation_store(&self) -> &SqliteOperationStore {
        &self.store
    }

    /// Returns the last confirmed ref value at the profile point.
    pub async fn confirmed_head(&self) -> Result<Option<String>, LocalProjectError> {
        Ok(self
            .store
            .confirmed_head(&self.manifest.source_key, &self.manifest.ref_name)
            .await?)
    }

    /// Replays every unresolved queued operation of this project to
    /// its replica file, returning the task ids whose file was
    /// (re)written or whose interrupted confirmation was completed.
    ///
    /// This closes the kill windows of [`Self::journal_mutation`]:
    /// a crash after the journal transaction committed but before
    /// the file write left the body only in the queue, and a crash
    /// after the write but before a `ServiceManaged` confirm left
    /// the file ahead of the journal. Recovery rewrites the file
    /// verbatim from the conserved body and, for `ServiceManaged`
    /// at the profile point, revalidates head and lease and repeats
    /// the exact confirm the mutation would have persisted. An
    /// `ExternalRemote` operation stays `Prepared` (its Git point
    /// is the caller's observation, never invented here), and an
    /// `Indeterminate` operation keeps its state: its file is
    /// restored, but resolving it still requires an observed
    /// outcome via reconciliation. Queued operations naming a
    /// different authority than this project's manifest fail closed
    /// instead of being replayed into the wrong project.
    pub async fn recover_pending(&self) -> Result<Vec<String>, LocalProjectError> {
        let queue = self
            .store
            .pending_queue(&self.manifest.source_key, &self.manifest.ref_name)
            .await?;
        let mut recovered = Vec::new();
        for queued in queue {
            let record = &queued.record;
            if record.source_key != self.manifest.source_key
                || record.ref_name != self.manifest.ref_name
                || record.profile != self.manifest.profile
            {
                return Err(LocalProjectError::Journal(
                    OpStoreError::AuthorityMismatch {
                        key: record.idempotency_key.clone(),
                        expected: format!(
                            "{} {} {}",
                            self.manifest.source_key,
                            self.manifest.ref_name,
                            self.manifest.profile.as_str()
                        ),
                        actual: format!(
                            "{} {} {}",
                            record.source_key,
                            record.ref_name,
                            record.profile.as_str()
                        ),
                    },
                ));
            }
            let document = String::from_utf8(queued.payload.clone()).map_err(|_| {
                invalid(format!(
                    "queued payload for {} is not valid UTF-8",
                    record.idempotency_key
                ))
            })?;
            let view = parse_view(&document, &self.tasks_dir())?;
            if !valid_task_id(&view.id) {
                return Err(invalid(format!(
                    "queued payload for {} names invalid task id {:?}",
                    record.idempotency_key, view.id
                )));
            }
            let file = self.task_file(&view.id);
            let mut changed = false;
            let current = fs::read(&file).ok();
            if current.as_deref() != Some(queued.payload.as_slice()) {
                write_file_atomic(&file, &queued.payload)?;
                changed = true;
            }
            if record.state == OperationState::Prepared
                && self.manifest.profile == SourceProfile::ServiceManaged
            {
                let lease = self.acquire_lease().await?;
                let sequence: i64 = record
                    .expected_old_ref_value
                    .as_deref()
                    .and_then(|head| head.strip_prefix("boards:"))
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0);
                let confirmed_ref = format!("boards:{}", sequence + 1);
                let confirmed_commit = format!("local:{}", record.payload_hash);
                self.store
                    .confirm_and_enqueue_audit(
                        ConfirmOperation {
                            idempotency_key: record.idempotency_key.clone(),
                            writer_id: self.manifest.writer_id.clone(),
                            generation: lease.generation,
                            confirmed_commit: confirmed_commit.clone(),
                            confirmed_ref_value: confirmed_ref.clone(),
                            expected_old_ref_value: record.expected_old_ref_value.clone(),
                        },
                        Some(self.audit_event(
                            &record.idempotency_key,
                            "confirm",
                            "recover",
                            "confirmed",
                            Some(confirmed_commit),
                            Some(confirmed_ref),
                        )),
                    )
                    .await?;
                changed = true;
            }
            if changed {
                recovered.push(view.id);
            }
        }
        Ok(recovered)
    }
}
