//! Read-only views over the branches that carry backlog content.
//!
//! The loader reads the committed trees of the local and remote branches
//! without touching the working copy, so every source other than the working
//! copy is readonly. The current branch is excluded as a branch source because
//! its files are already read from the working copy. Precedence follows the
//! upstream resolution strategy `most_progressed`: the status that appears
//! later in the configured status list wins, equal statuses keep the editable
//! working copy, branch-only ties use the most recent file modification and
//! then the record key. The index that holds the result can be rebuilt at any
//! time and reconciled against a previous index to detect changes a watcher
//! may have missed.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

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
    /// Last modification of the task file in Unix milliseconds.
    ///
    /// For a branch task it is the commit time of the last commit that touched
    /// the file, or zero when that commit is older than the active-branch
    /// history cutoff. For a working-copy task it is the file modification
    /// time. It breaks ties between versions with the same status, as upstream
    /// does.
    pub last_modified: i64,
}

/// Window and offline settings that bound the branch read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BranchReadOptions {
    /// Days a branch stays active.
    ///
    /// Zero or less excludes every other branch, matching upstream, whose
    /// recent-branch query keeps only the current branch and then skips it
    /// because the working copy already carries it.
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
    /// Sources ordered deterministically, with the working copy first when merged.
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

/// Milliseconds since the Unix epoch, used for the active-branch cutoff.
fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_millis() as i64)
        .unwrap_or_default()
}

/// Seconds since the Unix epoch.
fn now_seconds() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_secs() as i64)
        .unwrap_or_default()
}

/// Midnight-anchored history cutoff upstream uses for branch file timestamps.
///
/// Upstream returns no cutoff for a zero window and computes the UTC midnight
/// of the day `active_branch_days` ago otherwise.
fn history_cutoff_seconds(active_branch_days: i64) -> Option<i64> {
    if active_branch_days == 0 {
        return None;
    }
    let second_of_day = 86_400;
    let now = now_seconds();
    let midnight = now - now.rem_euclid(second_of_day);
    Some(midnight - active_branch_days * second_of_day)
}

/// Branch tips inside the activity window.
///
/// The current branch is skipped because the working copy already carries its
/// files, and the names go through the same filters as upstream. The order is
/// deterministic (local before remote, newest first, then by name); precedence
/// is resolved separately by progress, not by this order.
#[must_use]
pub fn list_branch_sources(root: &Path, options: &BranchReadOptions) -> Vec<BranchSource> {
    if options.filesystem_only || !options.check_active_branches || options.active_branch_days <= 0
    {
        return Vec::new();
    }
    let format = "--format=%(HEAD)|%(refname:short)|%(objectname)|%(committerdate:unix)";
    let mut refs = vec!["refs/heads".to_string()];
    if options.include_remote {
        refs.push("refs/remotes/origin".to_string());
    }
    let mut arguments = vec!["for-each-ref".to_string(), format.to_string()];
    arguments.extend(refs.iter().cloned());
    let Some(text) = git_output(root, &arguments) else {
        return Vec::new();
    };
    let cutoff = now_millis() - options.active_branch_days * 86_400_000;
    let mut sources: Vec<BranchSource> = Vec::new();
    for line in text.lines() {
        let mut fields = line.split('|');
        let head = fields.next().unwrap_or_default();
        let Some(name) = fields.next() else { continue };
        let Some(commit) = fields.next() else {
            continue;
        };
        let committed_at = fields
            .next()
            .and_then(|value| value.parse::<i64>().ok())
            .unwrap_or_default();
        if name.is_empty() || commit.is_empty() || head == "*" {
            continue;
        }
        let kind = if let Some(branch) = name.strip_prefix("origin/") {
            if branch.is_empty() || branch == "HEAD" || branch == "origin" {
                continue;
            }
            BranchSourceKind::RemoteBranch
        } else {
            if name == "HEAD"
                || name.contains("HEAD")
                || name == "origin"
                || name.starts_with("origin/")
                || name.starts_with("refs/remotes/")
            {
                continue;
            }
            BranchSourceKind::LocalBranch
        };
        if committed_at * 1000 < cutoff {
            continue;
        }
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

/// Last commit timestamp in milliseconds for every path of a branch under the
/// backlog directory.
fn branch_last_modified_map(root: &Path, backlog_dir: &str, commit: &str) -> HashMap<String, i64> {
    let arguments = vec![
        "log".to_string(),
        "--pretty=format:%ct%x00".to_string(),
        "--name-only".to_string(),
        "--relative".to_string(),
        "-z".to_string(),
        commit.to_string(),
        "--".to_string(),
        backlog_dir.to_string(),
    ];
    let Some(text) = git_output(root, &arguments) else {
        return HashMap::new();
    };
    let mut timestamps: HashMap<String, i64> = HashMap::new();
    let mut current: Option<i64> = None;
    for part in text.split('\0') {
        let value = part.trim();
        if value.is_empty() {
            continue;
        }
        if value.bytes().all(|byte| byte.is_ascii_digit()) {
            current = value.parse::<i64>().ok().map(|seconds| seconds * 1000);
        } else if let Some(timestamp) = current {
            timestamps.entry(value.to_string()).or_insert(timestamp);
        }
    }
    timestamps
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
    let last_modified = branch_last_modified_map(root, backlog_dir, &source.commit);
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
            path: path.clone(),
            source: source.clone(),
            last_modified: last_modified.get(&path).copied().unwrap_or_default(),
        });
    }
    tasks
}

/// Position of a status in the configured status list; unknown statuses rank
/// with the first one, like upstream's clamped `indexOf`.
fn status_rank(statuses: &[String], status: &str) -> usize {
    statuses
        .iter()
        .position(|candidate| candidate == status)
        .unwrap_or(0)
}

/// Upstream lifecycle order among branch-only records.
fn lifecycle_rank(kind: BranchTaskKind) -> u8 {
    match kind {
        BranchTaskKind::Task => 2,
        BranchTaskKind::Archived => 1,
        BranchTaskKind::Draft => 0,
    }
}

/// Tie-breaking key of a task record, matching upstream's branch, path, id and
/// title concatenation.
fn record_key(task: &BranchTask) -> String {
    let branch = if task.source.kind == BranchSourceKind::WorkingCopy {
        "local"
    } else {
        task.source.name.as_str()
    };
    format!("{branch}\0{}\0{}\0{}", task.path, task.id, task.title)
}

/// Whether `candidate` wins the `most_progressed` resolution against `current`.
fn prefer_most_progressed(
    candidate: &BranchTask,
    current: &BranchTask,
    statuses: &[String],
) -> bool {
    let candidate_rank = status_rank(statuses, &candidate.status);
    let current_rank = status_rank(statuses, &current.status);
    if candidate_rank != current_rank {
        return candidate_rank > current_rank;
    }
    let candidate_working = candidate.source.kind == BranchSourceKind::WorkingCopy;
    let current_working = current.source.kind == BranchSourceKind::WorkingCopy;
    if candidate_working != current_working {
        return candidate_working;
    }
    if candidate.last_modified != current.last_modified {
        return candidate.last_modified > current.last_modified;
    }
    record_key(candidate) < record_key(current)
}

/// Whether `candidate` wins the lifecycle choice among branch-only records.
fn prefer_lifecycle(candidate: &BranchTask, current: &BranchTask) -> bool {
    if candidate.last_modified != current.last_modified {
        return candidate.last_modified > current.last_modified;
    }
    let candidate_rank = lifecycle_rank(candidate.kind);
    let current_rank = lifecycle_rank(current.kind);
    if candidate_rank != current_rank {
        return candidate_rank > current_rank;
    }
    record_key(candidate) < record_key(current)
}

/// Resolves all versions of one identifier with the upstream `most_progressed`
/// strategy: the editable working copy owns the lifecycle first, then the
/// status order decides and equal statuses keep the working copy, newest file
/// modification and record key.
fn resolve_versions(versions: Vec<BranchTask>, statuses: &[String]) -> Option<BranchTask> {
    if versions.is_empty() {
        return None;
    }
    let working_task = versions.iter().find(|task| {
        task.source.kind == BranchSourceKind::WorkingCopy && task.kind == BranchTaskKind::Task
    });
    let working_archived = versions.iter().find(|task| {
        task.source.kind == BranchSourceKind::WorkingCopy && task.kind == BranchTaskKind::Archived
    });
    let lifecycle_kind = if let Some(task) = working_task {
        task.kind
    } else if let Some(task) = working_archived {
        task.kind
    } else {
        versions
            .iter()
            .reduce(|current, candidate| {
                if prefer_lifecycle(candidate, current) {
                    candidate
                } else {
                    current
                }
            })?
            .kind
    };
    versions
        .into_iter()
        .filter(|task| task.kind == lifecycle_kind)
        .reduce(|current, candidate| {
            if prefer_most_progressed(&candidate, &current, statuses) {
                candidate
            } else {
                current
            }
        })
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
    let mut versions: BTreeMap<String, Vec<BranchTask>> = BTreeMap::new();
    for source in &sources {
        for mut task in read_branch_tasks(root, backlog_dir, source) {
            if let Some(cutoff) = cutoff {
                if task.last_modified < cutoff {
                    task.last_modified = 0;
                }
            }
            versions.entry(task.id.clone()).or_default().push(task);
        }
    }
    let tasks: BTreeMap<String, BranchTask> = versions
        .into_iter()
        .filter_map(|(id, entries)| resolve_versions(entries, statuses).map(|task| (id, task)))
        .collect();
    let revision = revision_fingerprint(&sources, options, statuses);
    BranchIndex {
        revision,
        sources,
        tasks,
    }
}

/// Adds the working copy and resolves its precedence against the branch
/// versions with the upstream `most_progressed` strategy.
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
    let mut incoming = tasks;
    incoming.sort_by_key(record_key);
    for task in incoming {
        let id = task.id.clone();
        let resolved = match index.tasks.get(&id).cloned() {
            Some(existing) => resolve_versions(vec![existing, task], statuses),
            None => Some(task),
        };
        if let Some(winner) = resolved {
            index.tasks.insert(id, winner);
        }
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
fn revision_fingerprint(
    sources: &[BranchSource],
    options: &BranchReadOptions,
    statuses: &[String],
) -> String {
    let mut revision = format!(
        "days={};remote={};filesystem={};check={};statuses={};",
        options.active_branch_days,
        options.include_remote,
        options.filesystem_only,
        options.check_active_branches,
        statuses.join("\u{1f}")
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
