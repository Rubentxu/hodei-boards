//! View projection (HDB-196): how the raw records of every source
//! resolve into the emitted task view — the lifecycle an identity
//! presents, the most progressed record wins, ties broken by the
//! upstream record key — and the direct read of one branch tree as
//! view tasks. Extracted verbatim from `branch_view`; records are
//! identified in [`super::identity`] and read in [`super::source`].

use std::collections::BTreeMap;
use std::path::Path;

use super::identity::{build_groups, to_posix_path, TaskRecord};
use super::source::read_branch_records;
use super::{BranchSource, BranchTask, BranchTaskKind};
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
pub(super) fn record_key(record: &TaskRecord) -> String {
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
pub(super) fn resolve_records(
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
