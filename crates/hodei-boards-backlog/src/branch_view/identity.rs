//! Task identification (HDB-196): the identifier a task file claims
//! from its filename under the configured prefix, path normalization
//! onto the canonical identity path, stored creation dates, and the
//! grouping of records into identities (renamed copies that share a
//! creation second collapse into one). Extracted verbatim from
//! `branch_view`; branch reads live in [`super::source`] and the
//! view projection in [`super::projection`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use crate::task::{canonical_task_id, compare_task_ids, extract_any_prefix, task_ids_equal};

use super::{BranchSource, BranchTaskKind};
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TaskData {
    pub(super) id: String,
    pub(super) title: String,
    pub(super) status: String,
    pub(super) created_date: String,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct TaskRecord {
    pub(super) identity_id: String,
    pub(super) kind: BranchTaskKind,
    pub(super) path: String,
    pub(super) normalized_path: String,
    pub(super) branch: String,
    pub(super) source: BranchSource,
    pub(super) last_modified: i64,
    pub(super) working_copy: bool,
    pub(super) task: Option<TaskData>,
}
#[derive(Debug, Clone)]
pub(super) struct Identity {
    pub(super) key: String,
    pub(super) path: String,
    pub(super) records: Vec<TaskRecord>,
}
#[derive(Debug, Clone)]
pub(super) struct IdentityGroup {
    pub(super) canonical_id: String,
    pub(super) identities: Vec<Identity>,
}
pub(super) fn to_posix_path(path: &str) -> String {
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
pub(super) fn extract_configured_task_id(path: &str, prefix: &str) -> Option<String> {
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
pub(super) fn normalize_task_identity_path(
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
pub(super) fn normalize_record_path(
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
pub(super) fn build_groups(records: &[TaskRecord], task_prefix: &str) -> Vec<IdentityGroup> {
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
