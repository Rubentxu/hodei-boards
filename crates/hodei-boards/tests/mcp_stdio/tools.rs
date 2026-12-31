//! MCP tool contract tests: task, document and other tool surfaces.

use serde_json::{json, Value};

use super::*;

#[test]
fn a_tool_call_creates_a_task_and_reads_it_back() {
    let root = temporary("create");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    let created = session.call_tool(
        "task_create",
        json!({"title": "Contract task", "description": "created by the contract test"}),
    );
    assert!(session.text(&created).contains("TASK-1"));
    let viewed = session.call_tool("task_view", json!({"id": "task-1"}));
    assert!(session.text(&viewed).contains("Contract task"));
}

#[test]
fn an_unknown_tool_fails_with_a_protocol_error() {
    let root = temporary("unknown");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    let response = session.call_tool("nope_tool", json!({}));
    let error = response.get("error").expect("protocol error");
    assert_eq!(error.get("code").and_then(Value::as_i64), Some(-32602));
    assert!(error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .contains("Tool not found: nope_tool"));
}

#[test]
fn invalid_arguments_fail_with_a_validation_error() {
    let root = temporary("invalid");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();
    let response = session.call_tool("task_view", json!({}));
    assert_eq!(
        response
            .get("result")
            .and_then(|result| result.get("isError"))
            .and_then(Value::as_bool),
        Some(true)
    );
    assert!(session.text(&response).contains("Validation failed"));
}

#[test]
fn task_tools_cover_queries_edits_dependencies_and_errors() {
    let root = temporary("tasks");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();

    let created = session.call_tool(
        "task_create",
        json!({
            "title": "Alpha",
            "description": "First task",
            "status": "To Do",
            "priority": "High",
            "labels": ["backend"],
            "modifiedFiles": ["src/a.rs"]
        }),
    );
    assert!(!is_error(&created));
    assert!(session.text(&created).contains("Task TASK-1 - Alpha"));
    let second = session.call_tool(
        "task_create",
        json!({"title": "Beta", "status": "In Progress"}),
    );
    assert!(session.text(&second).contains("TASK-2"));

    let filtered = session.call_tool("task_list", json!({"status": "To Do"}));
    assert!(session.full_text(&filtered).contains("TASK-1"));
    assert!(!session.full_text(&filtered).contains("TASK-2"));

    let search = session.call_tool("task_search", json!({"query": "alpha"}));
    assert!(session.text(&search).contains("TASK-1"));
    let by_file = session.call_tool("task_search", json!({"modifiedFiles": ["src/a.rs"]}));
    assert!(session.text(&by_file).contains("TASK-1"));
    let by_priority = session.call_tool(
        "task_search",
        json!({"query": "a", "priority": "High", "limit": 1}),
    );
    assert!(session.text(&by_priority).contains("TASK-1"));
    assert!(!session.text(&by_priority).contains("TASK-2"));
    let low_priority =
        session.call_tool("task_search", json!({"query": "alpha", "priority": "Low"}));
    assert!(session
        .text(&low_priority)
        .contains("No tasks found for \"alpha\"."));
    let without_filters = session.call_tool("task_search", json!({"priority": "High"}));
    assert!(is_error(&without_filters));
    assert!(session
        .text(&without_filters)
        .contains("Search query, modifiedFiles, type filter, or project filter is required"));

    let edited = session.call_tool(
        "task_edit",
        json!({
            "id": "task-1",
            "planSet": "Plan body",
            "implementationNotes": "Implementation notes body"
        }),
    );
    assert!(!is_error(&edited));
    assert!(session.text(&edited).contains("Plan body"));
    assert!(session.text(&edited).contains("Implementation notes body"));
    let cleared = session.call_tool(
        "task_edit",
        json!({"id": "task-1", "planClear": true, "notesClear": true}),
    );
    assert!(!is_error(&cleared));
    let cleared_view = session.call_tool("task_view", json!({"id": "task-1"}));
    assert!(!session.text(&cleared_view).contains("Plan body"));
    assert!(!session
        .text(&cleared_view)
        .contains("Implementation notes body"));

    let dependency = session.call_tool(
        "task_edit",
        json!({"id": "task-2", "dependencies": ["TASK-1"]}),
    );
    assert!(!is_error(&dependency));
    let cycle = session.call_tool(
        "task_edit",
        json!({"id": "task-1", "dependencies": ["TASK-2"]}),
    );
    assert!(is_error(&cycle));
    assert_eq!(
        session.text(&cycle),
        "These dependencies would create a cycle: TASK-1 -> TASK-2 -> TASK-1"
    );
    let self_dependency = session.call_tool(
        "task_edit",
        json!({"id": "task-1", "dependencies": ["TASK-1"]}),
    );
    assert!(is_error(&self_dependency));
    assert_eq!(
        session.text(&self_dependency),
        "Task TASK-1 cannot depend on itself (\"TASK-1\" names this task)."
    );
    let missing_dependency = session.call_tool(
        "task_edit",
        json!({"id": "task-1", "dependencies": ["TASK-99"]}),
    );
    assert!(is_error(&missing_dependency));
    assert!(session
        .text(&missing_dependency)
        .contains("The following dependencies do not exist: TASK-99"));

    let missing_task = session.call_tool("task_view", json!({"id": "task-99"}));
    assert!(is_error(&missing_task));
    assert!(session
        .text(&missing_task)
        .contains("Task task-99 not found."));

    let archived = session.call_tool("task_archive", json!({"id": "task-2"}));
    assert!(!is_error(&archived));
    let listed = session.call_tool("task_list", json!({}));
    assert!(!session.full_text(&listed).contains("TASK-2"));
    let searched = session.call_tool("task_search", json!({"query": "beta"}));
    assert!(session.text(&searched).contains("TASK-2"));
    assert!(session.text(&searched).contains("archived"));
    let restored = session.call_tool("task_restore", json!({"id": "task-2"}));
    assert!(!is_error(&restored));
    let restored_list = session.call_tool("task_list", json!({}));
    assert!(session.full_text(&restored_list).contains("TASK-2"));

    let demoted = session.call_tool("task_edit", json!({"id": "task-1", "status": "Draft"}));
    assert!(!is_error(&demoted));
    assert!(
        session
            .text(&demoted)
            .starts_with("Removed references to task-1 from TASK-2.\n\n"),
        "{}",
        session.text(&demoted)
    );
    assert!(session.text(&demoted).contains("Task DRAFT-1 - Alpha"));
}

#[test]
fn document_tools_cover_formats_search_and_errors() {
    let root = temporary("documents");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();

    let created = session.call_tool(
        "document_create",
        json!({"title": "Contract Doc", "content": "Hello doc", "type": "guide", "tags": ["a"]}),
    );
    assert!(!is_error(&created));
    assert!(session
        .text(&created)
        .contains("Document created successfully."));
    assert!(session.text(&created).contains("doc-1 - Contract Doc"));
    let listed = session.call_tool("document_list", json!({}));
    assert!(session.text(&listed).contains("doc-1 - Contract Doc"));
    assert!(session
        .text(&listed)
        .contains("path: doc-1 - Contract-Doc.md"));
    let viewed = session.call_tool("document_view", json!({"id": "doc-1"}));
    assert!(session.text(&viewed).contains("Hello doc"));
    let searched = session.call_tool("document_search", json!({"query": "hello"}));
    assert!(session.text(&searched).contains("doc-1 - Contract Doc"));
    assert!(session.text(&searched).contains("[score "));
    let updated = session.call_tool(
        "document_update",
        json!({"id": "doc-1", "content": "Updated body"}),
    );
    assert!(session
        .text(&updated)
        .contains("Document updated successfully."));
    assert!(session.text(&updated).contains("Updated body"));

    let delete_active = session.call_tool("document_delete", json!({"id": "doc-1"}));
    assert!(is_error(&delete_active));
    assert!(session
        .text(&delete_active)
        .contains("Document doc-1 is not archived."));
    let archived = session.call_tool("document_archive", json!({"id": "doc-1"}));
    assert!(session.text(&archived).contains("Archived document doc-1."));
    let archived_view = session.call_tool("document_view", json!({"id": "doc-1"}));
    assert!(session
        .text(&archived_view)
        .contains("This document is archived and read-only."));
    let restored = session.call_tool("document_restore", json!({"id": "doc-1"}));
    assert!(session.text(&restored).contains("Restored document doc-1."));
    let archived_again = session.call_tool("document_archive", json!({"id": "doc-1"}));
    assert!(!is_error(&archived_again));
    let deleted = session.call_tool("document_delete", json!({"id": "doc-1"}));
    assert!(!is_error(&deleted));
    let gone = session.call_tool("document_view", json!({"id": "doc-1"}));
    assert!(is_error(&gone));
    let missing = session.call_tool("document_view", json!({"id": "doc-99"}));
    assert!(is_error(&missing));
    assert_eq!(session.text(&missing), "Document not found: doc-99");
}

#[test]
fn milestone_decision_and_dod_tools_keep_parity() {
    let root = temporary("families");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();

    let added = session.call_tool(
        "milestone_add",
        json!({"name": "Release", "dueDate": "2026-12-31"}),
    );
    assert!(session
        .text(&added)
        .contains("Created milestone \"Release\" (m-0)."));
    assert!(session.text(&added).contains("Due: 2026-12-31"));
    let listed = session.call_tool("milestone_list", json!({}));
    assert!(session
        .text(&listed)
        .contains("  - m-0: Release (due 2026-12-31)"));
    let renamed = session.call_tool(
        "milestone_rename",
        json!({"from": "Release", "to": "Release 2", "dueDate": null}),
    );
    assert!(session
        .text(&renamed)
        .contains("Renamed milestone \"Release\" (m-0) → \"Release 2\" (m-0)."));
    assert!(session
        .text(&renamed)
        .contains("Cleared milestone due date."));
    let archived = session.call_tool("milestone_archive", json!({"name": "Release 2"}));
    assert!(session
        .text(&archived)
        .contains("Archived milestone \"Release 2\" (m-0)."));
    let missing_milestone = session.call_tool("milestone_remove", json!({"name": "Nope"}));
    assert!(is_error(&missing_milestone));

    let created = session.call_tool("decision_create", json!({"title": "D3"}));
    assert!(session
        .text(&created)
        .contains("Created decision decision-1"));
    let viewed = session.call_tool("decision_view", json!({"id": "decision-1"}));
    assert!(session.text(&viewed).contains("D3"));
    let updated = session.call_tool(
        "decision_update",
        json!({"id": "decision-1", "title": "D3b"}),
    );
    assert!(session
        .text(&updated)
        .contains("Updated decision decision-1"));
    let empty_update = session.call_tool("decision_update", json!({"id": "decision-1"}));
    assert!(is_error(&empty_update));
    assert_eq!(
        session.text(&empty_update),
        "Provide at least one decision field to update."
    );
    let missing_decision = session.call_tool("decision_view", json!({"id": "decision-99"}));
    assert!(is_error(&missing_decision));
    assert_eq!(
        session.text(&missing_decision),
        "Decision not found: decision-99"
    );

    let upserted = session.call_tool(
        "definition_of_done_defaults_upsert",
        json!({"items": [" one ", "", " two "]}),
    );
    assert!(session
        .text(&upserted)
        .contains("Updated project Definition of Done defaults."));
    assert!(session.text(&upserted).contains("  1. one\n  2. two"));
    let fetched = session.call_tool("definition_of_done_defaults_get", json!({}));
    assert!(session
        .text(&fetched)
        .contains("Project Definition of Done defaults (2):"));
    assert!(session.text(&fetched).contains("  1. one\n  2. two"));
    let created_task = session.call_tool("task_create", json!({"title": "After defaults"}));
    assert!(!is_error(&created_task));
    assert!(session.text(&created_task).contains("TASK-1"));
    let viewed_task = session.call_tool("task_view", json!({"id": "task-1"}));
    assert!(session.text(&viewed_task).contains("- [ ] #1 one"));
}

#[test]
fn questions_decisions_and_delete_tools_keep_parity() {
    let root = temporary("questions-delete");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();

    let created = session.call_tool("task_create", json!({"title": "Probe questions"}));
    assert!(!is_error(&created));
    assert!(session.text(&created).contains("TASK-1"));

    let empty_decisions = session.call_tool("decision_list", json!({}));
    assert!(!is_error(&empty_decisions));
    assert_eq!(session.text(&empty_decisions), "No decisions found.");

    let asked = session.call_tool("task_ask", json!({"id": "TASK-1", "body": "Which store?"}));
    assert!(!is_error(&asked));
    assert!(session.text(&asked).contains("Which store?"));

    let answered = session.call_tool(
        "task_answer",
        json!({"id": "TASK-1", "number": 1, "body": "Shared store."}),
    );
    assert!(!is_error(&answered));
    assert!(session.text(&answered).contains("Shared store."));

    let promoted = session.call_tool("task_promote_answer", json!({"id": "TASK-1", "number": 1}));
    assert!(!is_error(&promoted));
    assert!(session
        .text(&promoted)
        .contains("decision-1 - Which store?"));

    let viewed_promoted = session.call_tool("task_view", json!({"id": "TASK-1"}));
    assert!(!is_error(&viewed_promoted));
    assert!(session
        .text(&viewed_promoted)
        .contains("Project decision: decision-1"));

    let listed = session.call_tool("decision_list", json!({}));
    assert!(!is_error(&listed));
    assert_eq!(
        session.text(&listed),
        "decision-1 - Which store? (proposed)"
    );

    let delete_active = session.call_tool("task_delete", json!({"id": "TASK-1"}));
    assert!(is_error(&delete_active));
    assert!(session.text(&delete_active).contains(
        "Task TASK-1 is not archived. A task must be archived before it can be deleted."
    ));

    let archived = session.call_tool("task_archive", json!({"id": "TASK-1"}));
    assert!(!is_error(&archived));

    let deleted = session.call_tool("task_delete", json!({"id": "TASK-1"}));
    assert!(!is_error(&deleted));
    assert_eq!(session.text(&deleted), "Deleted task TASK-1.");

    let gone = session.call_tool("task_view", json!({"id": "TASK-1"}));
    assert!(is_error(&gone));
    assert_eq!(session.text(&gone), "Task TASK-1 not found.");
}

#[test]
fn mcp_view_and_dossier_capsule_agree_on_promoted_decision_links() {
    // (tag, question promotion, decision source, decision promotion,
    // archived duplicate, linked)
    let scenarios: [(&str, &str, &str, &str, bool, bool); 3] = [
        (
            "promoted-link",
            "promo-mcp-linked",
            "TASK-1#q1",
            "promo-mcp-linked",
            false,
            true,
        ),
        (
            "reused-decision-id",
            "promo-mcp-mine",
            "TASK-2#q1",
            "promo-mcp-other",
            false,
            false,
        ),
        (
            "ambiguous-decision-id",
            "promo-mcp-ambiguous",
            "TASK-1#q1",
            "promo-mcp-ambiguous",
            true,
            false,
        ),
    ];
    for (tag, question_promo, source, decision_promo, archived_duplicate, linked) in scenarios {
        let root = temporary(tag);
        let root = project(&root);
        std::fs::write(
            root.join("backlog/config.yml"),
            "project_name: \"Contract\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"TASK\"\nauto_commit: false\nfilesystem_only: true\n",
        )
        .expect("write config");
        std::fs::write(
            root.join("backlog/tasks/task-1 - Export-dates.md"),
            format!(
                "---\nid: TASK-1\ntitle: Export dates\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Questions & answers\n\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01T00:00:00Z\n\n> Which timezone?\n\nAnswered 2026-01-02T00:00:00Z\n\n> Use UTC.\n\nDecision: decision-1 <!-- promotion: {question_promo} -->\n<!-- SECTION:QUESTIONS:END -->\n"
            ),
        )
        .expect("write task");
        let decision_text = format!(
            "---\nid: decision-1\ntitle: The new rule\nstatus: proposed\ndate: '2026-01-01T00:00:00Z'\nsource_question: {source}\nanswer_promotion: {decision_promo}\n---\n\n## Context\n\n<!-- SECTION:CONTEXT:BEGIN -->\nCtx.\n<!-- SECTION:CONTEXT:END -->\n\n## Decision\n\n<!-- SECTION:DECISION:BEGIN -->\nUse UTC.\n<!-- SECTION:DECISION:END -->\n\n## Consequences\n\n<!-- SECTION:CONSEQUENCES:BEGIN -->\n<!-- SECTION:CONSEQUENCES:END -->\n"
        );
        std::fs::write(
            root.join("backlog/decisions/decision-1 - The-new-rule.md"),
            &decision_text,
        )
        .expect("write decision");
        if archived_duplicate {
            std::fs::write(
                root.join("backlog/archive/decisions/decision-1 - The-new-rule.md"),
                &decision_text,
            )
            .expect("write archived duplicate");
        }

        let mut session = Session::start(&root);
        session.initialize();
        let viewed = session.call_tool("task_view", json!({"id": "TASK-1"}));
        assert!(!is_error(&viewed), "{tag}: {viewed}");
        let view_text = session.text(&viewed);
        let capsule = session.call_tool("task_context_capsule", json!({"id": "TASK-1"}));
        assert!(!is_error(&capsule), "{tag}: {capsule}");
        drop(session);

        let dossier_output = Command::new(env!("CARGO_BIN_EXE_hodei-boards"))
            .current_dir(&root)
            .env_remove("BACKLOG_CWD")
            .env("NO_COLOR", "1")
            .args(["dossier", "TASK-1", "--json"])
            .output()
            .expect("run dossier");
        assert!(
            dossier_output.status.success(),
            "{tag}: {}",
            String::from_utf8_lossy(&dossier_output.stderr)
        );
        let dossier: Value = serde_json::from_slice(&dossier_output.stdout).expect("dossier JSON");
        let dossier_linked = dossier["observed"]["questions"][0]["decisionId"].as_str();
        let dossier_decisions = dossier["observed"]["decisions"]
            .as_array()
            .expect("dossier decisions");
        if linked {
            assert!(
                view_text.contains("Project decision: decision-1"),
                "{tag}: {view_text}"
            );
            assert_eq!(dossier_linked, Some("decision-1"), "{tag}");
            assert_eq!(dossier_decisions.len(), 1, "{tag}");
        } else {
            assert!(
                view_text.contains("Project decision unavailable"),
                "{tag}: {view_text}"
            );
            assert_eq!(dossier_linked, None, "{tag}");
            assert!(dossier_decisions.is_empty(), "{tag}: {dossier_decisions:?}");
        }
    }
}

/// HDB-351: the MCP task_edit surface speaks the same tri-state
/// patch as every other surface — an absent dueDate/milestone
/// keeps the current value, a string sets it, and null clears
/// it (a set-and-clear contradiction is unrepresentable here).
/// A stale expectedRevision refuses without altering the file.
#[test]
fn task_edit_due_date_and_milestone_patch_matrix() {
    let root = temporary("patch-matrix");
    let root = project(&root);
    let mut session = Session::start(&root);
    session.initialize();

    let read_task_file = |root: &Path| -> String {
        let tasks = root.join("backlog/tasks");
        let mut combined = String::new();
        for entry in std::fs::read_dir(&tasks).expect("tasks dir") {
            let entry = entry.expect("task entry");
            combined.push_str(&std::fs::read_to_string(entry.path()).expect("read task"));
        }
        combined
    };

    let created = session.call_tool(
        "task_create",
        json!({"title": "Dated", "dueDate": "2026-01-15", "milestone": "Release"}),
    );
    assert!(!is_error(&created), "{}", session.text(&created));
    let before = read_task_file(&root);
    assert!(before.contains("due_date"), "{before}");
    assert!(before.contains("2026-01-15"), "{before}");

    // Omission keeps both fields.
    let kept = session.call_tool(
        "task_edit",
        json!({"id": "task-1", "title": "Dated Kept"}),
    );
    assert!(!is_error(&kept), "{}", session.text(&kept));
    let text = read_task_file(&root);
    assert!(text.contains("2026-01-15"), "keep must preserve due date: {text}");
    assert!(text.contains("Release"), "keep must preserve milestone: {text}");

    // Strings set both fields.
    let set = session.call_tool(
        "task_edit",
        json!({"id": "task-1", "dueDate": "2026-02-01", "milestone": "Other"}),
    );
    assert!(!is_error(&set), "{}", session.text(&set));
    let text = read_task_file(&root);
    assert!(text.contains("2026-02-01"), "set must replace due date: {text}");
    assert!(text.contains("Other"), "set must replace milestone: {text}");

    // Nulls clear both fields.
    let cleared = session.call_tool(
        "task_edit",
        json!({"id": "task-1", "dueDate": null, "milestone": null}),
    );
    assert!(!is_error(&cleared), "{}", session.text(&cleared));
    let text = read_task_file(&root);
    assert!(!text.contains("due_date"), "clear must drop due date: {text}");
    assert!(!text.contains("milestone:"), "clear must drop milestone: {text}");

    // A stale expected revision refuses and alters nothing.
    let before = read_task_file(&root);
    let stale = session.call_tool(
        "task_edit",
        json!({
            "id": "task-1",
            "dueDate": "2026-03-01",
            "expectedRevision": "0".repeat(64)
        }),
    );
    assert!(is_error(&stale), "{}", session.text(&stale));
    assert_eq!(
        read_task_file(&root),
        before,
        "a stale MCP edit must not alter the file"
    );
}
