//! Ranking tests: explicit budget partiality and the
//! deterministic ordering (tie-break) of causes and next checks
//! when truncated sources are omitted, never absent.

use super::*;

#[test]
fn budget_exhaustion_is_explicit_partiality_never_absent() {
    let root = unique_project("budgets");
    write_task(&root, "TASK-3", &[], &["Third"], "To Do");
    write_task(&root, "TASK-2", &["TASK-3"], &["Second"], "To Do");
    write_task(
        &root,
        "TASK-1",
        &["TASK-2"],
        &["Alpha criterion", "Beta criterion"],
        "To Do",
    );

    // Depth 0: no declared dependency edge, explicit truncation.
    let depth0 = semantic_cli(&root, "TASK-1", &["--max-depth", "0"]);
    assert_eq!(depth0["partial"], json!(true));
    assert_eq!(depth0["graph"]["truncatedDepth"], json!(true));
    assert_eq!(depth0["graph"]["section"]["status"], json!("partial"));
    let depth_cause = depth0["graph"]["causes"]
        .as_array()
        .expect("graph causes")
        .iter()
        .find(|item| item["code"] == "depth-budget-exhausted")
        .expect("depth cause")
        .clone();
    assert!(
        depth_cause["nextCheck"]
            .as_str()
            .expect("next")
            .contains("TASK-1"),
        "{depth_cause}"
    );
    assert!(
        !depth0["graph"]["relations"]
            .as_array()
            .expect("relations")
            .iter()
            .any(|r| r["relationType"] == "task-dependency"),
        "depth 0 must not emit declared edges"
    );

    // Nodes 1 at depth 2: the focus is visited, its dependency is not.
    let nodes1 = semantic_cli(&root, "TASK-1", &["--max-depth", "2", "--max-nodes", "1"]);
    assert_eq!(nodes1["graph"]["truncatedNodes"], json!(true));
    assert_eq!(nodes1["graph"]["nodes"], json!(["TASK-1"]));
    assert_eq!(nodes1["graph"]["visitedTaskNodes"], json!(1));
    assert!(nodes1["graph"]["causes"]
        .as_array()
        .expect("causes")
        .iter()
        .any(|item| item["code"] == "node-budget-exhausted"));

    // Time 0: exhausted before any expansion.
    let time0 = semantic_cli(&root, "TASK-1", &["--max-time-ms", "0"]);
    assert_eq!(time0["graph"]["truncatedTime"], json!(true));
    assert!(time0["graph"]["causes"]
        .as_array()
        .expect("causes")
        .iter()
        .any(|item| item["code"] == "time-budget-exhausted"));

    // Pagination: page 1 of 2, then page 2 via the advertised offset.
    let page1 = semantic_cli(&root, "TASK-1", &["--page-size", "1"]);
    assert_eq!(page1["partial"], json!(true));
    assert_eq!(page1["evidence"]["pagination"]["hasMore"], json!(true));
    assert_eq!(page1["evidence"]["pagination"]["nextOffset"], json!(1));
    assert_eq!(page1["evidence"]["pagination"]["totalCriteria"], json!(2));
    let first_hash = page1["evidence"]["criteria"][0]["criterionHash"].clone();
    let page2 = semantic_cli(&root, "TASK-1", &["--page-size", "1", "--page-offset", "1"]);
    assert_eq!(page2["evidence"]["pagination"]["hasMore"], json!(false));
    assert_ne!(
        page2["evidence"]["criteria"][0]["criterionHash"], first_hash,
        "second page must carry the other criterion"
    );

    // Requested values above the hard cap are clamped and reported.
    let clamped = semantic_cli(&root, "TASK-1", &["--max-depth", "99"]);
    assert_eq!(clamped["budget"]["maxDepth"], json!(5));
    assert!(clamped["budget"]["clamped"]
        .as_array()
        .expect("clamped")
        .iter()
        .any(|name| name == "maxDepth"));

    // maxNodes follows the same rule symmetrically: over the cap it
    // is clamped to 200 and reported; at or under the cap (and when
    // absent, falling back to the default) it is not reported.
    let nodes_clamped = semantic_cli(&root, "TASK-1", &["--max-nodes", "9999"]);
    assert_eq!(nodes_clamped["budget"]["maxNodes"], json!(200));
    assert!(nodes_clamped["budget"]["clamped"]
        .as_array()
        .expect("clamped")
        .iter()
        .any(|name| name == "maxNodes"));
    for extra in [
        vec!["--max-nodes", "10"],
        vec!["--max-nodes", "200"],
        vec![],
    ] {
        let unclamped = semantic_cli(&root, "TASK-1", &extra);
        assert!(
            !unclamped["budget"]["clamped"]
                .as_array()
                .expect("clamped")
                .iter()
                .any(|name| name == "maxNodes"),
            "maxNodes must not be reported clamped for {extra:?}: {}",
            unclamped["budget"]["clamped"]
        );
    }
    assert_eq!(
        semantic_cli(&root, "TASK-1", &["--max-nodes", "10"])["budget"]["maxNodes"],
        json!(10)
    );

    // The remaining budget fields report clamps the same way.
    let time_clamped = semantic_cli(&root, "TASK-1", &["--max-time-ms", "99999"]);
    assert_eq!(time_clamped["budget"]["maxTimeMs"], json!(5_000));
    assert!(time_clamped["budget"]["clamped"]
        .as_array()
        .expect("clamped")
        .iter()
        .any(|name| name == "maxTimeMs"));
    let page_clamped = semantic_cli(&root, "TASK-1", &["--page-size", "999"]);
    assert_eq!(page_clamped["budget"]["pageSize"], json!(50));
    assert!(page_clamped["budget"]["clamped"]
        .as_array()
        .expect("clamped")
        .iter()
        .any(|name| name == "pageSize"));
}

/// HDB-175 AC1 characterization: the partial-explanation path under
/// a minimal budget (depth 0, one node, one criterion per page),
/// pinned through the public semantic API only so it survives the
/// internal split unchanged. Expected values were traced against
/// the builder rules on the base (ca81fdf): depth 0 truncates
/// before emitting the declared edge, the single visited node
/// truncates the dependent listing, and pagination reports more.
#[test]
fn partial_explanation_with_minimal_budget_is_reproducible() {
    use hodei_boards::semantic_query::{
        build_semantic_explanation, render_semantic_plain, EvidenceBundle, SemanticBudget,
        SemanticBudgetRequest, SemanticParts,
    };
    use hodei_boards_backlog::claims::EligibilityReport;
    use hodei_boards_backlog::config::BacklogConfig;
    use hodei_boards_backlog::task::Task;
    use hodei_boards_core::{CriterionGroup, EvidenceReport};

    fn trace_task(id: &str, dependencies: &[&str]) -> Task {
        Task {
            id: id.to_string(),
            title: format!("Title {id}"),
            status: "To Do".to_string(),
            dependencies: dependencies.iter().map(|dep| dep.to_string()).collect(),
            ..Task::default()
        }
    }

    fn criterion_group(hash: &str, index: u32, text: &str) -> CriterionGroup {
        CriterionGroup {
            criterion_hash: hash.to_string(),
            criterion_text: text.to_string(),
            current_index: Some(index),
            supports: Vec::new(),
            claims: Vec::new(),
            evaluations: Vec::new(),
            acceptances: Vec::new(),
            fulfilled_by_verified_support: false,
        }
    }

    fn minimal_parts<'a>(
        visible: &'a [Task],
        config: &'a BacklogConfig,
        report: EligibilityReport,
        bundle: EvidenceBundle,
    ) -> SemanticParts<'a> {
        SemanticParts {
            task: &visible[0],
            visible_tasks: visible,
            config,
            task_revision: Some("rev-1".to_string()),
            eligibility: Ok(report),
            evidence: Ok(bundle),
            eligibility_source: "local-file-claims".to_string(),
            evidence_source: "local-evidence-store".to_string(),
            budget: SemanticBudgetRequest {
                max_depth: Some(0),
                max_nodes: Some(1),
                max_time_ms: None,
                page_size: Some(1),
                page_offset: None,
            },
        }
    }

    let report = EligibilityReport {
        task_id: "TASK-1".to_string(),
        status: "To Do".to_string(),
        is_ready: false,
        is_blocked: true,
        visible_blocking_dependencies: vec!["TASK-2".to_string()],
        hidden_or_missing_dependencies: 0,
        authorization: "denied".to_string(),
        claim_state: "free".to_string(),
        claim_holder_subject: None,
        claim_generation: None,
        lease_expires_at_unix: None,
        provider: "local-file-claims".to_string(),
        claim_scope_visibility: "local".to_string(),
        delegation_supported: false,
        freshness: "fresh".to_string(),
        eligible: false,
        reasons: vec![
            "blocked-by-dependencies".to_string(),
            "no-confirmed-reservation".to_string(),
        ],
        resume_condition: "finish blocking TASK-2 and re-query TASK-1".to_string(),
        dependents: vec!["TASK-0".to_string()],
        dependents_count: 1,
        suggestion_does_not_reserve: true,
    };
    let bundle = EvidenceBundle {
        report: EvidenceReport {
            task_id: "TASK-1".to_string(),
            task_revision: None,
            current_code_revision: None,
            required_freshness: None,
            rewrites: Vec::new(),
            task_status: "To Do".to_string(),
            criteria: vec![
                criterion_group("hash-alpha", 1, "Alpha criterion"),
                criterion_group("hash-beta", 2, "Beta criterion"),
            ],
            historical: Vec::new(),
        },
        // Never resolved: both criterion groups carry no supports
        // or artifacts.
        artifact_root: PathBuf::from("/nonexistent-artifact-root"),
    };
    let visible = vec![trace_task("TASK-1", &["TASK-2"]), trace_task("TASK-2", &[])];
    let config = BacklogConfig::default();

    let explanation = build_semantic_explanation(minimal_parts(
        &visible,
        &config,
        report.clone(),
        bundle.clone(),
    ));
    // Deterministic: the same composed parts answer identically.
    assert_eq!(
        explanation,
        build_semantic_explanation(minimal_parts(&visible, &config, report, bundle))
    );

    assert_eq!(explanation.schema_version, 1);
    assert_eq!(explanation.task_id, "TASK-1");
    assert_eq!(explanation.status, "To Do");
    assert_eq!(explanation.task_revision.as_deref(), Some("rev-1"));
    assert_eq!(
        explanation.budget,
        SemanticBudget {
            max_depth: 0,
            max_nodes: 1,
            max_time_ms: 1_000,
            page_size: 1,
            page_offset: 0,
            clamped: Vec::new(),
        }
    );

    let eligibility = &explanation.eligibility;
    assert_eq!(eligibility.section.status, "partial");
    assert_eq!(
        eligibility.section.coverage,
        "answered by local-file-claims; dependent listing truncated by the node budget"
    );
    assert_eq!(eligibility.verdict, "not-eligible");
    assert!(!eligibility.eligible);
    assert_eq!(eligibility.dependents, Vec::<String>::new());
    assert_eq!(eligibility.dependents_total, 1);
    let eligibility_codes: Vec<&str> = eligibility
        .causes
        .iter()
        .map(|cause| cause.code.as_str())
        .collect();
    assert_eq!(
        eligibility_codes,
        ["blocked-by-dependencies", "dependent-budget-truncated"]
    );

    let evidence = &explanation.evidence;
    assert_eq!(evidence.section.status, "complete");
    assert_eq!(evidence.section.revision.as_deref(), Some("rev-1"));
    assert_eq!(evidence.criteria.len(), 1);
    assert_eq!(evidence.criteria[0].criterion_hash, "hash-alpha");
    assert_eq!(evidence.criteria[0].status, "missing");
    assert_eq!(evidence.criteria[0].causes.len(), 1);
    assert_eq!(evidence.criteria[0].causes[0].code, "evidence-missing");
    assert_eq!(evidence.pagination.total_criteria, Some(2));
    assert!(evidence.pagination.has_more);
    assert_eq!(evidence.pagination.next_offset, Some(1));
    assert_eq!(evidence.pagination.returned_criteria, 1);

    let graph = &explanation.graph;
    assert_eq!(graph.section.status, "partial");
    assert_eq!(graph.nodes, ["TASK-1"]);
    assert_eq!(graph.visited_task_nodes, 1);
    assert!(graph.truncated_depth);
    assert!(graph.truncated_nodes);
    assert!(!graph.truncated_time);
    assert_eq!(graph.hidden_or_missing_dependencies, 0);
    let graph_codes: Vec<&str> = graph
        .causes
        .iter()
        .map(|cause| cause.code.as_str())
        .collect();
    assert_eq!(
        graph_codes,
        ["depth-budget-exhausted", "node-budget-exhausted"]
    );
    let relation_types: Vec<&str> = graph
        .relations
        .iter()
        .map(|relation| relation.relation_type.as_str())
        .collect();
    assert_eq!(
        relation_types,
        ["eligibility-blocking", "task-has-criterion"]
    );
    assert!(
        !graph
            .relations
            .iter()
            .any(|relation| relation.relation_type == "task-dependency"),
        "depth 0 must not emit declared edges"
    );

    assert!(explanation.partial);
    assert!(!explanation.global_atomic_snapshot);
    assert!(!explanation.mutates_work);
    assert!(explanation.suggestion_does_not_reserve);
    let next_checks: Vec<&str> = explanation.next_checks.iter().map(String::as_str).collect();
    assert_eq!(
        next_checks,
        [
            "finish blocking dependencies TASK-2 first, then re-query TASK-1",
            "re-query TASK-1 with a larger maxNodes budget to list all 1 dependents",
            "record support evidence for criterion hash-alpha of TASK-1 (executed or honestly declared) and re-query",
            "re-query TASK-1 with a larger maxDepth budget to expand its dependency chain",
            "re-query TASK-1 with a larger maxNodes budget; unvisited nodes are truncated, not absent",
        ]
    );

    assert_eq!(
        render_semantic_plain(&explanation),
        "Task TASK-1 (To Do) revision rev-1\n\
         Partial: true (global atomic snapshot: false)\n\
         Eligibility: not-eligible (section partial, claim free, authorization denied, freshness fresh)\n\
         - blocked-by-dependencies [task:TASK-1] \u{2192} finish blocking dependencies TASK-2 first, then re-query TASK-1\n\
         - dependent-budget-truncated [task:TASK-1] \u{2192} re-query TASK-1 with a larger maxNodes budget to list all 1 dependents\n\
         Criterion hash-alpha [missing]: Alpha criterion\n\
         - evidence-missing [criterion:hash-alpha] \u{2192} record support evidence for criterion hash-alpha of TASK-1 (executed or honestly declared) and re-query\n\
         Graph: 1 nodes, 2 relations (section partial)\n\
         - depth-budget-exhausted [budget:maxDepth:0] \u{2192} re-query TASK-1 with a larger maxDepth budget to expand its dependency chain\n\
         - node-budget-exhausted [budget:maxNodes:1] \u{2192} re-query TASK-1 with a larger maxNodes budget; unvisited nodes are truncated, not absent\n"
    );
}
