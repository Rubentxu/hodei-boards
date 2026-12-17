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

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::ConfigNumber;
use crate::task::{
    canonical_task_id, compare_task_ids, extract_any_prefix, parse_task, task_ids_equal,
};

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

#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskData {
    id: String,
    title: String,
    status: String,
    created_date: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct TaskRecord {
    identity_id: String,
    kind: BranchTaskKind,
    path: String,
    normalized_path: String,
    branch: String,
    source: BranchSource,
    last_modified: i64,
    working_copy: bool,
    task: Option<TaskData>,
}

#[derive(Debug, Clone)]
struct Identity {
    key: String,
    path: String,
    records: Vec<TaskRecord>,
}

#[derive(Debug, Clone)]
struct IdentityGroup {
    canonical_id: String,
    identities: Vec<Identity>,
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
/// Upstream returns no cutoff for a zero window or an unparseable window and
/// computes the UTC midnight of the day `active_branch_days` ago otherwise.
fn history_cutoff_seconds(active_branch_days: ConfigNumber) -> Option<i64> {
    let ConfigNumber::Int(days) = active_branch_days else {
        return None;
    };
    if days == 0 {
        return None;
    }
    let second_of_day = 86_400;
    let now = now_seconds();
    let midnight = now - now.rem_euclid(second_of_day);
    Some(midnight - days * second_of_day)
}

/// Branch tips inside the activity window.
///
/// The current branch is skipped because the working copy already carries its
/// files, and the names go through the same filters as upstream. The order is
/// deterministic (local before remote, newest first, then by name); precedence
/// is resolved separately by identity and progress, not by this order.
#[must_use]
pub fn list_branch_sources(root: &Path, options: &BranchReadOptions) -> Vec<BranchSource> {
    if options.filesystem_only || !options.check_active_branches {
        return Vec::new();
    }
    let ConfigNumber::Int(active_branch_days) = options.active_branch_days else {
        return Vec::new();
    };
    if active_branch_days <= 0 {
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
    let cutoff = now_millis() - active_branch_days * 86_400_000;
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

fn to_posix_path(path: &str) -> String {
    let normalized = path.replace('\\', "/");
    normalized
        .strip_prefix("./")
        .map_or(normalized.clone(), str::to_string)
}

fn filename_of(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn filename_title(path: &str) -> &str {
    let filename = filename_of(path);
    filename
        .find(" - ")
        .map_or(filename, |separator| &filename[separator + 3..])
}

/// Extracts the task ID claimed by a filename using the upstream pattern.
fn task_id_from_filename(filename: &str) -> Option<String> {
    let space = filename.find(' ')?;
    if !filename[space..].starts_with(" -") {
        return None;
    }
    let head = &filename[..space];
    let dash = head.find('-')?;
    let (prefix, body) = (&head[..dash], &head[dash + 1..]);
    if prefix.is_empty() || !prefix.chars().all(|ch| ch.is_ascii_alphabetic()) {
        return None;
    }
    if body.is_empty() {
        return None;
    }
    let mut segment_has_character = false;
    for ch in body.chars() {
        if ch.is_ascii_alphanumeric() {
            segment_has_character = true;
        } else if matches!(ch, '.' | '_' | '-') {
            if !segment_has_character {
                return None;
            }
            segment_has_character = false;
        } else {
            return None;
        }
    }
    if !segment_has_character {
        return None;
    }
    Some(format!(
        "{}-{}",
        prefix.to_ascii_uppercase(),
        body.to_ascii_uppercase()
    ))
}

/// Returns the task ID of a file only when its filename uses the configured prefix.
fn extract_configured_task_id(path: &str, prefix: &str) -> Option<String> {
    let filename = filename_of(path);
    let id = task_id_from_filename(filename)?;
    let task_prefix = extract_any_prefix(&id)?;
    if task_prefix.eq_ignore_ascii_case(prefix) {
        Some(id)
    } else {
        None
    }
}

fn filename_has_id(filename: &str, task_id: &str, prefix: &str) -> bool {
    task_id_from_filename(filename).is_some_and(|file_id| task_ids_equal(&file_id, task_id, prefix))
}

/// Upstream path normalization: canonical filename ID and archived folders map
/// onto the active task path, so a move between lifecycles keeps one identity.
fn normalize_task_identity_path(
    path: &str,
    backlog_directory: &str,
    task_id: &str,
    task_prefix: &str,
) -> String {
    let filename = filename_of(path);
    let mut normalized = path.to_string();
    if let Some(separator) = filename.find(" - ") {
        if filename_has_id(filename, task_id, task_prefix) {
            let directory = &path[..path.len() - filename.len()];
            let canonical = canonical_task_id(task_id, task_prefix).to_lowercase();
            normalized = format!("{directory}{canonical}{}", &filename[separator..]);
        }
    }
    for lifecycle_directory in ["archive/tasks", "completed"] {
        let lifecycle_prefix = format!("{backlog_directory}/{lifecycle_directory}/");
        if let Some(rest) = normalized.strip_prefix(&lifecycle_prefix) {
            return format!("{backlog_directory}/tasks/{rest}");
        }
    }
    normalized
}

fn normalize_record_path(
    raw_path: &str,
    identity_id: &str,
    base_root: Option<&Path>,
    backlog_directory: &str,
    task_prefix: &str,
) -> String {
    let mut path = to_posix_path(raw_path);
    if Path::new(raw_path).is_absolute() {
        if let Some(root) = base_root {
            if let Ok(relative) = Path::new(raw_path).strip_prefix(root) {
                path = to_posix_path(&relative.to_string_lossy());
            }
        }
    }
    normalize_task_identity_path(&path, backlog_directory, identity_id, task_prefix)
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn digits_value(value: &str) -> Option<i64> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    value.parse().ok()
}

/// Parses the stored creation timestamp as UTC seconds.
///
/// Legacy timestamps without a zone mean UTC, as upstream's stored-date reader
/// defines. Values without a time component or with an invalid calendar day
/// return None; the upstream identity merge then leaves the record unlinked.
fn parse_stored_utc_seconds(value: &str) -> Option<i64> {
    let trimmed = value.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() < 10 || bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let year = digits_value(&trimmed[0..4])?;
    let month = digits_value(&trimmed[5..7])?;
    let day = digits_value(&trimmed[8..10])?;
    if !(1..=12).contains(&month) {
        return None;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    };
    if day == 0 || day > max_day {
        return None;
    }
    let mut hour = 0i64;
    let mut minute = 0i64;
    let mut second = 0i64;
    let mut offset_seconds = 0i64;
    let rest = &trimmed[10..];
    if !rest.is_empty() {
        let after_separator = if rest.starts_with('T') || rest.starts_with('t') {
            &rest[1..]
        } else if rest.starts_with(' ') || rest.starts_with('\t') {
            rest.trim_start_matches([' ', '\t'])
        } else {
            return None;
        };
        let time_bytes = after_separator.as_bytes();
        if time_bytes.len() < 5 || time_bytes[2] != b':' {
            return None;
        }
        hour = digits_value(&after_separator[0..2])?;
        minute = digits_value(&after_separator[3..5])?;
        if hour > 23 || minute > 59 {
            return None;
        }
        let mut position = 5;
        if position < time_bytes.len() && time_bytes[position] == b':' {
            if position + 3 > time_bytes.len() {
                return None;
            }
            second = digits_value(&after_separator[position + 1..position + 3])?;
            if second > 59 {
                return None;
            }
            position += 3;
            if position < time_bytes.len() && time_bytes[position] == b'.' {
                position += 1;
                let fraction_start = position;
                while position < time_bytes.len() && time_bytes[position].is_ascii_digit() {
                    position += 1;
                }
                if position == fraction_start {
                    return None;
                }
            }
        }
        while position < time_bytes.len()
            && (time_bytes[position] == b' ' || time_bytes[position] == b'\t')
        {
            position += 1;
        }
        if position < time_bytes.len() {
            let zone = &after_separator[position..];
            if zone.eq_ignore_ascii_case("z") {
                offset_seconds = 0;
            } else {
                let sign = zone.as_bytes()[0];
                if sign != b'+' && sign != b'-' {
                    return None;
                }
                let zone_rest = &zone[1..];
                let (hours_text, minutes_text) =
                    if let Some((hours, minutes)) = zone_rest.split_once(':') {
                        (hours, minutes)
                    } else if zone_rest.len() == 4 {
                        (&zone_rest[..2], &zone_rest[2..])
                    } else {
                        return None;
                    };
                if hours_text.len() != 2 || minutes_text.len() != 2 {
                    return None;
                }
                let offset_hours = digits_value(hours_text)?;
                let offset_minutes = digits_value(minutes_text)?;
                if offset_hours > 23 || offset_minutes > 59 {
                    return None;
                }
                let magnitude = offset_hours * 3_600 + offset_minutes * 60;
                offset_seconds = if sign == b'+' { magnitude } else { -magnitude };
            }
        }
    }
    let wall_seconds =
        days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second;
    Some(wall_seconds - offset_seconds)
}

fn creation_second(record: &TaskRecord, task_prefix: &str) -> Option<i64> {
    let task = record.task.as_ref()?;
    if !task_ids_equal(&task.id, &record.identity_id, task_prefix) {
        return None;
    }
    if !filename_has_id(filename_of(&record.path), &record.identity_id, task_prefix) {
        return None;
    }
    if !task.created_date.contains(':') {
        return None;
    }
    parse_stored_utc_seconds(&task.created_date)
}

fn duplicate_paths_in_one_branch(records: &[TaskRecord]) -> bool {
    if records.len() < 2 {
        return false;
    }
    let mut paths_by_branch: HashMap<String, BTreeSet<String>> = HashMap::new();
    for record in records {
        let branch = if record.working_copy {
            "working-copy".to_string()
        } else {
            format!("branch:{}", record.branch)
        };
        paths_by_branch
            .entry(branch)
            .or_default()
            .insert(to_posix_path(&record.path));
    }
    paths_by_branch.values().any(|paths| paths.len() > 1)
}

/// Links renamed copies of one task when they share the same creation second.
fn merge_renamed_identities(identities: &mut Vec<Identity>, task_prefix: &str) {
    if identities.len() < 2 {
        return;
    }
    let distinct_titles: BTreeSet<String> = identities
        .iter()
        .map(|identity| filename_title(&identity.path).to_string())
        .collect();
    if distinct_titles.len() < 2 {
        return;
    }
    struct CopyGroup {
        paths: BTreeSet<String>,
        record_refs: Vec<(usize, usize)>,
        records: Vec<TaskRecord>,
    }
    let mut by_second: BTreeMap<i64, CopyGroup> = BTreeMap::new();
    for (identity_index, identity) in identities.iter().enumerate() {
        for (record_index, record) in identity.records.iter().enumerate() {
            if !matches!(record.kind, BranchTaskKind::Task | BranchTaskKind::Archived) {
                continue;
            }
            let Some(second) = creation_second(record, task_prefix) else {
                continue;
            };
            let group = by_second.entry(second).or_insert_with(|| CopyGroup {
                paths: BTreeSet::new(),
                record_refs: Vec::new(),
                records: Vec::new(),
            });
            group.paths.insert(identity.path.clone());
            group.record_refs.push((identity_index, record_index));
            group.records.push(record.clone());
        }
    }
    let mut matched: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut created: Vec<Identity> = Vec::new();
    for (second, copies) in &by_second {
        if copies.paths.len() < 2 {
            continue;
        }
        let titles: BTreeSet<String> = copies
            .paths
            .iter()
            .map(|path| filename_title(path).to_string())
            .collect();
        if titles.len() < 2 {
            continue;
        }
        if duplicate_paths_in_one_branch(&copies.records) {
            continue;
        }
        let Some(path) = copies.paths.iter().next().cloned() else {
            continue;
        };
        created.push(Identity {
            key: format!("created\0{second}"),
            path,
            records: copies.records.clone(),
        });
        matched.extend(copies.record_refs.iter().copied());
    }
    if matched.is_empty() {
        return;
    }
    for (identity_index, identity) in identities.iter_mut().enumerate() {
        let mut record_index = 0;
        identity.records.retain(|_| {
            let keep = !matched.contains(&(identity_index, record_index));
            record_index += 1;
            keep
        });
    }
    identities.retain(|identity| !identity.records.is_empty());
    identities.extend(created);
}

fn build_groups(records: &[TaskRecord], task_prefix: &str) -> Vec<IdentityGroup> {
    let mut groups: BTreeMap<String, IdentityGroup> = BTreeMap::new();
    for record in records {
        let canonical = canonical_task_id(&record.identity_id, task_prefix);
        let group = groups
            .entry(canonical.clone())
            .or_insert_with(|| IdentityGroup {
                canonical_id: canonical,
                identities: Vec::new(),
            });
        if let Some(identity) = group
            .identities
            .iter_mut()
            .find(|identity| identity.path == record.normalized_path)
        {
            identity.records.push(record.clone());
        } else {
            group.identities.push(Identity {
                key: record.normalized_path.clone(),
                path: record.normalized_path.clone(),
                records: vec![record.clone()],
            });
        }
    }
    let mut ordered: Vec<IdentityGroup> = groups.into_values().collect();
    for group in &mut ordered {
        merge_renamed_identities(&mut group.identities, task_prefix);
    }
    ordered.sort_by(|left, right| compare_task_ids(&left.canonical_id, &right.canonical_id));
    ordered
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
fn record_key(record: &TaskRecord) -> String {
    let title = record.task.as_ref().map_or("", |task| task.title.as_str());
    format!(
        "{}\0{}\0{}\0{}",
        record.branch,
        to_posix_path(&record.path),
        record.identity_id,
        title
    )
}

fn select_lifecycle_record(records: &[TaskRecord]) -> Option<&TaskRecord> {
    let working_tasks: Vec<&TaskRecord> = records
        .iter()
        .filter(|record| record.working_copy && record.kind == BranchTaskKind::Task)
        .collect();
    if !working_tasks.is_empty() {
        return working_tasks
            .into_iter()
            .min_by(|left, right| record_key(left).cmp(&record_key(right)));
    }
    let working_archived: Vec<&TaskRecord> = records
        .iter()
        .filter(|record| record.working_copy && record.kind == BranchTaskKind::Archived)
        .collect();
    if !working_archived.is_empty() {
        return working_archived
            .into_iter()
            .min_by(|left, right| record_key(left).cmp(&record_key(right)));
    }
    records.iter().min_by(|left, right| {
        right
            .last_modified
            .cmp(&left.last_modified)
            .then_with(|| lifecycle_rank(right.kind).cmp(&lifecycle_rank(left.kind)))
            .then_with(|| record_key(left).cmp(&record_key(right)))
    })
}

fn select_task_record<'a>(
    records: impl Iterator<Item = &'a TaskRecord>,
    statuses: &[String],
) -> Option<&'a TaskRecord> {
    records
        .filter(|record| record.task.is_some())
        .min_by(|left, right| {
            let left_task = left.task.as_ref().expect("filtered task record");
            let right_task = right.task.as_ref().expect("filtered task record");
            let left_rank = status_rank(statuses, &left_task.status);
            let right_rank = status_rank(statuses, &right_task.status);
            right_rank
                .cmp(&left_rank)
                .then_with(|| right.working_copy.cmp(&left.working_copy))
                .then_with(|| right.last_modified.cmp(&left.last_modified))
                .then_with(|| record_key(left).cmp(&record_key(right)))
        })
}

fn resolve_records(
    records: &[TaskRecord],
    statuses: &[String],
    task_prefix: &str,
) -> (BTreeMap<String, BranchTask>, Vec<BranchTask>) {
    let groups = build_groups(records, task_prefix);
    let mut resolved: BTreeMap<String, BranchTask> = BTreeMap::new();
    let mut ordered: Vec<BranchTask> = Vec::new();
    for group in groups {
        let mut identities = group.identities;
        identities.sort_by(|left, right| {
            left.path
                .cmp(&right.path)
                .then_with(|| left.key.cmp(&right.key))
        });
        for identity in identities {
            let Some(lifecycle) = select_lifecycle_record(&identity.records) else {
                continue;
            };
            if !matches!(
                lifecycle.kind,
                BranchTaskKind::Task | BranchTaskKind::Archived
            ) {
                continue;
            }
            if lifecycle.kind == BranchTaskKind::Archived {
                continue;
            }
            let candidates = identity
                .records
                .iter()
                .filter(|record| record.kind == lifecycle.kind);
            let Some(selected) = select_task_record(candidates, statuses) else {
                continue;
            };
            let Some(task) = &selected.task else {
                continue;
            };
            let output = BranchTask {
                id: task.id.clone(),
                title: task.title.clone(),
                status: task.status.clone(),
                kind: lifecycle.kind,
                path: selected.path.clone(),
                source: selected.source.clone(),
                last_modified: selected.last_modified,
                created_date: task.created_date.clone(),
            };
            resolved.insert(
                format!("{}\0{}", group.canonical_id, identity.key),
                output.clone(),
            );
            ordered.push(output);
        }
    }
    (resolved, ordered)
}

/// Reads the raw task state records of one branch from its committed tree.
fn read_branch_records(
    root: &Path,
    backlog_dir: &str,
    source: &BranchSource,
    task_prefix: &str,
    cutoff_ms: Option<i64>,
) -> Vec<TaskRecord> {
    let arguments = vec![
        "ls-tree".to_string(),
        "-r".to_string(),
        "-z".to_string(),
        "--name-only".to_string(),
        source.commit.clone(),
        "--".to_string(),
        backlog_dir.to_string(),
    ];
    let Some(text) = git_output(root, &arguments) else {
        return Vec::new();
    };
    let prefix = format!("{backlog_dir}/");
    let last_modified = branch_last_modified_map(root, backlog_dir, &source.commit);
    let mut records = Vec::new();
    for path in text.split('\0').filter(|entry| !entry.is_empty()) {
        let relative = path.strip_prefix(&prefix).unwrap_or(path);
        let kind = if relative.starts_with("tasks/") {
            BranchTaskKind::Task
        } else if relative.starts_with("drafts/") {
            BranchTaskKind::Draft
        } else if relative.starts_with("archive/tasks/") || relative.starts_with("completed/") {
            BranchTaskKind::Archived
        } else {
            continue;
        };
        let Some(identity_id) = extract_configured_task_id(path, task_prefix) else {
            continue;
        };
        let mut modified = last_modified.get(path).copied().unwrap_or_default();
        if let Some(cutoff) = cutoff_ms {
            if modified < cutoff {
                modified = 0;
            }
        }
        let task = if matches!(kind, BranchTaskKind::Task | BranchTaskKind::Archived) {
            let blob_arguments = vec![
                "cat-file".to_string(),
                "blob".to_string(),
                format!("{}:{}", source.commit, path),
            ];
            git_output(root, &blob_arguments).and_then(|content| {
                parse_task(&content, None).ok().map(|task| TaskData {
                    id: task.id,
                    title: task.title,
                    status: task.status,
                    created_date: task.created_date,
                })
            })
        } else {
            None
        };
        let normalized_path = normalize_task_identity_path(
            &to_posix_path(path),
            backlog_dir,
            &identity_id,
            task_prefix,
        );
        records.push(TaskRecord {
            identity_id,
            kind,
            path: path.to_string(),
            normalized_path,
            branch: source.name.clone(),
            source: source.clone(),
            last_modified: modified,
            working_copy: false,
            task,
        });
    }
    records
}

/// Reads the task files of one branch from its committed tree, filtered by the
/// configured task prefix and the upstream task directories.
#[must_use]
pub fn read_branch_tasks(
    root: &Path,
    backlog_dir: &str,
    source: &BranchSource,
    task_prefix: &str,
) -> Vec<BranchTask> {
    read_branch_records(root, backlog_dir, source, task_prefix, None)
        .into_iter()
        .filter_map(|record| {
            let task = record.task?;
            Some(BranchTask {
                id: task.id,
                title: task.title,
                status: task.status,
                kind: record.kind,
                path: record.path,
                source: record.source,
                last_modified: record.last_modified,
                created_date: task.created_date,
            })
        })
        .collect()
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
