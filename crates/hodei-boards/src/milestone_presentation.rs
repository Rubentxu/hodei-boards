//! Private presentation of milestone rename outcomes (HDB-272).
//!
//! The CLI, the local HTTP API and MCP used to rebuild the same
//! `RenameOutcome` branches independently. This presenter owns the
//! shared branch structure and literals exactly once; each adapter
//! keeps only the renderings that are its own:
//!
//! - the due-date display text: the CLI and the HTTP API pass the
//!   stored date unchanged, while MCP filters blank values and
//!   formats the date for display;
//! - the updated-task list text: the CLI and the HTTP API use the
//!   backlog task-id summary, while MCP uses its own list format.
//!
//! Presentation messages live here, in the composition crate, never
//! in the domain: `RenameOutcome` carries data only. The one text
//! the outcome already carries (`unchanged_message`) is returned
//! verbatim, as every adapter did before this presenter existed.

use hodei_boards_backlog::milestones::RenameOutcome;

/// Presents one rename outcome as the text every channel prints.
///
/// `due_date_display` is only consulted when the outcome reports a
/// due-date change: `Some(text)` renders `Due: {text}` and `None`
/// renders the cleared-date line, so each adapter maps its own
/// date rule onto this seam. `task_list_display` is the adapter's
/// rendering of the updated task ids, used when the outcome reports
/// that tasks were updated.
pub(crate) fn present_rename_outcome(
    outcome: &RenameOutcome,
    due_date_display: Option<String>,
    task_list_display: &str,
) -> String {
    if let Some(message) = &outcome.unchanged_message {
        return message.clone();
    }
    let mut lines: Vec<String> = Vec::new();
    if outcome.title_changed {
        lines.push(format!(
            "Renamed milestone \"{}\" ({}) → \"{}\" ({}).",
            outcome.previous_title, outcome.id, outcome.title, outcome.id
        ));
    }
    if outcome.due_date_changed {
        match &due_date_display {
            Some(due) => lines.push(format!("Due: {due}")),
            None => lines.push("Cleared milestone due date.".to_string()),
        }
    }
    if outcome.updated_tasks {
        let count = outcome.updated_task_ids.len();
        let plural = if count == 1 { "" } else { "s" };
        lines.push(format!(
            "Updated {count} local task{plural}: {task_list_display}"
        ));
    } else if outcome.title_changed {
        lines.push("Skipped updating tasks (updateTasks=false).".to_string());
    }
    if outcome.source_path != outcome.target_path {
        lines.push(format!(
            "Renamed milestone file: {} -> {}",
            outcome.source_path.display(),
            outcome.target_path.display()
        ));
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn outcome() -> RenameOutcome {
        RenameOutcome {
            previous_title: "Alpha".to_string(),
            title: "Alpha Prime".to_string(),
            id: "m-0".to_string(),
            title_changed: true,
            due_date_changed: false,
            due_date: None,
            updated_task_ids: vec!["TASK-1".to_string()],
            updated_tasks: true,
            source_path: PathBuf::from("/proj/backlog/milestones/m-0 - alpha.md"),
            target_path: PathBuf::from("/proj/backlog/milestones/m-0 - alpha-prime.md"),
            unchanged_message: None,
        }
    }

    #[test]
    fn unchanged_message_is_returned_verbatim() {
        let mut value = outcome();
        value.unchanged_message = Some("unchanged text".to_string());
        assert_eq!(
            present_rename_outcome(&value, None, "TASK-1"),
            "unchanged text"
        );
    }

    #[test]
    fn singular_update_with_new_path() {
        assert_eq!(
            present_rename_outcome(&outcome(), None, "TASK-1"),
            "Renamed milestone \"Alpha\" (m-0) → \"Alpha Prime\" (m-0).\n\
             Updated 1 local task: TASK-1\n\
             Renamed milestone file: /proj/backlog/milestones/m-0 - alpha.md -> \
             /proj/backlog/milestones/m-0 - alpha-prime.md"
        );
    }

    #[test]
    fn plural_and_zero_updates() {
        let mut value = outcome();
        value.updated_task_ids = vec!["TASK-2".to_string(), "TASK-3".to_string()];
        let text = present_rename_outcome(&value, None, "TASK-2, TASK-3");
        assert!(
            text.contains("Updated 2 local tasks: TASK-2, TASK-3"),
            "{text}"
        );

        let mut value = outcome();
        value.updated_task_ids = Vec::new();
        let text = present_rename_outcome(&value, None, "");
        assert!(text.contains("Updated 0 local tasks: "), "{text}");
    }

    #[test]
    fn skipped_line_only_when_title_changed_without_task_update() {
        let mut value = outcome();
        value.updated_tasks = false;
        value.updated_task_ids = Vec::new();
        let text = present_rename_outcome(&value, None, "");
        assert!(
            text.contains("Skipped updating tasks (updateTasks=false)."),
            "{text}"
        );

        let mut value = outcome();
        value.title_changed = false;
        value.updated_tasks = false;
        value.updated_task_ids = Vec::new();
        value.target_path = value.source_path.clone();
        value.due_date_changed = true;
        value.due_date = Some("2026-11-20".to_string());
        let text = present_rename_outcome(&value, Some("2026-11-20".to_string()), "");
        assert_eq!(text, "Due: 2026-11-20");
    }

    #[test]
    fn due_date_display_seam_preserves_adapter_renderings() {
        let mut value = outcome();
        value.due_date_changed = true;
        value.due_date = Some("2026-10-15".to_string());

        // Raw stored date (CLI/HTTP) and an MCP-formatted date both
        // pass through verbatim.
        let raw = present_rename_outcome(&value, value.due_date.clone(), "TASK-1");
        assert!(raw.contains("Due: 2026-10-15"), "{raw}");
        let formatted =
            present_rename_outcome(&value, Some("2026-10-15 08:30".to_string()), "TASK-1");
        assert!(formatted.contains("Due: 2026-10-15 08:30"), "{formatted}");

        // A blank stored date stays `Due: ` through the raw seam and
        // becomes the cleared line through the filtering seam.
        value.due_date = Some(String::new());
        let raw = present_rename_outcome(&value, value.due_date.clone(), "TASK-1");
        assert!(raw.contains("Due: \n"), "{raw}");
        let filtered = present_rename_outcome(&value, None, "TASK-1");
        assert!(
            filtered.contains("Cleared milestone due date."),
            "{filtered}"
        );
    }

    #[test]
    fn cleared_date_and_same_path_lines() {
        let mut value = outcome();
        value.due_date_changed = true;
        value.due_date = None;
        value.target_path = value.source_path.clone();
        let text = present_rename_outcome(&value, None, "TASK-1");
        assert_eq!(
            text,
            "Renamed milestone \"Alpha\" (m-0) → \"Alpha Prime\" (m-0).\n\
             Cleared milestone due date.\n\
             Updated 1 local task: TASK-1"
        );
    }

    #[test]
    fn no_changes_present_as_empty_text() {
        let mut value = outcome();
        value.title_changed = false;
        value.updated_tasks = false;
        value.updated_task_ids = Vec::new();
        value.target_path = value.source_path.clone();
        assert_eq!(present_rename_outcome(&value, None, ""), "");
    }
}
