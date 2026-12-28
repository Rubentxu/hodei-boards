//! Read-only views over the branches that carry backlog content.
//!
//! The loader reads the committed trees of the local and remote branches
//! without touching the working copy, so every source other than the working
//! copy is readonly. The current branch is excluded as a branch source because
//! its files are already read from the working copy.
//!
//! Resolution mirrors the upstream task identity index: records are grouped by
//! canonical task ID and normalized path, renamed copies with the same creation
//! second collapse into one identity, and each identity first picks its
//! lifecycle with the working copy in mind and then the most progressed task
//! version. Only active tasks are emitted, matching the upstream task loader
//! that backs board export. The index that holds the result can be rebuilt at
//! any time and reconciled against a previous index to detect changes a watcher
//! may have missed.
//! Split by responsibility into private submodules: `identity`
//! (task identification from filenames and paths, calendar parsing
//! and identity grouping), `source` (branch identification and
//! reads of the committed trees) and `projection` (lifecycle and
//! status resolution of the records into the emitted view). This
//! facade keeps the public types and the coordination
//! (`build_branch_index` and `merge_working_copy`), so the surface,
//! order, errors and effects are unchanged; submodules depend on
//! `identity` and on this facade, never on a sibling cycle.

mod identity;
mod projection;
mod source;

pub use projection::read_branch_tasks;
pub use source::{list_branch_sources, relative_backlog_dir, repository_root};

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::config::ConfigNumber;

use identity::{normalize_record_path, TaskData, TaskRecord};
use projection::{record_key, resolve_records};
use source::{history_cutoff_seconds, read_branch_records};

/// Origin of a branch observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BranchSourceKind {
    /// Working copy of the current checkout.
    WorkingCopy,
    /// Committed tree of a local branch.
    LocalBranch,
    /// Committed tree of a remote-tracking branch.
    RemoteBranch,
}

impl BranchSourceKind {
    /// Stable identifier used in the JSON view.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::WorkingCopy => "working-copy",
            Self::LocalBranch => "local-branch",
            Self::RemoteBranch => "remote-branch",
        }
    }
}

/// Directory family a task file belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BranchTaskKind {
    /// Active task.
    Task,
    /// Draft.
    Draft,
    /// Archived task.
    Archived,
}

impl BranchTaskKind {
    /// Stable identifier used in the JSON view.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Draft => "draft",
            Self::Archived => "archived",
        }
    }
}

/// One branch that carries backlog content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchSource {
    /// Origin of the source.
    pub kind: BranchSourceKind,
    /// Branch name as Git reports it.
    pub name: String,
    /// Commit that holds the observed tree.
    pub commit: String,
    /// Commit date as Unix seconds.
    pub committed_at: i64,
}

impl BranchSource {
    /// Sources other than the working copy are readonly.
    #[must_use]
    pub fn is_readonly(&self) -> bool {
        !matches!(self.kind, BranchSourceKind::WorkingCopy)
    }
}

/// One task observed in a branch source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchTask {
    /// Task identifier.
    pub id: String,
    /// Task title.
    pub title: String,
    /// Task status as written in the frontmatter.
    pub status: String,
    /// Directory family the task file belongs to.
    pub kind: BranchTaskKind,
    /// Path of the task file relative to the repository root, or the path
    /// supplied for a working-copy task.
    pub path: String,
    /// Source the task was read from.
    pub source: BranchSource,
    /// Last modification of the task file in Unix milliseconds.
    ///
    /// For a branch task it is the commit time of the last commit that touched
    /// the file, or zero when that commit is older than the active-branch
    /// history cutoff. For a working-copy task it is the file modification
    /// time. It breaks ties between versions with the same status, as upstream
    /// does.
    pub last_modified: i64,
    /// Creation date stored in the task frontmatter.
    ///
    /// Upstream links renamed copies of one task only when their creation
    /// instants agree to the second; the view keeps the value so that link can
    /// be reconstructed.
    pub created_date: String,
}

/// Window and offline settings that bound the branch read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchReadOptions {
    /// Days a branch stays active.
    ///
    /// Zero or less excludes every other branch, matching upstream, whose
    /// recent-branch query keeps only the current branch and then skips it
    /// because the working copy already carries it. An unparseable value
    /// behaves like upstream's `NaN` window and matches no branch either.
    pub active_branch_days: ConfigNumber,
    /// Whether remote-tracking branches are read.
    pub include_remote: bool,
    /// Filesystem-only projects never read Git.
    pub filesystem_only: bool,
    /// Whether the branches are consulted at all.
    ///
    /// Upstream stops reading the other branches when this option is off, so
    /// the port reads only the working copy instead of paying for a branch
    /// scan whose result the project asked not to use.
    pub check_active_branches: bool,
    /// Configured task filename prefix used to accept task files.
    pub task_prefix: String,
}

impl Default for BranchReadOptions {
    fn default() -> Self {
        Self {
            active_branch_days: ConfigNumber::Int(30),
            include_remote: true,
            filesystem_only: false,
            check_active_branches: true,
            task_prefix: "task".to_string(),
        }
    }
}

/// Rebuildable index of the branch state at one revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchIndex {
    /// Fingerprint of the branch tips and settings that produced the index.
    pub revision: String,
    /// Sources ordered deterministically, with the working copy first when merged.
    pub sources: Vec<BranchSource>,
    /// Resolved active tasks ordered as upstream emits them.
    pub tasks: Vec<BranchTask>,
    records: Vec<TaskRecord>,
    resolved: BTreeMap<String, BranchTask>,
    backlog_dir: String,
    task_prefix: String,
    base_root: Option<PathBuf>,
    statuses: Vec<String>,
}

impl Default for BranchIndex {
    fn default() -> Self {
        Self {
            revision: String::new(),
            sources: Vec::new(),
            tasks: Vec::new(),
            records: Vec::new(),
            resolved: BTreeMap::new(),
            backlog_dir: "backlog".to_string(),
            task_prefix: "task".to_string(),
            base_root: None,
            statuses: Vec::new(),
        }
    }
}

/// Difference between two branch indexes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchReconciliation {
    /// The branch tips or the settings changed.
    pub revision_changed: bool,
    /// Identifiers that appeared.
    pub added: Vec<String>,
    /// Identifiers that disappeared.
    pub removed: Vec<String>,
    /// Identifiers whose content or source changed.
    pub updated: Vec<String>,
}

impl BranchReconciliation {
    /// Whether the reconciliation found any change.
    #[must_use]
    pub fn is_changed(&self) -> bool {
        self.revision_changed
            || !self.added.is_empty()
            || !self.removed.is_empty()
            || !self.updated.is_empty()
    }
}
/// Builds the branch index for the current repository state.
///
/// The index is rebuilt from scratch on every call, so deleting it never loses
/// tasks: the branches are the source of truth.
#[must_use]
pub fn build_branch_index(
    root: &Path,
    backlog_dir: &str,
    options: &BranchReadOptions,
    statuses: &[String],
) -> BranchIndex {
    let sources = list_branch_sources(root, options);
    let cutoff = history_cutoff_seconds(options.active_branch_days).map(|seconds| seconds * 1000);
    let mut records = Vec::new();
    for source in &sources {
        records.extend(read_branch_records(
            root,
            backlog_dir,
            source,
            &options.task_prefix,
            cutoff,
        ));
    }
    let (resolved, tasks) = resolve_records(&records, statuses, &options.task_prefix);
    let revision = revision_fingerprint(&sources, options, statuses);
    BranchIndex {
        revision,
        sources,
        tasks,
        records,
        resolved,
        backlog_dir: backlog_dir.to_string(),
        task_prefix: options.task_prefix.clone(),
        base_root: Some(root.to_path_buf()),
        statuses: statuses.to_vec(),
    }
}
/// Adds the working copy and resolves its precedence against the branch
/// versions with the upstream identity and lifecycle rules.
pub fn merge_working_copy(
    index: &mut BranchIndex,
    commit: &str,
    tasks: Vec<BranchTask>,
    statuses: &[String],
) {
    let source = BranchSource {
        kind: BranchSourceKind::WorkingCopy,
        name: "working-copy".to_string(),
        commit: commit.to_string(),
        committed_at: 0,
    };
    index.records.retain(|record| !record.working_copy);
    index
        .sources
        .retain(|entry| entry.kind != BranchSourceKind::WorkingCopy);
    let mut incoming: Vec<TaskRecord> = tasks
        .into_iter()
        .map(|task| {
            let normalized_path = normalize_record_path(
                &task.path,
                &task.id,
                index.base_root.as_deref(),
                &index.backlog_dir,
                &index.task_prefix,
            );
            let task_data = if matches!(task.kind, BranchTaskKind::Task | BranchTaskKind::Archived)
            {
                Some(TaskData {
                    id: task.id.clone(),
                    title: task.title.clone(),
                    status: task.status.clone(),
                    created_date: task.created_date.clone(),
                })
            } else {
                None
            };
            TaskRecord {
                identity_id: task.id.clone(),
                kind: task.kind,
                path: task.path.clone(),
                normalized_path,
                branch: "local".to_string(),
                source: source.clone(),
                last_modified: task.last_modified,
                working_copy: true,
                task: task_data,
            }
        })
        .collect();
    incoming.sort_by_key(record_key);
    index.records.extend(incoming);
    index.statuses = statuses.to_vec();
    let (resolved, ordered) = resolve_records(&index.records, statuses, &index.task_prefix);
    index.resolved = resolved;
    index.tasks = ordered;
    index.sources.insert(0, source);
}
/// Compares two indexes to detect changes a watcher may have missed.
#[must_use]
pub fn reconcile(previous: &BranchIndex, current: &BranchIndex) -> BranchReconciliation {
    let mut reconciliation = BranchReconciliation {
        revision_changed: previous.revision != current.revision,
        ..BranchReconciliation::default()
    };
    for (key, task) in &current.resolved {
        match previous.resolved.get(key) {
            None => reconciliation.added.push(task.id.clone()),
            Some(previous_task) if previous_task != task => {
                reconciliation.updated.push(task.id.clone());
            }
            Some(_) => {}
        }
    }
    for (key, task) in &previous.resolved {
        if !current.resolved.contains_key(key) {
            reconciliation.removed.push(task.id.clone());
        }
    }
    reconciliation.added.sort();
    reconciliation.removed.sort();
    reconciliation.updated.sort();
    reconciliation
}
fn days_fingerprint(active_branch_days: ConfigNumber) -> String {
    match active_branch_days {
        ConfigNumber::Int(value) => value.to_string(),
        ConfigNumber::NotANumber => "nan".to_string(),
    }
}
/// Fingerprint of the branch tips and the settings that produced them.
fn revision_fingerprint(
    sources: &[BranchSource],
    options: &BranchReadOptions,
    statuses: &[String],
) -> String {
    let mut revision = format!(
        "days={};remote={};filesystem={};check={};prefix={};statuses={};",
        days_fingerprint(options.active_branch_days),
        options.include_remote,
        options.filesystem_only,
        options.check_active_branches,
        options.task_prefix.to_lowercase(),
        statuses.join("\u{1f}")
    );
    for source in sources {
        revision.push_str(&format!("{}@{};", source.name, source.commit));
    }
    revision
}
