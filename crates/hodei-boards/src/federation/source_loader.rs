//! Local Git-backed source loading for the federation facade.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use hodei_boards_backlog::git_write::{commit_files_hosted, stage_changed_paths};
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::mutate::{edit_task, EditTaskInput, MutationError};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{
    check_owner_revision, AuthorityMode, BacklogSource, ProviderFailure, RefCheck, SourceRevision,
};
use hodei_hrn::Hrn;

use super::{
    FederationError, FederationSourceAdapter, SourceMutationRequest, SourceMutationResult,
    SourceSnapshot,
};

/// Built-in adapter for local Git-backed Backlog projects.
///
/// The source location is bound to a project root at composition time. The
/// revision is the Git commit SHA resolved from the configured ref (HEAD by
/// default), and a content digest of task files detects uncommitted external
/// changes so the projection index is invalidated on any human edit.
#[derive(Debug, Default)]
pub struct LocalGitSourceAdapter {
    roots: Mutex<BTreeMap<String, PathBuf>>,
    refs: Mutex<BTreeMap<String, String>>,
}

impl LocalGitSourceAdapter {
    /// Builds an empty local Git source adapter.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds a source HRN to a project root directory.
    pub fn insert(&self, source_hrn: &Hrn, root: impl Into<PathBuf>) {
        self.roots
            .lock()
            .expect("adapter lock")
            .insert(source_hrn.canonical(), root.into());
    }

    /// Binds a source HRN to a project root and explicit Git ref.
    pub fn insert_with_ref(
        &self,
        source_hrn: &Hrn,
        root: impl Into<PathBuf>,
        git_ref: impl Into<String>,
    ) {
        let key = source_hrn.canonical();
        self.roots
            .lock()
            .expect("adapter lock")
            .insert(key.clone(), root.into());
        self.refs
            .lock()
            .expect("adapter lock")
            .insert(key, git_ref.into());
    }

    pub(super) fn root(&self, source: &BacklogSource) -> Result<PathBuf, ProviderFailure> {
        self.roots
            .lock()
            .expect("adapter lock")
            .get(&source.hrn().canonical())
            .cloned()
            .ok_or(ProviderFailure::Unavailable)
    }

    fn git_ref(&self, source: &BacklogSource) -> String {
        self.refs
            .lock()
            .expect("adapter lock")
            .get(&source.hrn().canonical())
            .cloned()
            .unwrap_or_else(|| "HEAD".to_string())
    }

    pub(super) fn current_revision(
        &self,
        source: &BacklogSource,
        root: &std::path::Path,
    ) -> Result<SourceRevision, ProviderFailure> {
        let git_ref = self.git_ref(source);
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["rev-parse", "--verify", &git_ref])
            .env("GIT_TERMINAL_PROMPT", "0")
            .output()
            .map_err(|_| ProviderFailure::Unavailable)?;
        if !output.status.success() {
            return Err(ProviderFailure::Unavailable);
        }
        let sha = String::from_utf8_lossy(&output.stdout).trim().to_string();
        SourceRevision::git_sha(sha, git_ref).map_err(|_| ProviderFailure::Unavailable)
    }
}

pub(super) fn task_prefix(project: &ProjectContext) -> String {
    project
        .config
        .task_prefix
        .clone()
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "task".to_string())
}

/// Task store directories of one source, in the same list the
/// hosted corpus loader passes to the shared HST-05 criterion.
fn task_store_dirs(project: &ProjectContext) -> Vec<PathBuf> {
    vec![
        project.tasks_dir(),
        project.archived_tasks_dir(),
        project.backlog_path.join("completed"),
        project.drafts_dir(),
        project.archived_drafts_dir(),
    ]
}

/// Whether a task file stays confined to its source root under
/// the canonical [`crate::hosted_isolation::file_confined_to_root`]
/// criterion: final component not a symlink, canonical file and
/// containing directory inside the canonical root, and canonical
/// file under a canonical task store directory.
pub(super) fn task_file_confined_to_source(project: &ProjectContext, path: &Path) -> bool {
    crate::hosted_isolation::file_confined_to_root(&project.root, path, &task_store_dirs(project))
}

pub(super) fn load_source_tasks(project: &ProjectContext) -> Result<Vec<Task>, ProviderFailure> {
    let mut tasks = task::load_tasks(project).map_err(|_| ProviderFailure::Unavailable)?;
    tasks.extend(task::load_archived_tasks(project).map_err(|_| ProviderFailure::Unavailable)?);
    // HST-05 confinement at this seam, mirroring the retain in
    // `FilesystemCorpusLoader::load_corpus`: only confined task
    // files enter the snapshot, so titles, content digests and
    // the derived index never see a record reached through a
    // symlinked tasks directory or subdir escaping the root, or a
    // symlinked task file. Unconfined records are absent, while
    // confined items of the same source stay served.
    let task_dirs = task_store_dirs(project);
    tasks.retain(|task| {
        task.file_path.as_ref().is_none_or(|path| {
            crate::hosted_isolation::file_confined_to_root(&project.root, path, &task_dirs)
        })
    });
    Ok(tasks)
}

fn content_digest(tasks: &[Task]) -> String {
    let mut entries: Vec<(String, Vec<u8>)> = tasks
        .iter()
        .filter_map(|task| {
            let path = task.file_path.as_ref()?;
            let bytes = std::fs::read(path).ok()?;
            Some((task.id.clone(), bytes))
        })
        .collect();
    entries.sort_by(|left, right| left.0.cmp(&right.0).then(left.1.cmp(&right.1)));
    let mut material = Vec::new();
    for (id, bytes) in entries {
        material.extend_from_slice(id.as_bytes());
        material.push(0);
        material.extend_from_slice(&bytes);
        material.push(0);
    }
    sha256_hex(&material)
}

pub(super) fn file_digest(path: &std::path::Path) -> Result<String, FederationError> {
    let bytes = std::fs::read(path).map_err(|_| FederationError::Storage)?;
    Ok(sha256_hex(&bytes))
}

impl FederationSourceAdapter for LocalGitSourceAdapter {
    fn read_source(&self, source: &BacklogSource) -> Result<SourceSnapshot, ProviderFailure> {
        let root = self.root(source)?;
        let revision = self.current_revision(source, &root)?;
        let project = ProjectContext::open(&root).map_err(|_| ProviderFailure::Unavailable)?;
        let tasks = load_source_tasks(&project)?;
        let digest = Some(content_digest(&tasks));
        Ok(SourceSnapshot {
            revision,
            content_digest: digest,
            tasks,
            external_references: BTreeMap::new(),
        })
    }
    fn apply_edit(
        &self,
        source: &BacklogSource,
        request: &SourceMutationRequest,
    ) -> Result<SourceMutationResult, FederationError> {
        if !source.is_editable() || source.authority_mode() != AuthorityMode::Owner {
            return Err(FederationError::NotEditable(source.source_id().to_string()));
        }
        if request.title.is_none() && request.status.is_none() {
            return Err(FederationError::InvalidInput(
                "edit requires a title or status change".to_string(),
            ));
        }
        let root = self.root(source).map_err(FederationError::Provider)?;
        let actual = self
            .current_revision(source, &root)
            .map_err(FederationError::Provider)?;
        match check_owner_revision(&request.expected_revision, &actual) {
            RefCheck::Proceed => {}
            RefCheck::Conflict { expected, actual } => {
                return Err(FederationError::RefConflict {
                    expected,
                    actual,
                    recoverable: true,
                });
            }
        }
        let project = ProjectContext::open(&root).map_err(|_| FederationError::Storage)?;
        let prefix = task_prefix(&project);
        let tasks = load_source_tasks(&project).map_err(FederationError::Provider)?;
        let task = tasks
            .iter()
            .find(|task| task::task_ids_equal(&task.id, &request.item_id, &prefix))
            .ok_or(FederationError::NotFound)?;
        let path = task.file_path.clone().ok_or(FederationError::Storage)?;
        // Write seam: refuse before reading the file digest or
        // delegating to `edit_task` when the final task path is
        // not confined to the source root (symlinked task file or
        // symlinked parent directory escaping the root). The
        // filtered load above already excludes such records; this
        // recheck keeps the write guard explicit at the seam.
        // `NotFound` matches the absent-item contract and leaks
        // no server path, so neither side is touched.
        if !task_file_confined_to_source(&project, &path) {
            return Err(FederationError::NotFound);
        }
        let current_file = file_digest(&path)?;
        if let Some(expected) = &request.expected_file_revision {
            if expected != &current_file {
                return Err(FederationError::StaleFileRevision { recoverable: true });
            }
        }
        let input = EditTaskInput {
            title: request.title.clone(),
            status: request.status.clone(),
            expected_revision: Some(current_file),
            ..EditTaskInput::default()
        };
        let mutated = match edit_task(&project, &task.id, input) {
            Ok(mutated) => mutated,
            Err(MutationError::TaskChanged { .. }) => {
                return Err(FederationError::StaleFileRevision { recoverable: true });
            }
            Err(MutationError::NotFound { .. }) | Err(MutationError::InvalidId { .. }) => {
                return Err(FederationError::NotFound);
            }
            Err(MutationError::Validation(message)) => {
                return Err(FederationError::InvalidInput(message));
            }
            Err(_) => return Err(FederationError::Storage),
        };
        let edited_path = mutated.file_path.clone();
        let mut touched = vec![path.clone()];
        if edited_path != path {
            touched.push(edited_path.clone());
        }
        stage_changed_paths(&project, &touched).map_err(|_| FederationError::Storage)?;
        commit_files_hosted(
            &project,
            &format!("feat(federation): edit {}", task.id),
            &touched,
        )
        .map_err(|_| FederationError::Storage)?;
        let new_file = file_digest(&edited_path)?;
        drop(mutated);
        let revision = self
            .current_revision(source, &root)
            .map_err(FederationError::Provider)?;
        Ok(SourceMutationResult {
            commit: Some(revision.value().to_string()),
            revision,
            file_revision: Some(new_file),
        })
    }
}
