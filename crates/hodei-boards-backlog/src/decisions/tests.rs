use super::*;
use crate::questions::TaskQuestion;

fn question(decision_id: Option<&str>, promotion_id: Option<&str>) -> TaskQuestion {
    TaskQuestion {
        index: 1,
        body: "Which store?".to_string(),
        created_date: "2026-01-01T00:00:00Z".to_string(),
        author: None,
        answer: None,
        decision_id: decision_id.map(str::to_string),
        pending_decision_id: None,
        promotion_id: promotion_id.map(str::to_string),
    }
}

fn decision(source_task: &str, promotion_id: Option<&str>, archived: bool) -> Decision {
    Decision {
        id: "decision-1".to_string(),
        title: "Shared store".to_string(),
        date: "2026-01-02T00:00:00Z".to_string(),
        status: "accepted".to_string(),
        updated_date: None,
        superseded_by: None,
        resolution_reason: None,
        context: String::new(),
        decision: String::new(),
        consequences: String::new(),
        alternatives: None,
        source_question: Some(SourceQuestion {
            task_id: source_task.to_string(),
            index: 1,
        }),
        source_project: None,
        source_decision_id: None,
        promotion_id: promotion_id.map(str::to_string),
        raw_content: String::new(),
        archived,
        path: format!("decision-1-{archived:?}.md"),
    }
}

#[test]
fn linked_only_for_the_single_matching_promotion() {
    let question = question(Some("decision-1"), Some("promo-1"));
    let decisions = vec![decision("TASK-1", Some("promo-1"), false)];
    let linked =
        linked_promoted_decision(&decisions, "TASK-1", &question).expect("valid promotion links");
    assert_eq!(linked.id, "decision-1");
    assert_eq!(
        validated_question_decision_links("TASK-1", &[question.clone()], &decisions)
            .get(&1)
            .map(String::as_str),
        Some("decision-1")
    );

    let reused = vec![decision("TASK-2", Some("promo-other"), false)];
    assert_eq!(
        linked_promoted_decision(&reused, "TASK-1", &question),
        Err(PromotedDecisionRejection::PromotionMismatch)
    );

    let ambiguous = vec![
        decision("TASK-1", Some("promo-1"), false),
        decision("TASK-1", Some("promo-1"), true),
    ];
    assert_eq!(
        linked_promoted_decision(&ambiguous, "TASK-1", &question),
        Err(PromotedDecisionRejection::Ambiguous)
    );
    assert!(validated_question_decision_links("TASK-1", &[question], &ambiguous).is_empty());
}

#[test]
fn unpromoted_and_missing_ids_link_nothing() {
    let decisions = vec![decision("TASK-1", Some("promo-1"), false)];
    assert_eq!(
        linked_promoted_decision(&decisions, "TASK-1", &question(None, None)),
        Err(PromotedDecisionRejection::NoPromotedId)
    );
    assert_eq!(
        linked_promoted_decision(
            &decisions,
            "TASK-1",
            &question(Some("decision-9"), Some("promo-9"))
        ),
        Err(PromotedDecisionRejection::NotFound)
    );
}
