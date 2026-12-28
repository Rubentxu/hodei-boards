//! Temporary-index preparation and index-entry handling.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use super::{run_git, GitWriteError};

/// Converts an absolute project path to a repository-relative slash path.
///
/// Paths that do not exist yet (or were just removed) resolve their nearest
/// existing parent folder and keep the remaining suffix as named, which is what
/// Git needs to stage additions and deletions.
pub(super) fn relative_in_repo(repo_root: &Path, path: &Path) -> Option<String> {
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
pub(super) struct IndexEntry {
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
pub struct IndexSnapshot(pub(super) Vec<IndexEntry>);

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

pub(super) fn read_index_entries(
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

pub(super) fn populate_temp_index(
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

pub(super) fn restore_index_entries_if_matches(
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

pub(super) fn temp_index_dir() -> PathBuf {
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
