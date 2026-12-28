//! Canonical decision identity, ordering, and the promoted
//! question-decision link criterion.

use super::{Decision, DECISION_PREFIX};
use crate::questions::TaskQuestion;

/// Canonical lookup key for a decision ID, or None when it has no body.
#[must_use]
pub fn decision_id_key(id: &str) -> Option<String> {
    let body = decision_id_body(id);
    let body = body.trim();
    if body.is_empty() {
        return None;
    }
    if body.chars().all(|ch| ch.is_ascii_digit()) {
        let trimmed = body.trim_start_matches('0');
        let numeric = if trimmed.is_empty() { "0" } else { trimmed };
        return Some(format!("decision-{numeric}"));
    }
    Some(format!("decision-{}", body.to_lowercase()))
}

/// Adds the lowercase decision prefix if the value does not already carry it.
#[must_use]
pub fn normalize_decision_id(id: &str) -> String {
    format!("decision-{}", decision_id_body(id))
}

/// Compares two decision IDs by canonical identity.
#[must_use]
pub fn decision_ids_equal(left: &str, right: &str) -> bool {
    match (decision_id_key(left), decision_id_key(right)) {
        (Some(left_key), Some(right_key)) => left_key == right_key,
        _ => false,
    }
}

fn decision_id_body(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.len() >= DECISION_PREFIX.len()
        && trimmed[..DECISION_PREFIX.len()].eq_ignore_ascii_case(DECISION_PREFIX)
    {
        trimmed[DECISION_PREFIX.len()..].to_string()
    } else {
        trimmed.to_string()
    }
}

/// True when a decision points back to the same question and promotion identity.
#[must_use]
pub fn decision_matches_answer(
    decision: &Decision,
    task_id: &str,
    question: &TaskQuestion,
) -> bool {
    decision.promotion_id == question.promotion_id
        && decision.source_question.as_ref().is_some_and(|source| {
            source.index == question.index
                && source.task_id.trim().eq_ignore_ascii_case(task_id.trim())
        })
}

/// Why a promoted answer is not linked to any project decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromotedDecisionRejection {
    /// The question records no promoted decision id.
    NoPromotedId,
    /// No active or archived decision carries the promoted id.
    NotFound,
    /// More than one active or archived decision carries the id.
    Ambiguous,
    /// The single match does not point back to this question and
    /// promotion identity (for example a reused id).
    PromotionMismatch,
}

/// The single promotion-link criterion shared by every surface
/// that presents a promoted answer as linked to a project
/// decision (task views, dossier and capsule): the promoted id
/// resolves by canonical equality to exactly one decision among
/// the active and archived records supplied, and that decision
/// matches the answer (`decision_matches_answer`). Any other
/// outcome is not linked, with the rejection reason.
pub fn linked_promoted_decision<'a>(
    decisions: &'a [Decision],
    task_id: &str,
    question: &TaskQuestion,
) -> Result<&'a Decision, PromotedDecisionRejection> {
    let Some(decision_id) = question.decision_id.as_deref() else {
        return Err(PromotedDecisionRejection::NoPromotedId);
    };
    let matches: Vec<&Decision> = decisions
        .iter()
        .filter(|decision| decision_ids_equal(&decision.id, decision_id))
        .collect();
    match matches.len() {
        0 => Err(PromotedDecisionRejection::NotFound),
        1 if decision_matches_answer(matches[0], task_id, question) => Ok(matches[0]),
        1 => Err(PromotedDecisionRejection::PromotionMismatch),
        _ => Err(PromotedDecisionRejection::Ambiguous),
    }
}

/// Validated promoted-decision links of one task: question index
/// to the promoted decision id exactly as the question records
/// it, for every question `linked_promoted_decision` accepts.
/// Callers merging this into a task record keep the stored id
/// spelling, like the task views always did.
#[must_use]
pub fn validated_question_decision_links(
    task_id: &str,
    questions: &[TaskQuestion],
    decisions: &[Decision],
) -> std::collections::BTreeMap<u32, String> {
    let mut links = std::collections::BTreeMap::new();
    for question in questions {
        if linked_promoted_decision(decisions, task_id, question).is_ok() {
            if let Some(decision_id) = &question.decision_id {
                links.insert(question.index, decision_id.clone());
            }
        }
    }
    links
}

pub(super) fn decision_order(left: &Decision, right: &Decision) -> std::cmp::Ordering {
    let left_key = decision_id_key(&left.id).unwrap_or_else(|| left.id.clone());
    let right_key = decision_id_key(&right.id).unwrap_or_else(|| right.id.clone());
    let number = |key: &str| -> Option<u128> {
        key.strip_prefix("decision-")
            .and_then(|rest| rest.parse::<u128>().ok())
    };
    match (number(&left_key), number(&right_key)) {
        (Some(left_n), Some(right_n)) => left_n.cmp(&right_n).then_with(|| left.id.cmp(&right.id)),
        _ => left_key.cmp(&right_key),
    }
}

pub(super) fn extract_decision_id_from_filename(filename: &str) -> Option<String> {
    let lower = filename.to_lowercase();
    let rest = lower.strip_prefix("decision-")?;
    let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        Some(format!("decision-{digits}"))
    }
}
