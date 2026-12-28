use super::projection::SemanticExplanation;

/// Plain-text form of a semantic explanation.
#[must_use]
pub fn render_semantic_plain(explanation: &SemanticExplanation) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "Task {} ({}) revision {}\n",
        explanation.task_id,
        explanation.status,
        explanation.task_revision.as_deref().unwrap_or("-")
    ));
    out.push_str(&format!(
        "Partial: {} (global atomic snapshot: {})\n",
        explanation.partial, explanation.global_atomic_snapshot
    ));
    let eligibility = &explanation.eligibility;
    out.push_str(&format!(
        "Eligibility: {} (section {}, claim {}, authorization {}, freshness {})\n",
        eligibility.verdict,
        eligibility.section.status,
        eligibility.claim_state,
        eligibility.authorization,
        eligibility.freshness
    ));
    for item in &eligibility.causes {
        out.push_str(&format!(
            "- {} [{}:{}]{} \u{2192} {}\n",
            item.code,
            item.reference.kind,
            item.reference.id,
            match &item.next_check {
                Some(_) => "",
                None => " (no next check)",
            },
            item.next_check.as_deref().unwrap_or("-")
        ));
    }
    for criterion in explanation
        .evidence
        .criteria
        .iter()
        .chain(explanation.evidence.historical.iter())
    {
        out.push_str(&format!(
            "Criterion {} [{}]{}: {}\n",
            criterion.criterion_hash,
            criterion.status,
            if criterion.historical {
                " (historical)"
            } else {
                ""
            },
            criterion.criterion_text
        ));
        for item in &criterion.causes {
            out.push_str(&format!(
                "- {} [{}:{}] \u{2192} {}\n",
                item.code,
                item.reference.kind,
                item.reference.id,
                item.next_check.as_deref().unwrap_or("-")
            ));
        }
    }
    if explanation.evidence.section.status != "complete" {
        out.push_str(&format!(
            "Evidence section: {} ({})\n",
            explanation.evidence.section.status, explanation.evidence.section.coverage
        ));
    }
    out.push_str(&format!(
        "Graph: {} nodes, {} relations (section {})\n",
        explanation.graph.visited_task_nodes,
        explanation.graph.relations.len(),
        explanation.graph.section.status
    ));
    for item in &explanation.graph.causes {
        out.push_str(&format!(
            "- {} [{}:{}] \u{2192} {}\n",
            item.code,
            item.reference.kind,
            item.reference.id,
            item.next_check.as_deref().unwrap_or("-")
        ));
    }
    out
}
