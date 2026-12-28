//! Reading of project and task files for authorized context
//! assembly (HDB-187 split): exact task bytes, file revisions,
//! git revision, project/source identifiers and task citations.
//! This submodule only reads; it never presents and never builds
//! a capsule.

use std::fs;
use std::path::Path;
use std::process::Command;

use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{sha256_hex, ContextCitation};

use super::TaskContextError;

pub(super) fn read_task_bytes(task: &Task) -> Result<Vec<u8>, TaskContextError> {
    if let Some(path) = &task.file_path {
        return fs::read(path).map_err(|error| TaskContextError::Io(error.to_string()));
    }
    Ok(task.raw_content.as_bytes().to_vec())
}

pub(super) fn file_revision(task: &Task) -> String {
    match read_task_bytes(task) {
        Ok(bytes) => format!("sha256:{}", sha256_hex(&bytes)),
        Err(_) => "sha256:unknown".to_string(),
    }
}

/// Derives the local source identifier from the project configuration.
#[must_use]
pub fn default_source_id(project: &ProjectContext) -> String {
    let raw = project.config.project_name.trim();
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let cleaned = cleaned.trim_matches('-').to_string();
    if cleaned.is_empty()
        || !cleaned
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_alphanumeric())
    {
        "local".to_string()
    } else {
        cleaned
    }
}

/// Derives the local project identifier for the project HRN, when bound.
#[must_use]
pub fn project_identifier(project: &ProjectContext) -> Option<String> {
    let raw = project.config.project_name.trim();
    if raw.is_empty() {
        return None;
    }
    let cleaned: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '~' | '-') {
                ch
            } else {
                '-'
            }
        })
        .collect();
    if cleaned.is_empty() || cleaned == "." || cleaned == ".." {
        None
    } else {
        Some(cleaned)
    }
}

pub(super) fn git_head_and_dirty(root: &Path) -> (Option<String>, Option<bool>) {
    let rev = match Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD"])
        .output()
    {
        Ok(output) if output.status.success() => output,
        _ => return (None, None),
    };
    let sha = String::from_utf8_lossy(&rev.stdout).trim().to_string();
    if sha.is_empty() {
        return (None, None);
    }
    let dirty = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| !output.stdout.is_empty());
    (Some(sha), dirty)
}

pub(super) fn citations_from_task(task: &Task) -> Vec<ContextCitation> {
    let mut citations = Vec::new();
    for reference in &task.references {
        citations.push(ContextCitation {
            kind: "reference".to_string(),
            locator: reference.clone(),
        });
    }
    for documentation in &task.documentation {
        citations.push(ContextCitation {
            kind: "documentation".to_string(),
            locator: documentation.clone(),
        });
    }
    citations
}

/// Collects citations from task references and documentation.
#[must_use]
pub fn task_citations(task: &Task) -> Vec<ContextCitation> {
    citations_from_task(task)
}

/// Computes the git HEAD and dirty flag for a repository root.
#[must_use]
pub fn repository_revision(root: &Path) -> (Option<String>, Option<bool>) {
    git_head_and_dirty(root)
}

/// Reads the exact bytes of one task file, falling back to parsed content.
#[must_use]
pub fn task_file_bytes(task: &Task) -> Vec<u8> {
    read_task_bytes(task).unwrap_or_else(|_| task.raw_content.as_bytes().to_vec())
}

/// Revision of the configuration file, or the absent marker.
#[must_use]
pub fn config_revision(project: &ProjectContext) -> String {
    fs::read(&project.config_path)
        .map(|bytes| format!("sha256:{}", sha256_hex(&bytes)))
        .unwrap_or_else(|_| "absent".to_string())
}
