//! Due-date interpretation for milestones: the single validation message
//! and the normalization of stored, requested and renamed due dates.

use super::{DueDateChange, MilestoneError};
use crate::task::normalize_due_date_value;

fn due_date_error() -> MilestoneError {
    MilestoneError::Validation(
        "Due date must be a date in YYYY-MM-DD format (for example, 2026-08-10).".to_string(),
    )
}

/// Normalizes an optional due date requested when adding a milestone:
/// an absent or blank value means no due date.
pub(super) fn normalize_optional_due_date(
    due_date: Option<&str>,
) -> Result<Option<String>, MilestoneError> {
    Ok(match due_date {
        None => None,
        Some(value) if value.trim().is_empty() => None,
        Some(value) => Some(normalize_due_date_value(value).ok_or_else(due_date_error)?),
    })
}

/// Resolves the due date a rename asks for against the stored one.
pub(super) fn resolve_due_date_change(
    change: &DueDateChange,
    current: &Option<String>,
) -> Result<Option<String>, MilestoneError> {
    Ok(match change {
        DueDateChange::Keep => current.clone(),
        DueDateChange::Clear => None,
        DueDateChange::Set(value) => {
            Some(normalize_due_date_value(value).ok_or_else(due_date_error)?)
        }
    })
}

/// Interprets a stored `due_date` value: outer `None` hides the record
/// from listings (an unusable stored date), inner `None` means no date.
pub(super) fn stored_due_date(raw: Option<&str>) -> Option<Option<String>> {
    match raw {
        None => Some(None),
        Some(value) if value.trim().is_empty() => Some(None),
        Some(value) => normalize_due_date_value(value).map(Some),
    }
}
