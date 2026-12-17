//! Read-only views over the branches that carry backlog content.
//!
//! The loader reads the committed trees of the local and remote branches
//! without touching the working copy, so every source other than the working
//! copy is readonly. Precedence is explicit and stable: the working copy
//! wins, then the most recently committed local branch, then the most
//! recently committed remote branch. The index that holds the result can be
//! rebuilt at any time and reconciled against a previous index to detect
//! changes a watcher may have missed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::task::parse_task;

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
    /// Path of the task file relative to the repository root.
    pub path: String,
    /// Source the task was read from.
    pub source: BranchSource,
}

/// Window and offline settings that bound the branch read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BranchReadOptions {
    /// Days a branch stays active; zero or less reads every branch.
    pub active_branch_days: i64,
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
}

impl Default for BranchReadOptions {
    fn default() -> Self {
        Self {
            active_branch_days: 30,
            include_remote: true,
            filesystem_only: false,
            check_active_branches: true,
        }
    }
}

/// Rebuildable index of the branch state at one revision.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BranchIndex {
    /// Fingerprint of the branch tips and settings that produced the index.
    pub revision: String,
    /// Sources ordered by precedence.
    pub sources: Vec<BranchSource>,
    /// Winning task per identifier.
    pub tasks: BTreeMap<String, BranchTask>,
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

/// Runs a read-only Git command and returns its standard output.
fn git_output(root: &Path, args: &[String]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Branch tips inside the activity window, ordered by precedence.
///
/// Local branches come before remote branches and, inside each family, the most
/// recently committed branch wins. Ties are broken by name so the order does
/// not depend on the order Git reports the refs.
#[must_use]
pub fn list_branch_sources(root: &Path, options: &BranchReadOptions) -> Vec<BranchSource> {
    if options.filesystem_only || !options.check_active_branches {
        return Vec::new();
    }
    let format = "--format=%(refname:short)|%(objectname)|%(committerdate:unix)";
    let mut refs = vec!["refs/heads".to_string()];
    if options.include_remote {
        refs.push("refs/remotes/origin".to_string());
    }
    let mut arguments = vec!["for-each-ref".to_string(), format.to_string()];
    arguments.extend(refs.iter().cloned());
    let Some(text) = git_output(root, &arguments) else {
        return Vec::new();
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|delta| delta.as_secs() as i64)
        .unwrap_or_default();
    let cutoff = if options.active_branch_days > 0 {
        Some(now - options.active_branch_days * 86_400)
    } else {
        None
    };
    let mut sources: Vec<BranchSource> = Vec::new();
    for line in text.lines() {
        let mut fields = line.split('|');
        let Some(name) = fields.next() else { continue };
        let Some(commit) = fields.next() else {
            continue;
        };
        let committed_at = fields
            .next()
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or_default();
        if name.is_empty() || commit.is_empty() || name.ends_with("/HEAD") {
            continue;
        }
        if let Some(cutoff) = cutoff {
            if committed_at < cutoff {
                continue;
            }
        }
        let kind = if name.starts_with("origin/") {
            BranchSourceKind::RemoteBranch
        } else {
            BranchSourceKind::LocalBranch
        };
        sources.push(BranchSource {
            kind,
            name: name.to_string(),
            commit: commit.to_string(),
            committed_at,
        });
    }
    sources.sort_by(|left, right| {
        left.kind
            .cmp(&right.kind)
            .then_with(|| right.committed_at.cmp(&left.committed_at))
            .then_with(|| left.name.cmp(&right.name))
    });
    sources
}

/// Reads the task files of one branch from its committed tree.
#[must_use]
pub fn read_branch_tasks(root: &Path, backlog_dir: &str, source: &BranchSource) -> Vec<BranchTask> {
    let mut files: Vec<(String, BranchTaskKind)> = Vec::new();
    for (directory, kind) in [
        ("tasks", BranchTaskKind::Task),
        ("drafts", BranchTaskKind::Draft),
        ("archive/tasks", BranchTaskKind::Archived),
        ("archive/drafts", BranchTaskKind::Archived),
    ] {
        let specification = format!("{backlog_dir}/{directory}");
        let arguments = vec![
            "ls-tree".to_string(),
            "-r".to_string(),
            "-z".to_string(),
            "--name-only".to_string(),
            source.commit.clone(),
            "--".to_string(),
            specification,
        ];
        let Some(text) = git_output(root, &arguments) else {
            continue;
        };
        for path in text.split('\0').filter(|entry| !entry.is_empty()) {
            files.push((path.to_string(), kind));
        }
    }
    let mut tasks = Vec::new();
    for (path, kind) in files {
        let arguments = vec![
            "cat-file".to_string(),
            "blob".to_string(),
            format!("{}:{}", source.commit, path),
        ];
        let Some(content) = git_output(root, &arguments) else {
            continue;
        };
        let Ok(task) = parse_task(&content, None) else {
            continue;
        };
        tasks.push(BranchTask {
            id: task.id,
            title: task.title,
            status: task.status,
            kind,
            path,
            source: source.clone(),
        });
    }
    tasks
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
) -> BranchIndex {
    let sources = list_branch_sources(root, options);
    let mut tasks: BTreeMap<String, BranchTask> = BTreeMap::new();
    for source in &sources {
        for task in read_branch_tasks(root, backlog_dir, source) {
            tasks.entry(task.id.clone()).or_insert(task);
        }
    }
    let revision = revision_fingerprint(&sources, options);
    BranchIndex {
        revision,
        sources,
        tasks,
    }
}

/// Adds the working copy as the highest precedence source.
pub fn merge_working_copy(index: &mut BranchIndex, commit: &str, tasks: Vec<BranchTask>) {
    let source = BranchSource {
        kind: BranchSourceKind::WorkingCopy,
        name: "working-copy".to_string(),
        commit: commit.to_string(),
        committed_at: 0,
    };
    for task in tasks {
        index.tasks.insert(task.id.clone(), task);
    }
    index.sources.insert(0, source);
}

/// Compares two indexes to detect changes a watcher may have missed.
#[must_use]
pub fn reconcile(previous: &BranchIndex, current: &BranchIndex) -> BranchReconciliation {
    let mut reconciliation = BranchReconciliation {
        revision_changed: previous.revision != current.revision,
        ..BranchReconciliation::default()
    };
    for (id, task) in &current.tasks {
        match previous.tasks.get(id) {
            None => reconciliation.added.push(id.clone()),
            Some(previous_task) if previous_task != task => {
                reconciliation.updated.push(id.clone());
            }
            Some(_) => {}
        }
    }
    for id in previous.tasks.keys() {
        if !current.tasks.contains_key(id) {
            reconciliation.removed.push(id.clone());
        }
    }
    reconciliation.added.sort();
    reconciliation.removed.sort();
    reconciliation.updated.sort();
    reconciliation
}

/// Fingerprint of the branch tips and the settings that produced them.
fn revision_fingerprint(sources: &[BranchSource], options: &BranchReadOptions) -> String {
    let mut revision = format!(
        "days={};remote={};filesystem={};check={};",
        options.active_branch_days,
        options.include_remote,
        options.filesystem_only,
        options.check_active_branches
    );
    for source in sources {
        revision.push_str(&format!("{}@{};", source.name, source.commit));
    }
    revision
}

/// Backlog directory of a project relative to the repository root.
#[must_use]
pub fn relative_backlog_dir(root: &Path, backlog_path: &Path) -> String {
    backlog_path
        .strip_prefix(root)
        .map(|relative| relative.to_string_lossy().replace('\\', "/"))
        .unwrap_or_else(|_| backlog_path.to_string_lossy().replace('\\', "/"))
}

/// Absolute path of the repository that owns the project.
#[must_use]
pub fn repository_root(project_root: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .arg("-C")
        .arg(project_root)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path.is_empty() {
        None
    } else {
        Some(PathBuf::from(path))
    }
}
