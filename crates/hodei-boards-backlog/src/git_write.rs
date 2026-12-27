//! Git write adapter with operation-scoped auto-commit.
//!
//! Commits are built on a temporary index that starts from HEAD and adds only
//! the index entries of the paths an operation touched. The repository's own
//! index is left untouched for every other path, so a peer's staged work stays
//! staged and out of this commit. Hooks run against the temporary index, the
//! commit is created with `commit-tree` and HEAD is moved with a
//! compare-and-swap `update-ref`, retrying when another writer moved HEAD.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::project::ProjectContext;

/// Suffix every commit-failure message carries to identify the applied change.
pub const COMMIT_FAILURE_SUFFIX: &str = "but committing the change failed:";

/// Failure of a Git write operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitWriteError {
    /// A Git command exited with a failure status.
    Command {
        /// Command arguments after the executable name.
        args: Vec<String>,
        /// Exit status reported by Git.
        exit_code: i32,
        /// Standard error text captured from Git.
        stderr: String,
    },
    /// The operation could not proceed for another reason.
    Message(String),
    /// An optional local commit-message convention (HDB-83) was
    /// violated or could not be configured safely.
    CommitConvention(String),
}

impl fmt::Display for GitWriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Command {
                args,
                exit_code,
                stderr,
            } => write!(
                f,
                "Git command failed (exit code {exit_code}): git {}\n{}",
                args.join(" "),
                stderr
            ),
            Self::Message(message) => f.write_str(message),
            Self::CommitConvention(reason) => write!(f, "commit convention violated: {reason}"),
        }
    }
}

impl std::error::Error for GitWriteError {}

/// A change already on disk whose commit failed.
///
/// The message names the effect that happened before the failure, so a client
/// can tell an applied change apart from one that never ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitFailure {
    change: String,
    reason: String,
}

impl CommitFailure {
    /// Builds the failure sentence for an applied change.
    #[must_use]
    pub fn new(change: impl Into<String>, error: impl fmt::Display) -> Self {
        Self {
            change: change.into(),
            reason: error.to_string(),
        }
    }

    /// Whether the named change was already persisted to disk.
    #[must_use]
    pub fn applied(&self) -> bool {
        true
    }
}

impl fmt::Display for CommitFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}, {} {}",
            self.change, COMMIT_FAILURE_SUFFIX, self.reason
        )
    }
}

impl std::error::Error for CommitFailure {}

/// Whether the project configuration requests auto-commit for this operation.
///
/// The filesystem-only mode always disables it, and a directory that is not a
/// Git repository has nothing to commit.
#[must_use]
pub fn auto_commit_enabled(project: &ProjectContext) -> bool {
    if project.config.filesystem_only == Some(true) {
        return false;
    }
    if project.config.auto_commit != Some(true) {
        return false;
    }
    repository_root(&project.root).is_some()
}

/// Repository root containing `project_root`, when Git metadata is available.
#[must_use]
pub fn repository_root(project_root: &Path) -> Option<PathBuf> {
    let output = Command::new("git")
        .args(["rev-parse", "--show-toplevel"])
        .current_dir(project_root)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let root = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if root.is_empty() {
        None
    } else {
        Some(PathBuf::from(root))
    }
}

fn run_git(
    repo_root: &Path,
    args: &[&str],
    env: Option<&[(&str, String)]>,
    stdin: Option<&str>,
    accepted: &[i32],
) -> Result<(String, String), GitWriteError> {
    let mut command = Command::new("git");
    command
        .args(args)
        .current_dir(repo_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(envs) = env {
        for (key, value) in envs {
            command.env(key, value);
        }
    }
    if stdin.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command.spawn().map_err(|error| {
        GitWriteError::Message(format!(
            "Git command failed: git {}\n{error}",
            args.join(" ")
        ))
    })?;
    if let Some(input) = stdin {
        if let Some(mut handle) = child.stdin.take() {
            handle.write_all(input.as_bytes()).map_err(|error| {
                GitWriteError::Message(format!(
                    "Git command failed: git {}\n{error}",
                    args.join(" ")
                ))
            })?;
        }
    }
    let output = child.wait_with_output().map_err(|error| {
        GitWriteError::Message(format!(
            "Git command failed: git {}\n{error}",
            args.join(" ")
        ))
    })?;
    let exit_code = output.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if !output.status.success() && !accepted.contains(&exit_code) {
        return Err(GitWriteError::Command {
            args: args.iter().map(|value| (*value).to_string()).collect(),
            exit_code,
            stderr,
        });
    }
    Ok((stdout, stderr))
}

/// Converts an absolute project path to a repository-relative slash path.
///
/// Paths that do not exist yet (or were just removed) resolve their nearest
/// existing parent folder and keep the remaining suffix as named, which is what
/// Git needs to stage additions and deletions.
fn relative_in_repo(repo_root: &Path, path: &Path) -> Option<String> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(path)
    };
    let canonical_root = fs::canonicalize(repo_root).unwrap_or_else(|_| repo_root.to_path_buf());
    let resolved = resolve_with_missing_suffix(&absolute)?;
    let relative = resolved.strip_prefix(&canonical_root).ok()?;
    let text = relative.to_string_lossy().replace('\\', "/");
    if text.is_empty() || text == "." {
        None
    } else {
        Some(text)
    }
}

fn resolve_with_missing_suffix(path: &Path) -> Option<PathBuf> {
    let mut suffix: Vec<std::ffi::OsString> = Vec::new();
    let mut current = path.to_path_buf();
    loop {
        if let Ok(canonical) = fs::canonicalize(&current) {
            let mut rebuilt = canonical;
            for part in suffix.iter().rev() {
                rebuilt.push(part);
            }
            return Some(rebuilt);
        }
        let name = current.file_name()?.to_os_string();
        suffix.push(name);
        current = current.parent()?.to_path_buf();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct IndexEntry {
    mode: String,
    object_id: String,
    stage: String,
}

/// Snapshot of the Git index entries that belong to one path.
///
/// Creation rollback compares the stored snapshot with the current index
/// before restoring the entries the path had before the operation, so a
/// staged entry owned by someone else is never discarded.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct IndexSnapshot(Vec<IndexEntry>);

fn parse_index_entries(output: &str) -> Vec<IndexEntry> {
    let mut entries = Vec::new();
    for record in output.split('\0').filter(|value| !value.is_empty()) {
        let Some(tab) = record.find('\t') else {
            continue;
        };
        let mut parts = record[..tab].split(' ');
        let (Some(mode), Some(object_id), Some(stage)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        if stage.parse::<u32>().is_err() {
            continue;
        }
        entries.push(IndexEntry {
            mode: mode.to_string(),
            object_id: object_id.to_string(),
            stage: stage.to_string(),
        });
    }
    entries
}

fn read_index_entries(
    repo_root: &Path,
    relative_path: &str,
    env: Option<&[(&str, String)]>,
) -> Result<Vec<IndexEntry>, GitWriteError> {
    let (stdout, _) = run_git(
        repo_root,
        &["ls-files", "-s", "-z", "--", relative_path],
        env,
        None,
        &[],
    )?;
    Ok(parse_index_entries(&stdout))
}

fn populate_temp_index(
    repo_root: &Path,
    env: &[(&str, String)],
    base_head: Option<&str>,
    entries: &BTreeMap<String, Vec<IndexEntry>>,
) -> Result<(), GitWriteError> {
    match base_head {
        Some(head) => {
            run_git(repo_root, &["read-tree", head], Some(env), None, &[])?;
        }
        None => {
            run_git(repo_root, &["read-tree", "--empty"], Some(env), None, &[])?;
        }
    }
    for (relative_path, selected) in entries {
        run_git(
            repo_root,
            &["update-index", "--force-remove", "--", relative_path],
            Some(env),
            None,
            &[],
        )?;
        if selected.is_empty() {
            continue;
        }
        let mut input = String::new();
        for entry in selected {
            input.push_str(&format!(
                "{} {} {}\t{}\0",
                entry.mode, entry.object_id, entry.stage, relative_path
            ));
        }
        run_git(
            repo_root,
            &["update-index", "-z", "--index-info"],
            Some(env),
            Some(&input),
            &[],
        )?;
    }
    Ok(())
}

fn restore_index_entries_if_matches(
    repo_root: &Path,
    relative_path: &str,
    expected: &[IndexEntry],
    restore: &[IndexEntry],
) -> Result<bool, GitWriteError> {
    let current = read_index_entries(repo_root, relative_path, None)?;
    if current != expected {
        return Ok(false);
    }
    if current == restore {
        return Ok(true);
    }
    let zero_length = expected
        .first()
        .or_else(|| restore.first())
        .map_or(40, |entry| entry.object_id.len());
    let zeros = "0".repeat(zero_length);
    let mut input = format!("0 {zeros}\t{relative_path}\0");
    for entry in restore {
        input.push_str(&format!(
            "{} {} {}\t{}\0",
            entry.mode, entry.object_id, entry.stage, relative_path
        ));
    }
    run_git(
        repo_root,
        &["update-index", "-z", "--index-info"],
        None,
        Some(&input),
        &[],
    )?;
    Ok(true)
}

fn resolve_head(repo_root: &Path) -> Result<Option<String>, GitWriteError> {
    match run_git(
        repo_root,
        &["rev-parse", "--verify", "HEAD"],
        None,
        None,
        &[128],
    ) {
        Ok((stdout, _)) => {
            let value = stdout.trim().to_string();
            Ok(if value.is_empty() { None } else { Some(value) })
        }
        Err(_) => Ok(None),
    }
}

fn assert_no_operation_in_progress(repo_root: &Path) -> Result<(), GitWriteError> {
    const MARKERS: [(&str, &str); 5] = [
        ("MERGE_HEAD", "merge"),
        ("rebase-merge", "rebase"),
        ("rebase-apply", "rebase"),
        ("CHERRY_PICK_HEAD", "cherry-pick"),
        ("REVERT_HEAD", "revert"),
    ];
    for (file, name) in MARKERS {
        let (stdout, _) = run_git(
            repo_root,
            &["rev-parse", "--git-path", file],
            None,
            None,
            &[],
        )?;
        let configured = stdout.trim();
        if configured.is_empty() {
            continue;
        }
        let marker = Path::new(configured);
        let marker_path = if marker.is_absolute() {
            marker.to_path_buf()
        } else {
            repo_root.join(marker)
        };
        if fs::symlink_metadata(&marker_path).is_ok() {
            return Err(GitWriteError::Message(format!(
                "Cannot auto-commit selected files while a Git {name} is in progress"
            )));
        }
    }
    Ok(())
}

fn should_sign(repo_root: &Path) -> Result<bool, GitWriteError> {
    let (stdout, _) = run_git(
        repo_root,
        &["config", "--bool", "--get", "commit.gpgSign"],
        None,
        None,
        &[1],
    )?;
    Ok(stdout.trim() == "true")
}

fn run_commit_hook(
    repo_root: &Path,
    hook: &str,
    args: &[&str],
    env: &[(&str, String)],
) -> Result<(), GitWriteError> {
    let mut hook_env: Vec<(&str, String)> = env.to_vec();
    hook_env.push(("GIT_EDITOR", ":".to_string()));
    let mut command_args: Vec<String> = vec![
        "hook".to_string(),
        "run".to_string(),
        "--ignore-missing".to_string(),
        hook.to_string(),
    ];
    if !args.is_empty() {
        command_args.push("--".to_string());
        command_args.extend(args.iter().map(|value| (*value).to_string()));
    }
    let borrowed: Vec<&str> = command_args.iter().map(String::as_str).collect();
    match run_git(repo_root, &borrowed, Some(&hook_env), None, &[]) {
        Ok(_) => Ok(()),
        Err(GitWriteError::Command { stderr, .. }) if stderr.contains("is not a git command") => {
            run_legacy_hook(repo_root, hook, args, &hook_env)
        }
        Err(error) => Err(error),
    }
}

fn run_legacy_hook(
    repo_root: &Path,
    hook: &str,
    args: &[&str],
    env: &[(&str, String)],
) -> Result<(), GitWriteError> {
    let (stdout, _) = run_git(
        repo_root,
        &["rev-parse", "--git-path", &format!("hooks/{hook}")],
        None,
        None,
        &[],
    )?;
    let configured = stdout.trim();
    if configured.is_empty() {
        return Ok(());
    }
    let path = Path::new(configured);
    let hook_path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        repo_root.join(path)
    };
    let Ok(metadata) = fs::metadata(&hook_path) else {
        return Ok(());
    };
    if !metadata.is_file() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Ok(());
        }
    }
    let mut command = Command::new(&hook_path);
    command
        .args(args)
        .current_dir(repo_root)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .stdin(Stdio::null());
    for (key, value) in env {
        command.env(key, value);
    }
    let output = command.output().map_err(|error| {
        GitWriteError::Message(format!("Git command failed: hook {hook}\n{error}"))
    })?;
    if !output.status.success() {
        return Err(GitWriteError::Command {
            args: vec![hook.to_string()],
            exit_code: output.status.code().unwrap_or(-1),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        });
    }
    Ok(())
}

fn temp_index_dir() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let sequence = COUNTER.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!(
        "hodei-boards-git-commit-{}-{nanos}-{sequence}",
        std::process::id()
    ))
}

/// Stages one path the way the oracle's `addFile` does: `git add <path>`.
pub fn stage_add_file(project: &ProjectContext, path: &Path) -> Result<(), GitWriteError> {
    let Some(repo_root) = repository_root(&project.root) else {
        return Ok(());
    };
    let Some(relative) = relative_in_repo(&repo_root, path) else {
        return Err(GitWriteError::Message(format!(
            "Cannot commit {}: the path cannot be addressed in repository {}.",
            path.display(),
            repo_root.display()
        )));
    };
    run_git(&repo_root, &["add", &relative], None, None, &[])?;
    Ok(())
}

/// Stages each changed path, skipping a missing path the index does not track.
///
/// Mirrors the oracle's `stageChangedPath`, which uses plain `git add` for each
/// path a multi-file operation touched.
pub fn stage_changed_paths(
    project: &ProjectContext,
    paths: &[PathBuf],
) -> Result<(), GitWriteError> {
    let Some(repo_root) = repository_root(&project.root) else {
        return Ok(());
    };
    for path in paths {
        let Some(relative) = relative_in_repo(&repo_root, path) else {
            return Err(GitWriteError::Message(format!(
                "Cannot commit {}: the path cannot be addressed in repository {}.",
                path.display(),
                repo_root.display()
            )));
        };
        if !path.exists() && read_index_entries(&repo_root, &relative, None)?.is_empty() {
            continue;
        }
        run_git(&repo_root, &["add", &relative], None, None, &[])?;
    }
    Ok(())
}

/// Stages a moved record: the old path is only removed when the index tracks
/// it, and the new path is always added.
pub fn stage_file_move(
    project: &ProjectContext,
    from: &Path,
    to: &Path,
) -> Result<(), GitWriteError> {
    let Some(repo_root) = repository_root(&project.root) else {
        return Ok(());
    };
    let Some(old_relative) = relative_in_repo(&repo_root, from) else {
        return Err(GitWriteError::Message(format!(
            "Cannot commit {}: the path cannot be addressed in repository {}.",
            from.display(),
            repo_root.display()
        )));
    };
    let Some(new_relative) = relative_in_repo(&repo_root, to) else {
        return Err(GitWriteError::Message(format!(
            "Cannot commit {}: the path cannot be addressed in repository {}.",
            to.display(),
            repo_root.display()
        )));
    };
    let tracked = !read_index_entries(&repo_root, &old_relative, None)?.is_empty();
    if tracked {
        run_git(
            &repo_root,
            &["add", "--all", "--", &old_relative],
            None,
            None,
            &[],
        )?;
    }
    run_git(&repo_root, &["add", "--", &new_relative], None, None, &[])?;
    Ok(())
}

/// Commits only the given paths, keeping every other staged or unstaged path
/// out of the commit and preserving the repository index entries it did not own.
pub fn commit_files(
    project: &ProjectContext,
    message: &str,
    paths: &[PathBuf],
) -> Result<(), GitWriteError> {
    let Some(repo_root) = repository_root(&project.root) else {
        return Ok(());
    };
    let bypass_hooks = project.config.bypass_git_hooks == Some(true);
    let prefix = crate::mutate::task_prefix(&project.config);
    commit_files_in_repo(&repo_root, message, paths, bypass_hooks, true, &prefix)
}

/// Hosted-profile commit (HDB-33 / HST-05): identical path-scoped
/// commit, but no repository hook ever runs — not `pre-commit`,
/// `prepare-commit-msg`, `commit-msg` or `post-commit` — because
/// hook files inside a tenant checkout are untrusted content.
/// The local profile keeps the observed hook behaviour through
/// [`commit_files`]. The optional trailer convention (HDB-83) is a
/// local-profile rule: hosted commits neither run hooks nor apply
/// it, because its configuration lives in the tenant checkout.
pub fn commit_files_hosted(
    project: &ProjectContext,
    message: &str,
    paths: &[PathBuf],
) -> Result<(), GitWriteError> {
    let Some(repo_root) = repository_root(&project.root) else {
        return Ok(());
    };
    let prefix = crate::mutate::task_prefix(&project.config);
    commit_files_in_repo(&repo_root, message, paths, true, false, &prefix)
}

fn commit_files_in_repo(
    repo_root: &Path,
    message: &str,
    paths: &[PathBuf],
    bypass_hooks: bool,
    run_hooks: bool,
    task_prefix: &str,
) -> Result<(), GitWriteError> {
    let mut relative_paths: Vec<String> = Vec::new();
    for path in paths {
        let Some(relative) = relative_in_repo(repo_root, path) else {
            return Err(GitWriteError::Message(format!(
                "Cannot commit {}: the path cannot be addressed in repository {}.",
                path.display(),
                repo_root.display()
            )));
        };
        if !relative.is_empty() && !relative_paths.contains(&relative) {
            relative_paths.push(relative);
        }
    }
    if relative_paths.is_empty() {
        return Ok(());
    }
    let mut diff_args: Vec<&str> = vec!["diff", "--name-only", "--cached", "--"];
    diff_args.extend(relative_paths.iter().map(String::as_str));
    let (staged, _) = run_git(repo_root, &diff_args, None, None, &[])?;
    if staged.trim().is_empty() {
        return Ok(());
    }

    assert_no_operation_in_progress(repo_root)?;

    let mut owned_entries: BTreeMap<String, Vec<IndexEntry>> = BTreeMap::new();
    for relative in &relative_paths {
        owned_entries.insert(
            relative.clone(),
            read_index_entries(repo_root, relative, None)?,
        );
    }
    let mut commit_entries = owned_entries.clone();
    // HDB-83: task candidates for the optional Task-Id trailer come
    // from the committed task-file paths themselves.
    let trailer_candidates: Vec<String> = relative_paths
        .iter()
        .filter_map(|relative| crate::git_commit_msg::task_id_from_path(task_prefix, relative))
        .collect();

    let temporary = temp_index_dir();
    fs::create_dir_all(&temporary).map_err(|error| {
        GitWriteError::Message(format!(
            "Cannot create temporary Git index {}: {error}",
            temporary.display()
        ))
    })?;
    let temp_index = temporary.join("index");
    let message_path = temporary.join("message");
    let index_env: Vec<(&str, String)> =
        vec![("GIT_INDEX_FILE", temp_index.to_string_lossy().to_string())];

    let result = (|| -> Result<(), GitWriteError> {
        let sign = should_sign(repo_root)?;
        let mut base_head = resolve_head(repo_root)?;
        populate_temp_index(repo_root, &index_env, base_head.as_deref(), &commit_entries)?;
        fs::write(&message_path, format!("{message}\n")).map_err(|error| {
            GitWriteError::Message(format!(
                "Cannot write commit message {}: {error}",
                message_path.display()
            ))
        })?;
        if run_hooks && !bypass_hooks {
            run_commit_hook(repo_root, "pre-commit", &[], &index_env)?;
        }
        for relative in &relative_paths {
            let entries = read_index_entries(repo_root, relative, Some(&index_env))?;
            commit_entries.insert(relative.clone(), entries);
        }
        let message_arg = message_path.to_string_lossy().to_string();
        if run_hooks {
            run_commit_hook(
                repo_root,
                "prepare-commit-msg",
                &[&message_arg, "message"],
                &index_env,
            )?;
        }
        // HDB-83: the authority revalidates the optional trailer
        // convention after prepare-commit-msg (so a previous hook's
        // edits and veto are preserved) and before commit-msg sees
        // the finished message. This runs even when bypass_git_hooks
        // skips the client hooks: a mandatory rule is never enforced
        // by the client hook alone. The hosted profile passes
        // run_hooks=false and never applies it. Without opt-in the
        // message file is not even read back.
        if run_hooks {
            let mode = crate::git_commit_msg::resolve_commit_trailer_mode(repo_root)?;
            if mode != crate::git_commit_msg::CommitTrailerMode::Off {
                let current = fs::read_to_string(&message_path).map_err(|error| {
                    GitWriteError::Message(format!(
                        "Cannot read prepared commit message {}: {error}",
                        message_path.display()
                    ))
                })?;
                let updated = crate::git_commit_msg::apply_commit_conventions(
                    &current,
                    mode,
                    &trailer_candidates,
                )?;
                if updated != current {
                    fs::write(&message_path, &updated).map_err(|error| {
                        GitWriteError::Message(format!(
                            "Cannot write commit message {}: {error}",
                            message_path.display()
                        ))
                    })?;
                }
            }
        }
        if run_hooks && !bypass_hooks {
            run_commit_hook(repo_root, "commit-msg", &[&message_arg], &index_env)?;
        }
        let mut last_head_error: Option<GitWriteError> = None;
        for _attempt in 1..=3 {
            assert_no_operation_in_progress(repo_root)?;
            base_head = resolve_head(repo_root)?;
            populate_temp_index(repo_root, &index_env, base_head.as_deref(), &commit_entries)?;
            let (tree_output, _) =
                run_git(repo_root, &["write-tree"], Some(&index_env), None, &[])?;
            let tree_id = tree_output.trim().to_string();
            if let Some(head) = base_head.as_deref() {
                let base_tree_ref = format!("{head}^{{tree}}");
                let (base_tree, _) =
                    run_git(repo_root, &["rev-parse", &base_tree_ref], None, None, &[])?;
                if tree_id == base_tree.trim() {
                    return Err(GitWriteError::Message(
                        "No staged changes to commit for the selected paths".to_string(),
                    ));
                }
            }
            let mut commit_args: Vec<String> = vec!["commit-tree".to_string()];
            if sign {
                commit_args.push("-S".to_string());
            }
            commit_args.push(tree_id);
            if let Some(head) = base_head.as_deref() {
                commit_args.push("-p".to_string());
                commit_args.push(head.to_string());
            }
            commit_args.push("-F".to_string());
            commit_args.push(message_arg.clone());
            let borrowed: Vec<&str> = commit_args.iter().map(String::as_str).collect();
            let (commit_output, _) = run_git(repo_root, &borrowed, Some(&index_env), None, &[])?;
            let commit_id = commit_output.trim().to_string();

            for relative in &relative_paths {
                let expected = owned_entries.get(relative).cloned().unwrap_or_default();
                let restore = commit_entries.get(relative).cloned().unwrap_or_default();
                let reconciled =
                    restore_index_entries_if_matches(repo_root, relative, &expected, &restore)?;
                if !reconciled {
                    return Err(GitWriteError::Message(format!(
                        "Git index changed before the selected commit could be finalized: {relative}"
                    )));
                }
            }
            owned_entries = commit_entries.clone();

            let subject = message.lines().next().unwrap_or(message);
            let reference_note = format!("commit: {subject}");
            let old = base_head.clone().unwrap_or_default();
            let update = run_git(
                repo_root,
                &[
                    "update-ref",
                    "-m",
                    &reference_note,
                    "HEAD",
                    &commit_id,
                    &old,
                ],
                None,
                None,
                &[],
            );
            match update {
                Ok(_) => {
                    if run_hooks {
                        let _ = run_commit_hook(repo_root, "post-commit", &[], &[]);
                        // HDB-80: register this Boards-emitted commit
                        // directly, keyed by the same commit identity
                        // the post-commit event reconciles to, so both
                        // provenances converge on one link. Best
                        // effort by design: the commit already landed,
                        // and the hook event plus a later
                        // `hooks reconcile` recover the link if this
                        // local write fails. Recording writes only
                        // the local registry; it runs no Git command
                        // that could re-enter the hooks.
                        let _ = crate::git_events::record_boards_commit(
                            repo_root,
                            &commit_id,
                            Some(message),
                        );
                    }
                    return Ok(());
                }
                Err(error) => {
                    last_head_error = Some(error);
                    if resolve_head(repo_root)? == base_head {
                        return Err(last_head_error.take().unwrap());
                    }
                }
            }
        }
        Err(GitWriteError::Message(format!(
            "Git HEAD kept changing while committing selected paths: {}",
            last_head_error
                .map(|error| error.to_string())
                .unwrap_or_default()
        )))
    })();

    let _ = fs::remove_dir_all(&temporary);
    result
}

/// Number of staging attempts an operation makes before it gives up.
const STAGING_ATTEMPTS: u32 = 3;

/// Backoff between staging attempts: 100 ms after the first failure and
/// 200 ms after the second.
fn staging_backoff(attempt: u32) -> Duration {
    Duration::from_millis(100 * 2u64.pow(attempt.saturating_sub(1)))
}

/// Hash of a working file as Git would store it.
///
/// Mirrors the oracle's `hashFile`: the value is the one `git add` would
/// stage, so a concurrent change in the file is visible before the commit.
fn hash_working_file(
    repo_root: &Path,
    relative_path: &str,
) -> Result<Option<String>, GitWriteError> {
    let path_argument = format!("--path={relative_path}");
    let output = Command::new("git")
        .args(["hash-object", path_argument.as_str(), "--", relative_path])
        .current_dir(repo_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .map_err(|error| {
            GitWriteError::Message(format!(
                "Git command failed: git hash-object --path={relative_path} -- {relative_path}\n{error}"
            ))
        })?;
    if !output.status.success() {
        return Ok(None);
    }
    let value = String::from_utf8_lossy(&output.stdout).trim().to_string();
    Ok(if value.is_empty() { None } else { Some(value) })
}

/// Stages one path and commits it, recording the index entries it staged.
///
/// The index entries are handed back so the caller can tell whether the index
/// still belongs to this operation before it retries.
fn stage_once_and_commit(
    project: &ProjectContext,
    repo_root: &Path,
    message: &str,
    path: &Path,
    relative: &str,
    expected_index_entries: &mut Vec<IndexEntry>,
    on_staged: &mut dyn FnMut(&[IndexEntry]),
) -> Result<(), GitWriteError> {
    run_git(repo_root, &["add", relative], None, None, &[])?;
    *expected_index_entries = read_index_entries(repo_root, relative, None)?;
    on_staged(expected_index_entries);
    let prefix = crate::mutate::task_prefix(&project.config);
    commit_files_in_repo(
        repo_root,
        message,
        &[path.to_path_buf()],
        project.config.bypass_git_hooks == Some(true),
        true,
        &prefix,
    )
}

/// Decides what a changed working file means for the current attempt.
///
/// The oracle keeps the previous error when the operation already failed and
/// otherwise reports that the file changed before it could be committed.
fn changed_working_file_error(last_error: Option<GitWriteError>, path: &Path) -> GitWriteError {
    last_error.unwrap_or_else(|| {
        GitWriteError::Message(format!(
            "Task file changed before it could be committed: {}",
            path.display()
        ))
    })
}

/// Stages a task file and commits it, retrying the way the oracle does.
///
/// The oracle's `addAndCommitTaskFile` records the hash of the working file
/// before the first attempt and refuses to go on once that hash changes, so a
/// concurrent writer is never committed under this operation's name. Before it
/// retries it also checks that the index still holds the entries this
/// operation staged, and it gives up after three attempts.
pub fn add_and_commit_task_file(
    project: &ProjectContext,
    message: &str,
    path: &Path,
) -> Result<(), GitWriteError> {
    add_and_commit_task_file_with_staged(project, message, path, |_| {})
}

/// Stages a task file and commits it, reporting the index entries each
/// successful git add produced.
///
/// The callback mirrors the oracle's onStaged hook in addAndCommitTaskFile:
/// creation rollback records those entries so it can restore the index only
/// while it still owns them.
pub fn add_and_commit_task_file_with_staged(
    project: &ProjectContext,
    message: &str,
    path: &Path,
    mut on_staged: impl FnMut(IndexSnapshot),
) -> Result<(), GitWriteError> {
    let Some(repo_root) = repository_root(&project.root) else {
        return Ok(());
    };
    let Some(relative) = relative_in_repo(&repo_root, path) else {
        return Err(GitWriteError::Message(format!(
            "Cannot commit {}: the path cannot be addressed in repository {}.",
            path.display(),
            repo_root.display()
        )));
    };
    let expected_working_hash = hash_working_file(&repo_root, &relative)?;
    let mut expected_index_entries = read_index_entries(&repo_root, &relative, None)?;
    let mut last_error: Option<GitWriteError> = None;

    for attempt in 1..=STAGING_ATTEMPTS {
        if hash_working_file(&repo_root, &relative)? != expected_working_hash {
            return Err(changed_working_file_error(last_error, path));
        }
        let mut report_staged = |entries: &[IndexEntry]| {
            on_staged(IndexSnapshot(entries.to_vec()));
        };
        match stage_once_and_commit(
            project,
            &repo_root,
            message,
            path,
            &relative,
            &mut expected_index_entries,
            &mut report_staged,
        ) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last_error = Some(error);
                if attempt == STAGING_ATTEMPTS {
                    break;
                }
                let working_owned =
                    hash_working_file(&repo_root, &relative)? == expected_working_hash;
                let index_owned =
                    read_index_entries(&repo_root, &relative, None)? == expected_index_entries;
                if !working_owned || !index_owned {
                    return Err(last_error.unwrap());
                }
                std::thread::sleep(staging_backoff(attempt));
            }
        }
    }
    Err(GitWriteError::Message(format!(
        "Git operation 'commit task file {}' failed after {} attempts: {}",
        path.display(),
        STAGING_ATTEMPTS,
        last_error
            .map(|error| error.to_string())
            .unwrap_or_default()
    )))
}

/// Reads the current index entries for one path.
///
/// Mirrors the oracle's getIndexEntries: an empty snapshot when the path has
/// no index entries (or the project is not a Git repository).
pub fn read_index_snapshot(
    project: &ProjectContext,
    path: &Path,
) -> Result<IndexSnapshot, GitWriteError> {
    let Some(repo_root) = repository_root(&project.root) else {
        return Ok(IndexSnapshot::default());
    };
    let Some(relative) = relative_in_repo(&repo_root, path) else {
        return Err(GitWriteError::Message(format!(
            "Cannot read the Git index for {}: the path cannot be addressed in repository {}.",
            path.display(),
            repo_root.display()
        )));
    };
    Ok(IndexSnapshot(read_index_entries(
        &repo_root, &relative, None,
    )?))
}

/// Restores a path's index entries only while the index still matches the
/// snapshot the operation itself staged.
///
/// Returns false when the current entries differ from expected: the index is
/// no longer owned by the operation and is left untouched.
pub fn restore_index_snapshot_if_matches(
    project: &ProjectContext,
    path: &Path,
    expected: &IndexSnapshot,
    restore: &IndexSnapshot,
) -> Result<bool, GitWriteError> {
    let Some(repo_root) = repository_root(&project.root) else {
        return Ok(false);
    };
    let Some(relative) = relative_in_repo(&repo_root, path) else {
        return Ok(false);
    };
    restore_index_entries_if_matches(&repo_root, &relative, &expected.0, &restore.0)
}

/// Stages a new or modified record and commits only that path.
pub fn add_and_commit(
    project: &ProjectContext,
    message: &str,
    paths: &[PathBuf],
) -> Result<(), GitWriteError> {
    if repository_root(&project.root).is_none() {
        return Ok(());
    }
    stage_changed_paths(project, paths)?;
    commit_files(project, message, paths)
}

/// Stages a moved record and commits the old, new and additional changed paths.
pub fn commit_written_file(
    project: &ProjectContext,
    message: &str,
    previous: Option<&Path>,
    new_path: &Path,
    also_changed: &[PathBuf],
) -> Result<(), GitWriteError> {
    if repository_root(&project.root).is_none() {
        return Ok(());
    }
    for changed in also_changed {
        stage_removed_aware(project, changed)?;
    }
    let mut commit_paths: Vec<PathBuf> = Vec::new();
    if let Some(previous_path) = previous {
        stage_file_move(project, previous_path, new_path)?;
        commit_paths.push(previous_path.to_path_buf());
    } else {
        stage_removed_aware(project, new_path)?;
    }
    commit_paths.push(new_path.to_path_buf());
    commit_paths.extend(also_changed.iter().cloned());
    commit_files(project, message, &commit_paths)
}

/// Removes a path just staged by a failed create from the repository index.
///
/// Used when a created record is rolled back, so an aborted create leaves no
/// staged entry behind for a path that no longer exists.
pub fn untrack_path(project: &ProjectContext, path: &Path) -> Result<(), GitWriteError> {
    let Some(repo_root) = repository_root(&project.root) else {
        return Ok(());
    };
    let Some(relative) = relative_in_repo(&repo_root, path) else {
        return Ok(());
    };
    if read_index_entries(&repo_root, &relative, None)?.is_empty() {
        return Ok(());
    }
    run_git(
        &repo_root,
        &["update-index", "--force-remove", "--", &relative],
        None,
        None,
        &[],
    )?;
    Ok(())
}

fn stage_removed_aware(project: &ProjectContext, path: &Path) -> Result<(), GitWriteError> {
    stage_changed_paths(project, &[path.to_path_buf()])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_working_file_reports_the_oracle_message() {
        let error = changed_working_file_error(None, Path::new("backlog/tasks/task-1 - A.md"));
        assert_eq!(
            error.to_string(),
            "Task file changed before it could be committed: backlog/tasks/task-1 - A.md"
        );
    }

    #[test]
    fn changed_working_file_keeps_the_previous_error() {
        let previous = GitWriteError::Message("Git command failed".to_string());
        let error = changed_working_file_error(Some(previous.clone()), Path::new("task.md"));
        assert_eq!(error, previous);
    }

    #[test]
    fn staging_backoff_grows_like_the_oracle() {
        assert_eq!(staging_backoff(1), Duration::from_millis(100));
        assert_eq!(staging_backoff(2), Duration::from_millis(200));
    }
}
