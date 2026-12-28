//! Reference from a decision to the task question that originated it.

/// A reference from a decision to the task question that originated it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceQuestion {
    /// Originating task ID.
    pub task_id: String,
    /// 1-based question number.
    pub index: u32,
}

/// Formats a source question as TASK-1#q2.
#[must_use]
pub fn format_source_question(source: &SourceQuestion) -> String {
    format!("{}#q{}", source.task_id, source.index)
}

/// Parses a source question reference, refusing malformed values.
#[must_use]
pub fn parse_source_question(value: &str) -> Option<SourceQuestion> {
    let (task_id, number) = value.split_once("#q")?;
    if task_id.is_empty()
        || !task_id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
        || number.is_empty()
        || number.starts_with('0')
        || !number.chars().all(|ch| ch.is_ascii_digit())
    {
        return None;
    }
    let index = number.parse::<u32>().ok()?;
    Some(SourceQuestion {
        task_id: task_id.to_string(),
        index,
    })
}
