//! Plain-text rendering for tasks, task lists and graphs.

use std::path::Path;

use crate::config::BacklogConfig;
use crate::task::{is_terminal_status, section_tasks, task_ids_equal, Task};

use super::graph::{
    build_dependency_graph_data, build_dependency_tree, DependencyGraphData, GraphDirection,
    GraphNodeData,
};
use super::ordering::{default_task_prefix, direct_subtask_tasks};

fn graph_node_label(node: &GraphNodeData) -> String {
    if node.state != "resolved" {
        let reason = if node.state == "ambiguous" {
            "ambiguous task ID"
        } else {
            "unknown task ID"
        };
        return format!("{} - {reason}", node.id);
    }
    let state = if node.completed {
        "completed".to_string()
    } else {
        node.status.clone().unwrap_or_default()
    };
    let suffix = if state.is_empty() {
        String::new()
    } else {
        format!(" [{state}]")
    };
    let title = node.title.as_deref().map(str::trim).unwrap_or("");
    if title.is_empty() {
        format!("{}{suffix}", node.id)
    } else {
        format!("{} - {title}{suffix}", node.id)
    }
}

fn render_dependency_tree_lines(
    graph: &DependencyGraphData,
    direction: GraphDirection,
    lines: &mut Vec<String>,
) {
    let (arena, roots) = build_dependency_tree(graph, direction);
    struct RenderFrame {
        children: Vec<usize>,
        position: usize,
        prefix: String,
    }
    let mut stack: Vec<RenderFrame> = vec![RenderFrame {
        children: roots,
        position: 0,
        prefix: String::new(),
    }];
    loop {
        let Some(frame) = stack.last_mut() else {
            break;
        };
        if frame.position >= frame.children.len() {
            stack.pop();
            continue;
        }
        let child_index = frame.children[frame.position];
        frame.position += 1;
        let last = frame.position == frame.children.len();
        let prefix = frame.prefix.clone();
        let node = &arena[child_index];
        let label = graph_node_label(&graph.nodes[node.node_index]);
        let suffix = match node.repeat {
            Some("cycle") => " (cycle)",
            Some("repeat") => " (shown above)",
            _ => "",
        };
        lines.push(format!(
            "{prefix}{}{label}{suffix}",
            if last { "└─ " } else { "├─ " }
        ));
        if !node.children.is_empty() {
            let child_prefix = format!("{prefix}{}", if last { "   " } else { "│  " });
            stack.push(RenderFrame {
                children: node.children.clone(),
                position: 0,
                prefix: child_prefix,
            });
        }
    }
}

fn dependency_graph_plain_lines(graph: &DependencyGraphData) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for (direction, heading) in [
        (GraphDirection::Dependencies, "Depends on"),
        (GraphDirection::Dependents, "Dependents"),
    ] {
        let reached: Vec<&GraphNodeData> = graph
            .nodes
            .iter()
            .filter(|node| {
                let depth = match direction {
                    GraphDirection::Dependencies => node.dependency_depth,
                    GraphDirection::Dependents => node.dependent_depth,
                };
                depth.is_some_and(|value| value > 0)
            })
            .collect();
        if reached.is_empty() {
            continue;
        }
        if !lines.is_empty() {
            lines.push(String::new());
        }
        let direct = reached
            .iter()
            .filter(|node| {
                let depth = match direction {
                    GraphDirection::Dependencies => node.dependency_depth,
                    GraphDirection::Dependents => node.dependent_depth,
                };
                depth == Some(1)
            })
            .count();
        lines.push(format!(
            "{heading} ({direct} direct, {} total):",
            reached.len()
        ));
        render_dependency_tree_lines(graph, direction, &mut lines);
    }
    lines
}

const STATUS_ICON_IN_PROGRESS: &str = "◒";
const STATUS_ICON_BLOCKED: &str = "●";
const STATUS_ICON_TODO: &str = "○";
const STATUS_ICON_REVIEW: &str = "◆";
const STATUS_ICON_TESTING: &str = "▣";
const STATUS_ICON_DONE: &str = "✔";

fn status_icon(status: &str, completed: bool) -> String {
    if completed {
        return STATUS_ICON_DONE.to_string();
    }
    match status.trim().to_lowercase().as_str() {
        "in progress" => STATUS_ICON_IN_PROGRESS.to_string(),
        "blocked" => STATUS_ICON_BLOCKED.to_string(),
        "review" => STATUS_ICON_REVIEW.to_string(),
        "testing" => STATUS_ICON_TESTING.to_string(),
        _ => STATUS_ICON_TODO.to_string(),
    }
}

fn format_priority_label(value: Option<&str>) -> Option<String> {
    let normalized = value?
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if normalized.is_empty() {
        return None;
    }
    match normalized.as_str() {
        "high" => Some("High".to_string()),
        "medium" => Some("Medium".to_string()),
        "low" => Some("Low".to_string()),
        other => Some(
            other
                .split(' ')
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        ),
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = year - if month <= 2 { 1 } else { 0 };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let adjustment = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * adjustment + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    (year + if month <= 2 { 1 } else { 0 }, month, day)
}

fn format_entry_header(label: &str, created_date: Option<&str>, author: Option<&str>) -> String {
    let mut parts = vec![label.to_string()];
    if let Some(author) = author.filter(|value| !value.is_empty()) {
        parts.push(author.to_string());
    }
    if let Some(date) = created_date.filter(|value| !value.is_empty()) {
        parts.push(format_display_date(Some(date), true));
    }
    parts.join(" - ")
}

fn format_display_date(date: Option<&str>, append_utc: bool) -> String {
    let Some(raw) = date else {
        return String::new();
    };
    let value = raw.trim();
    if value.is_empty() {
        return String::new();
    }
    let mut display = value.to_string();
    let explicit = value.split(['T', ' ']).nth(1).map(|time| {
        let time = time.trim();
        (time, true)
    });
    let bytes = value.as_bytes();
    let date_only = bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit());
    if date_only {
        display = value.to_string();
    } else if let Some((time_part, _)) = explicit {
        let (time_core, timezone) = split_timezone(time_part);
        let time_without_fraction = time_core.split('.').next().unwrap_or(time_core);
        let parts: Vec<&str> = time_without_fraction.split(':').collect();
        if (parts.len() == 2 || parts.len() == 3)
            && parts[0].len() == 2
            && parts[1].len() == 2
            && parts
                .iter()
                .all(|part| part.chars().all(|ch| ch.is_ascii_digit()))
        {
            let hours: i64 = parts[0].parse().unwrap_or(0);
            let minutes: i64 = parts[1].parse().unwrap_or(0);
            let date = &value[..value.len() - time_part.len() - 1];
            let date_parts: Vec<i64> = date
                .split('-')
                .filter_map(|part| part.parse().ok())
                .collect();
            if date_parts.len() == 3 {
                if let Some(offset_minutes) = timezone {
                    let total = hours * 60 + minutes - offset_minutes;
                    let days = total.div_euclid(1440);
                    let remainder = total.rem_euclid(1440);
                    let base_days = days_from_civil(date_parts[0], date_parts[1], date_parts[2]);
                    let (year, month, day) = civil_from_days(base_days + days);
                    display = format!(
                        "{year:04}-{month:02}-{day:02} {:02}:{:02}",
                        remainder / 60,
                        remainder % 60
                    );
                } else {
                    display = format!("{date} {:02}:{:02}", hours, minutes);
                }
            }
        }
    }
    if append_utc {
        format!("{display} (UTC)")
    } else {
        display
    }
}

fn split_timezone(time: &str) -> (&str, Option<i64>) {
    let trimmed = time.trim();
    if let Some(core) = trimmed.strip_suffix(['Z', 'z']) {
        return (core, Some(0));
    }
    if trimmed.len() >= 6 {
        let tail = &trimmed[trimmed.len() - 6..];
        let sign = tail.as_bytes()[0];
        if sign == b'+' || sign == b'-' {
            let rest = &tail[1..];
            let digits: String = rest.chars().filter(|ch| ch.is_ascii_digit()).collect();
            if digits.len() == 4 || digits.len() == 4 {
                let hours: i64 = digits[..2].parse().unwrap_or(0);
                let minutes: i64 = digits[2..].parse().unwrap_or(0);
                let total = (hours * 60 + minutes) * if sign == b'-' { -1 } else { 1 };
                return (&trimmed[..trimmed.len() - 6], Some(total));
            }
        }
    }
    if trimmed.len() >= 5 {
        let tail = &trimmed[trimmed.len() - 5..];
        if tail.starts_with('+') || tail.starts_with('-') {
            let rest = &tail[1..];
            let digits: String = rest.chars().filter(|ch| ch.is_ascii_digit()).collect();
            if digits.len() == 4 {
                let hours: i64 = digits[..2].parse().unwrap_or(0);
                let minutes: i64 = digits[2..].parse().unwrap_or(0);
                let total = (hours * 60 + minutes) * if tail.starts_with('-') { -1 } else { 1 };
                return (&trimmed[..trimmed.len() - 5], Some(total));
            }
        }
    }
    (trimmed, None)
}

/// Formats a stored date for display, normalizing an explicit timezone to UTC.
///
/// Date-only values stay as they are; a value with a time renders as
/// `YYYY-MM-DD HH:MM`, with an optional trailing ` (UTC)` label.
#[must_use]
pub fn format_utc_date_for_display(date: &str, append_utc: bool) -> String {
    format_display_date(Some(date), append_utc)
}

fn format_acceptance_suffix(task: &Task) -> String {
    if task.acceptance_criteria_items.is_empty() {
        return String::new();
    }
    let checked = task
        .acceptance_criteria_items
        .iter()
        .filter(|item| item.checked)
        .count();
    format!(" (ac: {checked}/{})", task.acceptance_criteria_items.len())
}

fn format_plain_row(task: &Task, include_status: bool) -> String {
    let priority = task
        .priority
        .as_ref()
        .map(|value| format!("[{}] ", value.to_uppercase()))
        .unwrap_or_default();
    let task_type = task
        .task_type
        .as_ref()
        .map(|value| format!("[{value}] "))
        .unwrap_or_default();
    let status = if include_status && !task.status.is_empty() {
        format!(" ({})", task.status)
    } else {
        String::new()
    };
    let acceptance = format_acceptance_suffix(task);
    let due = task
        .due_date
        .as_ref()
        .map(|date| format!(" (due {})", format_display_date(Some(date.as_str()), false)))
        .unwrap_or_default();
    format!(
        "  {priority}{task_type}{} - {}{status}{acceptance}{due}",
        task.id, task.title
    )
}

/// Formats one task summary line the way the MCP surface prints lists and searches.
#[must_use]
pub fn format_task_summary_line(task: &Task, include_status: bool) -> String {
    let priority = task
        .priority
        .as_ref()
        .map(|value| format!("[{}] ", value.to_uppercase()))
        .unwrap_or_default();
    let task_type = task
        .task_type
        .as_ref()
        .map(|value| format!("[{value}] "))
        .unwrap_or_default();
    let project = task
        .project
        .as_ref()
        .map(|value| format!("[{value}] "))
        .unwrap_or_default();
    let status = if include_status {
        let mut parts: Vec<&str> = Vec::new();
        if !task.status.trim().is_empty() {
            parts.push(task.status.as_str());
        }
        if task.archived {
            parts.push("archived");
        }
        if parts.is_empty() {
            String::new()
        } else {
            format!(" ({})", parts.join(", "))
        }
    } else {
        String::new()
    };
    let acceptance = format_acceptance_suffix(task);
    let due = task
        .due_date
        .as_ref()
        .map(|date| format!(" (due {})", format_display_date(Some(date.as_str()), false)))
        .unwrap_or_default();
    format!(
        "  {priority}{task_type}{project}{} - {}{status}{acceptance}{due}",
        task.id, task.title
    )
}

/// Renders the plain task list exactly as the oracle groups it.
#[must_use]
pub fn render_task_list_plain(
    tasks: &[Task],
    sort_field: Option<&str>,
    config: &BacklogConfig,
) -> String {
    if tasks.is_empty() {
        return "No tasks found.\n".to_string();
    }
    let mut output = String::new();
    for (status, bucket) in section_tasks(tasks, sort_field, &config.statuses) {
        match status {
            None => {
                output.push_str("Tasks (sorted by priority):\n");
                for task in &bucket {
                    output.push_str(&format_plain_row(task, true));
                    output.push('\n');
                }
            }
            Some(status) => {
                let title = if status.is_empty() {
                    "No Status"
                } else {
                    status.as_str()
                };
                output.push_str(&format!("{title}:\n"));
                for task in &bucket {
                    output.push_str(&format_plain_row(task, false));
                    output.push('\n');
                }
                output.push('\n');
            }
        }
    }
    output
}

/// Renders the plain task view matching the oracle's section layout.
#[must_use]
pub fn render_task_view_plain(
    task: &Task,
    all_tasks: &[Task],
    config: &BacklogConfig,
    project_root: &Path,
    include_relations: bool,
) -> String {
    let mut lines: Vec<String> = Vec::new();
    if let Some(path) = &task.file_path {
        let absolute = if path.is_absolute() {
            path.clone()
        } else {
            project_root.join(path)
        };
        lines.push(format!("File: {}", absolute.display()));
        lines.push(String::new());
    }
    lines.push(format!("Task {} - {}", task.id, task.title));
    lines.push("=".repeat(50));
    lines.push(String::new());
    let completed = is_terminal_status(&task.status, config);
    let archived_suffix = if task.archived { " (archived)" } else { "" };
    lines.push(format!(
        "Status: {} {}{}",
        status_icon(&task.status, completed),
        task.status,
        archived_suffix
    ));
    if let Some(priority) = format_priority_label(task.priority.as_deref()) {
        lines.push(format!("Priority: {priority}"));
    }
    if let Some(task_type) = &task.task_type {
        lines.push(format!("Type: {task_type}"));
    }
    if let Some(project) = &task.project {
        lines.push(format!("Project: {project}"));
    }
    if let Some(ordinal) = task.ordinal {
        lines.push(format!("Ordinal: {ordinal}"));
    }
    if !task.assignee.is_empty() {
        let rendered: Vec<String> = task
            .assignee
            .iter()
            .map(|assignee| {
                if assignee.starts_with('@') {
                    assignee.clone()
                } else {
                    format!("@{assignee}")
                }
            })
            .collect();
        lines.push(format!("Assignee: {}", rendered.join(", ")));
    }
    if let Some(reporter) = &task.reporter {
        let rendered = if reporter.starts_with('@') {
            reporter.clone()
        } else {
            format!("@{reporter}")
        };
        lines.push(format!("Reporter: {rendered}"));
    }
    lines.push(format!(
        "Created: {}",
        format_display_date(Some(task.created_date.as_str()), true)
    ));
    if let Some(updated) = &task.updated_date {
        lines.push(format!(
            "Updated: {}",
            format_display_date(Some(updated.as_str()), true)
        ));
    }
    if let Some(due) = &task.due_date {
        lines.push(format!(
            "Due: {}",
            format_display_date(Some(due.as_str()), false)
        ));
    }
    // Lifecycle stamps render only when reliably recorded; an unknown
    // transition prints nothing rather than borrowing another date.
    if let Some(stamp) = &task.completed_at {
        lines.push(format!(
            "Completed: {}",
            format_display_date(Some(stamp.at.as_str()), true)
        ));
    }
    if let Some(stamp) = &task.archived_at {
        lines.push(format!(
            "Archived: {}",
            format_display_date(Some(stamp.at.as_str()), true)
        ));
    }
    if let Some(stamp) = &task.restored_at {
        lines.push(format!(
            "Restored: {}",
            format_display_date(Some(stamp.at.as_str()), true)
        ));
    }
    if !task.labels.is_empty() {
        lines.push(format!("Labels: {}", task.labels.join(", ")));
    }
    if let Some(milestone) = &task.milestone {
        lines.push(format!("Milestone: {milestone}"));
    }
    let prefix = default_task_prefix(config);
    if let Some(parent) = &task.parent_task_id {
        let parent_title = if include_relations {
            all_tasks
                .iter()
                .filter(|candidate| !candidate.archived)
                .find(|candidate| task_ids_equal(&candidate.id, parent, prefix))
                .map(|candidate| candidate.title.as_str())
        } else {
            None
        };
        match parent_title {
            Some(title) if !title.is_empty() => {
                lines.push(format!("Parent: {parent} - {title}"));
            }
            _ => lines.push(format!("Parent: {parent}")),
        }
    }
    let subtasks = if include_relations {
        direct_subtask_tasks(task, all_tasks, prefix)
    } else {
        Vec::new()
    };
    if !subtasks.is_empty() {
        lines.push(format!("Subtasks ({}):", subtasks.len()));
        for subtask in subtasks {
            lines.push(format!("- {} - {}", subtask.id, subtask.title));
        }
    } else if !task.subtasks.is_empty() {
        lines.push(format!("Subtasks: {}", task.subtasks.len()));
    }
    if !task.references.is_empty() {
        lines.push(format!("References: {}", task.references.join(", ")));
    }
    if !task.documentation.is_empty() {
        lines.push(format!("Documentation: {}", task.documentation.join(", ")));
    }
    let graph = build_dependency_graph_data(task, all_tasks, config);
    let graph_lines = dependency_graph_plain_lines(&graph);
    if !graph_lines.is_empty() {
        lines.push(String::new());
        lines.push("Dependency Graph:".to_string());
        lines.push("-".repeat(50));
        lines.extend(graph_lines);
    }
    lines.push(String::new());
    lines.push("Description:".to_string());
    lines.push("-".repeat(50));
    let description = task.description.trim();
    lines.push(if description.is_empty() {
        "No description provided".to_string()
    } else {
        description.to_string()
    });
    lines.push(String::new());
    lines.push("Acceptance Criteria:".to_string());
    lines.push("-".repeat(50));
    if task.acceptance_criteria_items.is_empty() {
        lines.push("No acceptance criteria defined".to_string());
    } else {
        let mut items = task.acceptance_criteria_items.clone();
        items.sort_by_key(|item| item.index);
        for (position, item) in items.iter().enumerate() {
            let mark = if item.checked { "x" } else { " " };
            lines.push(format!("- [{mark}] #{} {}", position + 1, item.text));
        }
    }
    lines.push(String::new());
    lines.push("Definition of Done:".to_string());
    lines.push("-".repeat(50));
    if task.definition_of_done_items.is_empty() {
        lines.push("No Definition of Done items defined".to_string());
    } else {
        let mut items = task.definition_of_done_items.clone();
        items.sort_by_key(|item| item.index);
        for (position, item) in items.iter().enumerate() {
            let mark = if item.checked { "x" } else { " " };
            lines.push(format!("- [{mark}] #{} {}", position + 1, item.text));
        }
    }
    lines.push(String::new());
    if let Some(plan) = task
        .implementation_plan
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        lines.push("Implementation Plan:".to_string());
        lines.push("-".repeat(50));
        lines.push(plan.to_string());
        lines.push(String::new());
    }
    if let Some(notes) = task
        .implementation_notes
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        lines.push("Implementation Notes:".to_string());
        lines.push("-".repeat(50));
        lines.push(notes.to_string());
        lines.push(String::new());
    }
    if !task.modified_files.is_empty() {
        lines.push(format!(
            "Modified files: {}",
            task.modified_files.join(", ")
        ));
        lines.push(String::new());
    }
    if !task.questions.is_empty() {
        lines.push("Questions and answers:".to_string());
        lines.push("-".repeat(50));
        for question in &task.questions {
            lines.push(format_entry_header(
                &format!("Q{}", question.index),
                Some(question.created_date.as_str()),
                question.author.as_deref(),
            ));
            lines.push(question.body.clone());
            if let Some(answer) = &question.answer {
                lines.push(format_entry_header(
                    "Answer",
                    Some(answer.created_date.as_str()),
                    answer.author.as_deref(),
                ));
                lines.push(answer.body.clone());
                if question.decision_id.is_some() {
                    match task.question_decision_links.get(&question.index) {
                        Some(link) => lines.push(format!("Project decision: {link}")),
                        None => lines.push("Project decision unavailable".to_string()),
                    }
                }
            } else {
                lines.push("Unanswered".to_string());
            }
            lines.push(String::new());
        }
    }
    let comments: Vec<&crate::structured::TaskComment> = task
        .comments
        .iter()
        .filter(|comment| !comment.body.trim().is_empty())
        .collect();
    if !comments.is_empty() {
        lines.push("Comments:".to_string());
        lines.push("-".repeat(50));
        for comment in comments {
            let mut parts = vec![format!("#{}", comment.index)];
            if let Some(author) = comment.author.as_deref() {
                if !author.is_empty() {
                    parts.push(author.to_string());
                }
            }
            if !comment.created_date.is_empty() {
                parts.push(format_display_date(
                    Some(comment.created_date.as_str()),
                    true,
                ));
            }
            lines.push(parts.join(" - "));
            lines.push(comment.body.trim().to_string());
            lines.push(String::new());
        }
    }
    if let Some(summary) = task
        .final_summary
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        lines.push("Final Summary:".to_string());
        lines.push("-".repeat(50));
        lines.push(summary.to_string());
        lines.push(String::new());
    }
    let _ = all_tasks;
    lines.join("\n")
}
