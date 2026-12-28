//! Cleanup: selection of terminal records and their archiving, only
//! on explicit confirmation or an explicit identifier list. Nothing
//! here runs from the diagnostic traversal.

use super::{read_task_records, CleanupOutcome, CleanupRequest, DoctorError, DoctorReport};
use crate::lifecycle::{archive_task, find_task, LifecycleError};
use crate::project::ProjectContext;
use crate::task::{compare_task_ids, parse_task, Task};

/// Selects the terminal records that a cleanup would archive.
///
/// # Errors
///
/// Returns the typed error when the corpus cannot be read.
pub fn select_cleanup_candidates(
    project: &ProjectContext,
    age_days: u32,
) -> Result<Vec<Task>, DoctorError> {
    let mut report = DoctorReport::default();
    let records = read_task_records(project, "task", &mut report)?;
    let cutoff = cutoff_date(age_days);
    let mut candidates = Vec::new();
    for record in records {
        if record.archived {
            continue;
        }
        let Ok(task) = parse_task(&record.text, Some(&record.path)) else {
            continue;
        };
        if !crate::task::is_terminal_status(&task.status, &project.config) {
            continue;
        }
        if age_days > 0 {
            let stamp = task
                .updated_date
                .as_deref()
                .unwrap_or(task.created_date.as_str());
            if stamp.len() < 10 || &stamp[..10] >= cutoff.as_str() {
                continue;
            }
        }
        candidates.push(task);
    }
    candidates.sort_by(|left, right| compare_task_ids(&left.id, &right.id));
    Ok(candidates)
}

/// The UTC date of today minus the given number of days.
fn cutoff_date(age_days: u32) -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0);
    let days = (seconds / 86_400) as i64 - i64::from(age_days);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The civil date of a number of days since the Unix epoch.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let shifted = days + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let day_of_era = shifted - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    } as u32;
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

/// Archives the selected terminal records.
///
/// # Errors
///
/// Returns the typed error when the corpus cannot be locked or read.
pub fn cleanup(
    project: &ProjectContext,
    request: CleanupRequest,
) -> Result<CleanupOutcome, DoctorError> {
    let candidates = select_cleanup_candidates(project, request.age_days)?;
    let mut outcome = CleanupOutcome {
        candidates: candidates.iter().map(|task| task.id.clone()).collect(),
        ..CleanupOutcome::default()
    };
    if !request.confirmed || request.dry_run {
        outcome.cancelled = !request.confirmed;
        return Ok(outcome);
    }
    for task in candidates {
        match crate::lifecycle::archive_task(project, &task.id) {
            Ok(_) => outcome.archived.push(task.id.clone()),
            Err(error) => {
                let reason = error.to_string();
                if reason.contains("no longer") {
                    outcome.skipped.push((task.id.clone(), reason));
                } else {
                    outcome.failed.push((task.id.clone(), reason));
                }
            }
        }
    }
    Ok(outcome)
}

/// Archives the given terminal records that are still on the board.
///
/// # Errors
///
/// Returns the typed error when the corpus cannot be read.
pub fn archive_terminal_tasks(
    project: &ProjectContext,
    task_ids: &[String],
) -> Result<CleanupOutcome, DoctorError> {
    const LEFT_THE_BOARD: &str = "it is no longer on the board";
    let mut outcome = CleanupOutcome {
        candidates: task_ids.to_vec(),
        ..CleanupOutcome::default()
    };
    for requested in task_ids {
        match find_task(project, requested) {
            Ok(task) if task.archived => {
                outcome
                    .skipped
                    .push((requested.clone(), LEFT_THE_BOARD.to_string()));
            }
            Ok(task) if !crate::task::is_terminal_status(&task.status, &project.config) => {
                outcome.skipped.push((
                    requested.clone(),
                    format!("its status is now {}", task.status),
                ));
            }
            Ok(_) => match archive_task(project, requested) {
                Ok(_) => outcome.archived.push(requested.clone()),
                Err(
                    LifecycleError::TaskNotFound { .. } | LifecycleError::ArchivedReadOnly { .. },
                ) => {
                    outcome
                        .skipped
                        .push((requested.clone(), LEFT_THE_BOARD.to_string()));
                }
                Err(error) => outcome.failed.push((requested.clone(), error.to_string())),
            },
            Err(LifecycleError::TaskNotFound { .. }) => {
                outcome
                    .skipped
                    .push((requested.clone(), LEFT_THE_BOARD.to_string()));
            }
            Err(error) => outcome.failed.push((requested.clone(), error.to_string())),
        }
    }
    Ok(outcome)
}
