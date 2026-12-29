//! HDB-166 (S22) characterization of the decision surface (`decisions`):
//! the repeated-promotion journey and the stability of question links
//! through the public API. This file pins, before `decisions.rs` is split
//! into private submodules (parse, links, questions, write), the visible
//! promotion result, the edited-decision preservation on repetition, the
//! canonical-spelling link criteria and their rejection reasons, the
//! parse/serialize round-trip of a promoted record, and the filesystem
//! effects of archive/restore. The refactor must keep every assertion
//! here green unchanged.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_backlog::decisions::{
    decision_id_key, decision_ids_equal, decision_matches_answer, format_source_question,
    linked_promoted_decision, normalize_decision_id, parse_decision, parse_source_question,
    serialize_decision, validated_question_decision_links, Decision, DecisionCreateInput,
    DecisionStore, DecisionUpdateInput, PromotedDecisionRejection, SourceQuestion,
};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::promotion::{promote_answer, PromoteAnswerEdits};
use hodei_boards_backlog::questions::TaskQuestion;
use hodei_boards_backlog::task::load_all_tasks;

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_root(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-decisions-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for directory in [
        "backlog/decisions",
        "backlog/archive/decisions",
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/drafts",
        "backlog/docs",
        "backlog/milestones",
    ] {
        fs::create_dir_all(root.join(directory)).expect("create fixture directory");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "project_name: \"Promote\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\nmax_column_width: 20\nremote_operations: false\nauto_commit: false\nfilesystem_only: true\nbypass_git_hooks: false\ncheck_active_branches: false\nactive_branch_days: 30\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    fs::write(
        root.join("backlog/tasks/task-1 - Export-dates.md"),
        "---\nid: TASK-1\ntitle: Export dates\nstatus: In Progress\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nupdated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\nordinal: 1000\n---\n\n## Questions & answers\n\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01T00:00:00Z by @agent\n\n> Which timezone?\n\nAnswered 2026-01-01T00:00:00Z by @alex\n\n> Use UTC.\n<!-- SECTION:QUESTIONS:END -->\n",
    )
    .expect("write task");
    root
}

fn make_question(decision_id: Option<&str>, promotion_id: Option<&str>) -> TaskQuestion {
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

fn all_decisions(store: &DecisionStore) -> Vec<Decision> {
    let mut decisions = store.list_decisions().expect("list active decisions");
    decisions.extend(
        store
            .list_archived_decisions()
            .expect("list archived decisions"),
    );
    decisions
}

#[test]
fn promoted_links_are_stable_and_match_only_the_originating_question() {
    let question = make_question(Some("decision-1"), Some("promo-1"));
    let decisions = vec![decision("TASK-1", Some("promo-1"), false)];
    let linked =
        linked_promoted_decision(&decisions, "TASK-1", &question).expect("valid promotion links");
    assert_eq!(linked.id, "decision-1");
    assert!(decision_matches_answer(linked, "TASK-1", &question));
    assert!(!decision_matches_answer(linked, "TASK-2", &question));
    assert_eq!(
        validated_question_decision_links("TASK-1", &[question.clone()], &decisions)
            .get(&1)
            .map(String::as_str),
        Some("decision-1")
    );

    // Canonical id spelling resolves the link while the validated map
    // keeps the decision id exactly as the question records it, and the
    // source task comparison ignores case.
    let canonical = make_question(Some("DECISION-01"), Some("promo-1"));
    let lowered = vec![decision("task-1", Some("promo-1"), false)];
    assert_eq!(
        linked_promoted_decision(&lowered, "TASK-1", &canonical)
            .expect("canonical spelling links")
            .id,
        "decision-1"
    );
    assert_eq!(
        validated_question_decision_links("TASK-1", &[canonical], &lowered)
            .get(&1)
            .map(String::as_str),
        Some("DECISION-01")
    );

    // A reused id whose single record points elsewhere is a mismatch,
    // not a link.
    let reused = vec![decision("TASK-2", Some("promo-other"), false)];
    assert_eq!(
        linked_promoted_decision(&reused, "TASK-1", &question),
        Err(PromotedDecisionRejection::PromotionMismatch)
    );
    assert!(!decision_matches_answer(&reused[0], "TASK-1", &question));
    assert!(validated_question_decision_links("TASK-1", &[question.clone()], &reused).is_empty());

    // Active and archived records claiming the same id are ambiguous.
    let ambiguous = vec![
        decision("TASK-1", Some("promo-1"), false),
        decision("TASK-1", Some("promo-1"), true),
    ];
    assert_eq!(
        linked_promoted_decision(&ambiguous, "TASK-1", &question),
        Err(PromotedDecisionRejection::Ambiguous)
    );
    assert!(
        validated_question_decision_links("TASK-1", &[question.clone()], &ambiguous).is_empty()
    );

    // Unpromoted questions and ids with no record link nothing; a
    // pending reservation alone is not a promoted link either.
    assert_eq!(
        linked_promoted_decision(&decisions, "TASK-1", &make_question(None, None)),
        Err(PromotedDecisionRejection::NoPromotedId)
    );
    let mut pending = make_question(None, Some("promo-1"));
    pending.pending_decision_id = Some("decision-1".to_string());
    assert_eq!(
        linked_promoted_decision(&decisions, "TASK-1", &pending),
        Err(PromotedDecisionRejection::NoPromotedId)
    );
    assert_eq!(
        linked_promoted_decision(
            &decisions,
            "TASK-1",
            &make_question(Some("decision-9"), Some("promo-9"))
        ),
        Err(PromotedDecisionRejection::NotFound)
    );

    // Canonical identity helpers shared with the link criterion.
    assert_eq!(
        decision_id_key("decision-007").as_deref(),
        Some("decision-7")
    );
    assert_eq!(decision_id_key("DECISION-2").as_deref(), Some("decision-2"));
    assert_eq!(decision_id_key(" 3 ").as_deref(), Some("decision-3"));
    assert_eq!(decision_id_key(""), None);
    assert_eq!(decision_id_key("decision-"), None);
    assert_eq!(normalize_decision_id("007"), "decision-007");
    assert_eq!(normalize_decision_id("DECISION-2"), "decision-2");
    assert!(decision_ids_equal("decision-01", "Decision-1"));
    assert!(!decision_ids_equal("decision-1", "decision-2"));
    assert!(!decision_ids_equal("", "decision-1"));

    // Source question references round-trip and refuse malformed text.
    let source = SourceQuestion {
        task_id: "TASK-1".to_string(),
        index: 2,
    };
    assert_eq!(format_source_question(&source), "TASK-1#q2");
    assert_eq!(parse_source_question("TASK-1#q2"), Some(source));
    assert_eq!(
        parse_source_question("task_1.x#q12"),
        Some(SourceQuestion {
            task_id: "task_1.x".to_string(),
            index: 12,
        })
    );
    for malformed in [
        "TASK-1",
        "TASK-1#q0",
        "TASK-1#q01",
        "TASK-1#q",
        "#q1",
        "TASK 1#q1",
        "TASK-1#q99999999999999999999",
    ] {
        assert_eq!(parse_source_question(malformed), None, "{malformed}");
    }
}

#[test]
fn repeated_promotion_journey_keeps_one_stable_link() {
    let root = unique_root("journey");
    let project = ProjectContext::open(&root).expect("open project");
    let store = DecisionStore::from_project(&project);
    assert!(store.list_decisions().expect("initial list").is_empty());
    assert_eq!(
        store.get_decision("decision-1").expect("initial lookup"),
        None
    );

    let first = promote_answer(&project, "TASK-1", 1, PromoteAnswerEdits::default())
        .expect("first promotion");
    assert_eq!(first.id, "decision-1");
    assert_eq!(first.title, "Which timezone?");
    assert_eq!(first.decision, "Use UTC.");
    assert_eq!(
        first.source_question,
        Some(SourceQuestion {
            task_id: "TASK-1".to_string(),
            index: 1,
        })
    );
    assert!(first
        .promotion_id
        .as_deref()
        .is_some_and(|id| !id.is_empty()));
    assert!(store.file_path(&first).is_file());

    let tasks = load_all_tasks(&project).expect("reload tasks");
    let task = tasks
        .iter()
        .find(|task| task.id == "TASK-1")
        .expect("task 1");
    assert_eq!(task.questions.len(), 1);
    let promoted_question = &task.questions[0];
    assert_eq!(promoted_question.decision_id.as_deref(), Some("decision-1"));
    assert!(promoted_question.pending_decision_id.is_none());
    assert_eq!(promoted_question.promotion_id, first.promotion_id);
    let stored = store
        .get_decision("decision-1")
        .expect("stored lookup")
        .expect("stored");
    assert!(decision_matches_answer(
        &stored,
        "TASK-1",
        promoted_question
    ));
    assert_eq!(
        linked_promoted_decision(&all_decisions(&store), "TASK-1", promoted_question)
            .expect("stored link")
            .id,
        "decision-1"
    );
    assert_eq!(
        validated_question_decision_links("TASK-1", &task.questions, &all_decisions(&store))
            .get(&1)
            .map(String::as_str),
        Some("decision-1")
    );

    // Parse/serialize round-trip keeps the promotion identity intact.
    let source_text = fs::read_to_string(store.file_path(&stored)).expect("read decision file");
    let parsed = parse_decision(&source_text).expect("parse stored decision");
    assert_eq!(parsed.id, first.id);
    assert_eq!(parsed.source_question, first.source_question);
    assert_eq!(parsed.promotion_id, first.promotion_id);
    let serialized = serialize_decision(&parsed, None).expect("serialize parsed decision");
    let reparsed = parse_decision(&serialized).expect("reparse serialized decision");
    assert_eq!(reparsed.id, parsed.id);
    assert_eq!(reparsed.title, parsed.title);
    assert_eq!(reparsed.decision, parsed.decision);
    assert_eq!(reparsed.source_question, parsed.source_question);
    assert_eq!(reparsed.promotion_id, parsed.promotion_id);

    // Editing the promoted decision is preserved by every repetition:
    // the same id returns with the edited title and no duplicate file.
    let edited = store
        .update_decision(DecisionUpdateInput {
            id: first.id.clone(),
            title: Some("New title".to_string()),
            ..Default::default()
        })
        .expect("edit decision");
    assert_eq!(edited.id, first.id);
    assert_eq!(edited.title, "New title");
    assert!(edited.updated_date.is_some());
    assert_eq!(edited.source_question, first.source_question);
    assert_eq!(edited.promotion_id, first.promotion_id);

    let repeated = promote_answer(
        &project,
        "TASK-1",
        1,
        PromoteAnswerEdits {
            title: Some("Do not overwrite".to_string()),
            decision: Some("Do not overwrite body".to_string()),
        },
    )
    .expect("repeat promotion");
    assert_eq!(repeated.id, first.id);
    assert_eq!(repeated.title, "New title");
    assert_eq!(repeated.decision, "Use UTC.");
    assert_eq!(store.list_decisions().expect("list after repeat").len(), 1);

    let repeated_again = promote_answer(&project, "TASK-1", 1, PromoteAnswerEdits::default())
        .expect("second repeat promotion");
    assert_eq!(repeated_again.id, first.id);
    assert_eq!(repeated_again.title, "New title");
    assert_eq!(
        store
            .list_decisions()
            .expect("list after second repeat")
            .len(),
        1
    );

    // A second unrelated decision allocates the next id, canonical
    // lookup finds it by any spelling, and listing order stays stable.
    let second = store
        .create_decision(DecisionCreateInput {
            title: "Second decision".to_string(),
            ..Default::default()
        })
        .expect("create second decision");
    assert_eq!(second.id, "decision-2");
    assert_eq!(
        store
            .get_decision("DECISION-02")
            .expect("canonical lookup")
            .expect("second by canonical id")
            .id,
        "decision-2"
    );
    let listed_ids: Vec<String> = store
        .list_decisions()
        .expect("list ordered")
        .iter()
        .map(|decision| decision.id.clone())
        .collect();
    assert_eq!(listed_ids, ["decision-1", "decision-2"]);
    assert_eq!(
        validated_question_decision_links("TASK-1", &task.questions, &all_decisions(&store))
            .get(&1)
            .map(String::as_str),
        Some("decision-1")
    );

    // Archive and restore move the same record between roots; the link
    // stays validated against active plus archived records throughout.
    let change = store
        .archive_decision("decision-1")
        .expect("archive promoted decision")
        .expect("archive change");
    assert_eq!(change.id, "decision-1");
    assert!(change.listed_as_documenting_by.is_empty());
    let archived_ids: Vec<String> = store
        .list_archived_decisions()
        .expect("list archived")
        .iter()
        .map(|decision| decision.id.clone())
        .collect();
    assert_eq!(archived_ids, ["decision-1"]);
    let archived = store
        .get_decision("decision-1")
        .expect("archived lookup")
        .expect("archived record");
    assert!(archived.archived);
    assert_eq!(
        store.content_record_project_path(&archived),
        "backlog/archive/decisions/decision-1 - New-title.md"
    );
    assert!(store.file_path(&archived).is_file());
    assert_eq!(
        validated_question_decision_links("TASK-1", &task.questions, &all_decisions(&store))
            .get(&1)
            .map(String::as_str),
        Some("decision-1")
    );

    let restored_change = store
        .restore_decision("decision-1")
        .expect("restore promoted decision")
        .expect("restore change");
    assert_eq!(restored_change.id, "decision-1");
    let restored_ids: Vec<String> = store
        .list_decisions()
        .expect("list after restore")
        .iter()
        .map(|decision| decision.id.clone())
        .collect();
    assert_eq!(restored_ids, ["decision-1", "decision-2"]);
    let restored = store
        .get_decision("decision-1")
        .expect("restored lookup")
        .expect("restored record");
    assert!(!restored.archived);
    assert_eq!(
        store.content_record_project_path(&restored),
        "backlog/decisions/decision-1 - New-title.md"
    );
    assert_eq!(
        validated_question_decision_links("TASK-1", &task.questions, &all_decisions(&store))
            .get(&1)
            .map(String::as_str),
        Some("decision-1")
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn reissued_decision_id_does_not_relink_the_old_answer() {
    let root = unique_root("reissue");
    let project = ProjectContext::open(&root).expect("open project");
    let store = DecisionStore::from_project(&project);
    let first = promote_answer(&project, "TASK-1", 1, PromoteAnswerEdits::default())
        .expect("first promotion");
    store
        .archive_decision(&first.id)
        .expect("archive")
        .expect("archive change");
    store
        .delete_decision(&first.id)
        .expect("delete")
        .expect("delete change");
    let other = store
        .create_decision(DecisionCreateInput {
            title: "Unrelated".to_string(),
            ..Default::default()
        })
        .expect("create unrelated with reissued id");
    assert_eq!(other.id, first.id);

    let error = promote_answer(&project, "TASK-1", 1, PromoteAnswerEdits::default())
        .expect_err("old link must be refused");
    assert!(error
        .to_string()
        .contains("no longer available for this answer"));
    assert!(error.to_string().contains("TASK-1#q1"));

    let tasks = load_all_tasks(&project).expect("reload tasks");
    let task = tasks
        .iter()
        .find(|task| task.id == "TASK-1")
        .expect("task 1");
    assert!(!decision_matches_answer(
        &other,
        "TASK-1",
        &task.questions[0]
    ));
    assert_eq!(
        linked_promoted_decision(&all_decisions(&store), "TASK-1", &task.questions[0]),
        Err(PromotedDecisionRejection::PromotionMismatch)
    );
    assert!(
        validated_question_decision_links("TASK-1", &task.questions, &all_decisions(&store))
            .is_empty()
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn accept_reject_and_supersede_preserve_chain_and_reason() {
    let root = unique_root("ac1-chain-reason");
    let project = ProjectContext::open(&root).expect("open project");
    let store = DecisionStore::from_project(&project);

    let d1 = store
        .create_decision(DecisionCreateInput {
            title: "Use SQLite".to_string(),
            context: Some("Local-first storage".to_string()),
            decision: Some("Store index in SQLite".to_string()),
            ..Default::default()
        })
        .expect("create d1");
    let d2 = store
        .create_decision(DecisionCreateInput {
            title: "Use XML".to_string(),
            ..Default::default()
        })
        .expect("create d2");
    let d3 = store
        .create_decision(DecisionCreateInput {
            title: "Use Flat Markdown".to_string(),
            status: Some("accepted".to_string()),
            ..Default::default()
        })
        .expect("create d3");

    // Invalid status is refused.
    let invalid = store.update_decision(DecisionUpdateInput {
        id: d1.id.clone(),
        status: Some("invented".to_string()),
        ..Default::default()
    });
    assert!(invalid.is_err(), "invalid status must be refused");

    // Accept d1 with a resolution reason.
    let accepted = store
        .update_decision(DecisionUpdateInput {
            id: d1.id.clone(),
            status: Some("accepted".to_string()),
            resolution_reason: Some("Approved after benchmark".to_string()),
            ..Default::default()
        })
        .expect("accept d1");
    assert_eq!(accepted.status, "accepted");
    assert_eq!(
        accepted.resolution_reason.as_deref(),
        Some("Approved after benchmark")
    );

    // Reject d2 with a resolution reason.
    let rejected = store
        .update_decision(DecisionUpdateInput {
            id: d2.id.clone(),
            status: Some("rejected".to_string()),
            resolution_reason: Some("High maintenance cost".to_string()),
            ..Default::default()
        })
        .expect("reject d2");
    assert_eq!(rejected.status, "rejected");
    assert_eq!(
        rejected.resolution_reason.as_deref(),
        Some("High maintenance cost")
    );

    // Supersede d1 with d3 and record why.
    let superseded = store
        .update_decision(DecisionUpdateInput {
            id: d1.id.clone(),
            status: Some("superseded".to_string()),
            superseded_by: Some(d3.id.clone()),
            resolution_reason: Some("Replaced by flat markdown source".to_string()),
            ..Default::default()
        })
        .expect("supersede d1");
    assert_eq!(superseded.status, "superseded");
    assert_eq!(superseded.superseded_by.as_deref(), Some("decision-3"));
    assert_eq!(
        superseded.resolution_reason.as_deref(),
        Some("Replaced by flat markdown source")
    );

    // Round-trip preserves resolution_reason and superseded_by.
    let raw = fs::read_to_string(store.file_path(&superseded)).expect("read d1 file");
    let reparsed = parse_decision(&raw).expect("reparse d1");
    assert_eq!(
        reparsed.resolution_reason.as_deref(),
        Some("Replaced by flat markdown source")
    );
    assert_eq!(reparsed.superseded_by.as_deref(), Some("decision-3"));

    // Both JSON (agent/MCP) and plain text (client/CLI) render the same chain and reason.
    let chain = store
        .supersession_chain(&superseded)
        .expect("resolve supersession chain");
    assert_eq!(chain.len(), 2);
    assert_eq!(chain[0].id, "decision-1");
    assert_eq!(chain[0].status, "superseded");
    assert_eq!(
        chain[0].resolution_reason.as_deref(),
        Some("Replaced by flat markdown source")
    );
    assert_eq!(chain[1].id, "decision-3");
    assert_eq!(chain[1].status, "accepted");

    // Authorization filter stops the chain at the first inaccessible link
    // without leaking its id, title, status, resolution_reason, or archived flag.
    let filtered_chain = store
        .supersession_chain_where(&superseded, |candidate| candidate.id != "decision-3")
        .expect("resolve filtered supersession chain");
    assert_eq!(filtered_chain.len(), 1);
    assert_eq!(filtered_chain[0].id, "decision-1");

    let statuses = store.configured_statuses();
    let json_view = hodei_boards_backlog::decisions::render_decision_view_json_with_chain(
        &superseded,
        &chain,
        &statuses,
    );
    let parsed_json: serde_json::Value =
        serde_json::from_str(&json_view).expect("parse decision view json");
    assert_eq!(
        parsed_json["decision"]["resolutionReason"],
        "Replaced by flat markdown source"
    );
    assert_eq!(parsed_json["decision"]["supersededBy"], "decision-3");
    assert_eq!(
        parsed_json["decision"]["supersessionChain"][0]["id"],
        "decision-1"
    );
    assert_eq!(
        parsed_json["decision"]["supersessionChain"][1]["id"],
        "decision-3"
    );
    assert_eq!(
        parsed_json["decision"]["availableStatuses"],
        serde_json::json!(statuses)
    );

    let plain_view =
        hodei_boards_backlog::decisions::format_decision_plain_text_with_chain(&superseded, &chain);
    assert!(plain_view.contains("Resolution reason: Replaced by flat markdown source"));
    assert!(plain_view.contains("Superseded by: decision-3"));
    assert!(
        plain_view.contains("Supersession chain: decision-1 (superseded) -> decision-3 (accepted)")
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rejects_cycles_archived_replacement_and_resets_stale_approval() {
    let root = unique_root("ac2-guards");
    let project = ProjectContext::open(&root).expect("open project");
    let store = DecisionStore::from_project(&project);

    let a = store
        .create_decision(DecisionCreateInput {
            title: "Decision A".to_string(),
            status: Some("accepted".to_string()),
            decision: Some("Original decision body".to_string()),
            ..Default::default()
        })
        .expect("create a");
    let b = store
        .create_decision(DecisionCreateInput {
            title: "Decision B".to_string(),
            ..Default::default()
        })
        .expect("create b");
    let c = store
        .create_decision(DecisionCreateInput {
            title: "Decision C".to_string(),
            ..Default::default()
        })
        .expect("create c");
    let d_archived = store
        .create_decision(DecisionCreateInput {
            title: "Archived replacement".to_string(),
            ..Default::default()
        })
        .expect("create archived candidate");
    store
        .archive_decision(&d_archived.id)
        .expect("archive candidate");

    // Self-supersession rejected.
    let self_err = store
        .update_decision(DecisionUpdateInput {
            id: a.id.clone(),
            superseded_by: Some(a.id.clone()),
            ..Default::default()
        })
        .expect_err("self-supersession must fail");
    assert!(self_err.to_string().contains("cannot supersede itself"));

    // Nonexistent replacement rejected.
    let missing_err = store
        .update_decision(DecisionUpdateInput {
            id: a.id.clone(),
            superseded_by: Some("decision-999".to_string()),
            ..Default::default()
        })
        .expect_err("missing replacement must fail");
    assert!(missing_err.to_string().contains("not found"));

    // Archived (inaccessible) replacement rejected.
    let archived_err = store
        .update_decision(DecisionUpdateInput {
            id: a.id.clone(),
            superseded_by: Some(d_archived.id.clone()),
            ..Default::default()
        })
        .expect_err("archived replacement must fail");
    assert!(archived_err.to_string().contains("archived"));

    // Indirect cycle A -> B -> C -> A rejected.
    store
        .update_decision(DecisionUpdateInput {
            id: a.id.clone(),
            superseded_by: Some(b.id.clone()),
            ..Default::default()
        })
        .expect("a -> b");
    store
        .update_decision(DecisionUpdateInput {
            id: b.id.clone(),
            superseded_by: Some(c.id.clone()),
            ..Default::default()
        })
        .expect("b -> c");
    let cycle_err = store
        .update_decision(DecisionUpdateInput {
            id: c.id.clone(),
            superseded_by: Some(a.id.clone()),
            ..Default::default()
        })
        .expect_err("c -> a must be rejected as a cycle");
    assert!(
        cycle_err.to_string().contains("cycle"),
        "expected cycle error, got: {cycle_err}"
    );

    // Clear supersession on A and verify stale approval behavior.
    let a_active = store
        .update_decision(DecisionUpdateInput {
            id: a.id.clone(),
            superseded_by: Some(String::new()),
            status: Some("accepted".to_string()),
            ..Default::default()
        })
        .expect("restore accepted a");
    assert_eq!(a_active.status, "accepted");

    // Non-substantive metadata edit keeps accepted.
    let a_meta = store
        .update_decision(DecisionUpdateInput {
            id: a.id.clone(),
            resolution_reason: Some("Initial sign-off".to_string()),
            ..Default::default()
        })
        .expect("metadata edit");
    assert_eq!(a_meta.status, "accepted");

    // Substantive content edit WITHOUT explicit status or preserve_approval resets to proposed.
    let a_edited = store
        .update_decision(DecisionUpdateInput {
            id: a.id.clone(),
            decision: Some("Changed decision body after approval".to_string()),
            ..Default::default()
        })
        .expect("content edit resets approval");
    assert_eq!(
        a_edited.status, "proposed",
        "editing accepted decision content must not keep a stale approval without explicit policy"
    );

    // Re-accept with explicit status on content edit.
    let a_reaccepted = store
        .update_decision(DecisionUpdateInput {
            id: a.id.clone(),
            decision: Some("Re-approved body".to_string()),
            status: Some("accepted".to_string()),
            ..Default::default()
        })
        .expect("reaccept with explicit status");
    assert_eq!(a_reaccepted.status, "accepted");

    // Content edit WITH explicit preserve_approval keeps accepted.
    let a_preserved = store
        .update_decision(DecisionUpdateInput {
            id: a.id.clone(),
            decision: Some("Clarified typo".to_string()),
            preserve_approval: true,
            ..Default::default()
        })
        .expect("edit with preserve_approval");
    assert_eq!(a_preserved.status, "accepted");

    let _ = fs::remove_dir_all(&root);
}
