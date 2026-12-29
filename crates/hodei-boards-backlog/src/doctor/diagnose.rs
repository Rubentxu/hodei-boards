//! Diagnostic traversal: reads the corpus and reports every finding
//! without writing anything. The finding rules live here; the corpus
//! reading they share stays in the facade.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use super::{
    archived_task_moves, duplicate_groups, frontmatter_id, markdown_files, project_relative,
    read_task_records, DoctorError, DoctorReport, DriftedDraft, DuplicateIdGroup,
    MissingDependency, SelfDependency, TaskRecord, UnreadableRecord,
};
use crate::project::ProjectContext;
use crate::task::canonical_task_id;

/// The prefix of the draft files of a project.
const DRAFT_FILE_PREFIX: &str = "draft-";

/// The identity a file name claims, canonicalized with its prefix.
fn filename_identity(file_name: &str) -> Option<String> {
    let head = file_name.split(" - ").next()?.trim();
    if head.is_empty() {
        return None;
    }
    Some(canonical_task_id(head, "draft"))
}

/// Groups the drafts that claim the same identity through their file name.
fn draft_duplicate_groups(identities: &[(String, String)]) -> Vec<DuplicateIdGroup> {
    let mut by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (_, path) in identities {
        let Some(file_name) = path.rsplit('/').next() else {
            continue;
        };
        if let Some(id) = filename_identity(file_name) {
            by_id.entry(id).or_default().push(file_name.to_string());
        }
    }
    let mut groups: Vec<DuplicateIdGroup> = by_id
        .into_iter()
        .filter(|(_, paths)| paths.len() > 1)
        .map(|(id, mut paths)| {
            paths.sort();
            DuplicateIdGroup { id, paths }
        })
        .collect();
    groups.sort_by(|left, right| left.id.cmp(&right.id));
    groups
}

/// Reads the identity of every document or decision file of one directory.
fn read_content_identities(
    project: &ProjectContext,
    directory: &Path,
    prefix_filter: Option<&str>,
    missing: &mut Vec<String>,
    unreadable: &mut Vec<UnreadableRecord>,
) -> Result<Vec<(String, String)>, DoctorError> {
    let mut identities = Vec::new();
    for path in markdown_files(directory)? {
        if let Some(prefix) = prefix_filter {
            let matches = path
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(prefix));
            if !matches {
                continue;
            }
        }
        let relative_path = project_relative(project, &path);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                unreadable.push(UnreadableRecord {
                    path: relative_path,
                    reason: error.to_string(),
                });
                continue;
            }
        };
        let Ok(text) = String::from_utf8(bytes) else {
            unreadable.push(UnreadableRecord {
                path: relative_path,
                reason: "the file is not valid UTF-8".to_string(),
            });
            continue;
        };
        match frontmatter_id(&text) {
            Some(id) => identities.push((id, relative_path)),
            None => missing.push(relative_path),
        }
    }
    Ok(identities)
}

/// Groups content identities that collide.
fn content_duplicate_groups(identities: &[(String, String)]) -> Vec<DuplicateIdGroup> {
    let mut by_id: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (id, path) in identities {
        by_id.entry(id.clone()).or_default().push(path.clone());
    }
    let mut groups: Vec<DuplicateIdGroup> = by_id
        .into_iter()
        .filter(|(_, paths)| paths.len() > 1)
        .map(|(id, mut paths)| {
            paths.sort();
            DuplicateIdGroup { id, paths }
        })
        .collect();
    groups.sort_by(|left, right| left.id.cmp(&right.id));
    groups
}

/// Finds the tasks that depend on themselves.
fn self_dependencies(records: &[TaskRecord], prefix: &str) -> Vec<SelfDependency> {
    let mut findings = Vec::new();
    for record in records {
        for dependency in &record.dependencies {
            if canonical_task_id(dependency, prefix) == record.canonical_id {
                findings.push(SelfDependency {
                    task_id: record.canonical_id.clone(),
                    dependency: dependency.clone(),
                });
            }
        }
    }
    findings
}

/// Finds task dependencies that do not resolve to any known task record.
fn missing_dependencies(records: &[TaskRecord], prefix: &str) -> Vec<MissingDependency> {
    let known: std::collections::BTreeSet<&str> = records
        .iter()
        .map(|record| record.canonical_id.as_str())
        .collect();
    let mut findings = Vec::new();
    for record in records {
        for dependency in &record.dependencies {
            let canonical = canonical_task_id(dependency, prefix);
            if canonical == record.canonical_id {
                // Self-dependencies are reported separately.
                continue;
            }
            if !known.contains(canonical.as_str()) {
                findings.push(MissingDependency {
                    task_id: record.canonical_id.clone(),
                    dependency: dependency.clone(),
                });
            }
        }
    }
    findings
}

/// Finds the dependency cycles of the task graph.
fn dependency_cycles(records: &[TaskRecord], prefix: &str) -> Vec<Vec<String>> {
    let known: Vec<String> = records
        .iter()
        .map(|record| record.canonical_id.clone())
        .collect();
    let mut graph: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for record in records {
        let mut targets = Vec::new();
        for dependency in &record.dependencies {
            let canonical = canonical_task_id(dependency, prefix);
            if canonical == record.canonical_id {
                // A task that depends on itself is reported as a
                // self-dependency, not as a cycle of the graph.
                continue;
            }
            if known.contains(&canonical) {
                targets.push(canonical);
            }
        }
        graph.insert(record.canonical_id.clone(), targets);
    }
    let mut cycles: Vec<Vec<String>> = Vec::new();
    let mut visited: Vec<String> = Vec::new();
    for start in graph.keys() {
        let mut path = Vec::new();
        find_cycle(start, &graph, &mut path, &mut visited, &mut cycles);
    }
    cycles.sort();
    cycles.dedup();
    cycles
}

/// Depth-first search for one cycle reachable from a node.
fn find_cycle(
    node: &str,
    graph: &BTreeMap<String, Vec<String>>,
    path: &mut Vec<String>,
    visited: &mut Vec<String>,
    cycles: &mut Vec<Vec<String>>,
) {
    if let Some(position) = path.iter().position(|entry| entry == node) {
        let mut cycle = path[position..].to_vec();
        cycle.push(node.to_string());
        cycles.push(cycle);
        return;
    }
    if visited.iter().any(|entry| entry == node) {
        return;
    }
    visited.push(node.to_string());
    path.push(node.to_string());
    if let Some(targets) = graph.get(node) {
        for target in targets {
            find_cycle(target, graph, path, visited, cycles);
        }
    }
    path.pop();
}

/// Reads the corpus and reports every finding, without writing anything.
///
/// # Errors
///
/// Returns the typed error when a directory of the corpus cannot be read.
pub fn diagnose(project: &ProjectContext) -> Result<DoctorReport, DoctorError> {
    let prefix = project.config.task_prefix.as_deref().unwrap_or("task");
    let mut report = DoctorReport::default();
    report.reserved_task_prefix = reserved_task_prefix(prefix);
    let records = read_task_records(project, prefix, &mut report)?;
    report.duplicate_tasks = duplicate_groups(&records, prefix);
    report.self_dependencies = self_dependencies(&records, prefix);
    report.dependency_cycles = dependency_cycles(&records, prefix);
    report.missing_dependencies = missing_dependencies(&records, prefix);

    let documents = read_content_identities(
        project,
        &project.backlog_path.join("docs"),
        None,
        &mut report.missing_document_ids,
        &mut report.unreadable_documents,
    )?;
    report.duplicate_documents = content_duplicate_groups(&documents);
    let decisions = read_content_identities(
        project,
        &project.backlog_path.join("decisions"),
        None,
        &mut report.missing_decision_ids,
        &mut report.unreadable_decisions,
    )?;
    report.duplicate_decisions = content_duplicate_groups(&decisions);
    let drafts = read_content_identities(
        project,
        &project.backlog_path.join("drafts"),
        Some(DRAFT_FILE_PREFIX),
        &mut Vec::new(),
        &mut report.unreadable_drafts,
    )?;
    report.duplicate_drafts = draft_duplicate_groups(&drafts);
    report.drifted_drafts = drifted_drafts(project)?;
    let (moves, blocked) = archived_task_moves(project, &records);
    report.archived_outside = moves;
    report.blocked_archived = blocked;
    Ok(report)
}

/// The draft files whose frontmatter identity disagrees with the file name.
fn drifted_drafts(project: &ProjectContext) -> Result<Vec<DriftedDraft>, DoctorError> {
    let mut drifted = Vec::new();
    let directory = project.backlog_path.join("drafts");
    for path in markdown_files(&directory)? {
        let relative_path = project_relative(project, &path);
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) => {
                return Err(DoctorError::Io {
                    path: relative_path,
                    message: error.to_string(),
                });
            }
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        let Some(frontmatter) = frontmatter_id(&text) else {
            continue;
        };
        let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !file_name.starts_with(DRAFT_FILE_PREFIX) {
            continue;
        }
        let Some(filename_id) = filename_identity(file_name) else {
            continue;
        };
        let frontmatter_id = canonical_task_id(&frontmatter, "draft");
        if frontmatter_id != filename_id {
            drifted.push(DriftedDraft {
                path: file_name.to_string(),
                frontmatter_id,
                filename_id,
            });
        }
    }
    Ok(drifted)
}

/// The task prefix that would collide with a reserved entity prefix.
fn reserved_task_prefix(prefix: &str) -> Option<String> {
    let normalized = prefix.trim().to_lowercase();
    if ["draft", "doc", "decision"].contains(&normalized.as_str()) {
        Some(prefix.trim().to_string())
    } else {
        None
    }
}
