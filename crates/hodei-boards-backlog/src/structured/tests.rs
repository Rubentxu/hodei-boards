use super::*;

const LITERAL_NOTES: &str = "The section ends at <!-- SECTION:NOTES:END --> on disk.\n\n <!-- SECTION:NOTES:END -->\n\n```\n<!-- SECTION:DESCRIPTION:BEGIN -->\nstill fenced\n```";

#[test]
fn section_input_rejects_own_markers_and_accepts_literals() {
    let error = assert_section_input_has_no_marker_lines(
        Some("x\n<!-- SECTION:NOTES:END -->\ny"),
        StructuredKey::ImplementationNotes,
    )
    .expect_err("reserved marker line");
    assert_eq!(
            error,
            "Implementation Notes content cannot contain the reserved marker line \"<!-- SECTION:NOTES:END -->\". Indent it with a space to include it as literal text."
        );
    assert!(assert_section_input_has_no_marker_lines(
        Some(LITERAL_NOTES),
        StructuredKey::ImplementationNotes
    )
    .is_ok());
    assert!(assert_section_input_has_no_marker_lines(
        Some("inline mention <!-- SECTION:DESCRIPTION:BEGIN -->"),
        StructuredKey::Description
    )
    .is_ok());
}

#[test]
fn fenced_sentinel_examples_do_not_become_section_boundaries() {
    let notes = [
        "intro",
        "",
        "```",
        "<!-- SECTION:DESCRIPTION:BEGIN -->",
        "",
        "",
        "still fenced",
        "```",
        "outro",
    ]
    .join("\n");
    let content = update_structured_sections(
        "# Task\n\nInitial description",
        &StructuredSections {
            description: None,
            implementation_plan: None,
            implementation_notes: Some(notes.clone()),
            final_summary: None,
        },
    )
    .expect("write notes");
    let sections = get_structured_sections(&content);
    assert_eq!(
        sections.implementation_notes.as_deref(),
        Some(notes.as_str())
    );

    let unterminated = ["intro", "", "```", "opened", "", "", "still fenced"].join("\n");
    let summary = ["alpha", "", "", "", "beta"].join("\n");
    let content = update_structured_sections(
        "# Task\n\nInitial description",
        &StructuredSections {
            description: None,
            implementation_plan: None,
            implementation_notes: Some(unterminated.clone()),
            final_summary: Some(summary),
        },
    )
    .expect("write notes and summary");
    let sections = get_structured_sections(&content);
    assert_eq!(
        sections.implementation_notes.as_deref(),
        Some(unterminated.as_str())
    );
    assert_eq!(sections.final_summary.as_deref(), Some("alpha\n\nbeta"));
}

#[test]
fn fenced_checklist_examples_are_not_parsed_as_sections() {
    let content = [
        "## Description",
        "",
        "```markdown",
        "<!-- AC:BEGIN -->",
        "- [ ] #1 example in fence",
        "<!-- AC:END -->",
        "```",
        "",
        "## Acceptance Criteria",
        "<!-- AC:BEGIN -->",
        "- [ ] #1 real one",
        "- [x] #2 real two",
        "<!-- AC:END -->",
    ]
    .join("\n");
    let parsed = parse_all_checklist_items(&content, ChecklistKind::AcceptanceCriteria);
    assert_eq!(
        parsed,
        vec![
            ChecklistItem {
                index: 1,
                text: "real one".to_string(),
                checked: false,
            },
            ChecklistItem {
                index: 2,
                text: "real two".to_string(),
                checked: true,
            },
        ]
    );
    let updated = update_checklist_content(
        &content,
        &[
            ChecklistItem {
                index: 1,
                text: "real two".to_string(),
                checked: true,
            },
            ChecklistItem {
                index: 2,
                text: "real one".to_string(),
                checked: false,
            },
        ],
        ChecklistKind::AcceptanceCriteria,
    )
    .expect("update checklist");
    assert!(updated.contains("<!-- AC:BEGIN -->\n- [ ] #1 example in fence\n<!-- AC:END -->"));
    assert!(updated.contains("- [x] #1 real two\n- [ ] #2 real one"));
}

#[test]
fn legacy_checklist_items_are_reindexed_sequentially() {
    let content = "## Acceptance Criteria\n- [ ] alpha\n- [x] beta\n";
    assert_eq!(
        parse_all_checklist_items(content, ChecklistKind::AcceptanceCriteria),
        vec![
            ChecklistItem {
                index: 1,
                text: "alpha".to_string(),
                checked: false,
            },
            ChecklistItem {
                index: 2,
                text: "beta".to_string(),
                checked: true,
            },
        ]
    );
}

#[test]
fn malformed_checkbox_marks_are_rejected_only_inside_sections() {
    let bad = "## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [~] #1 bad\n<!-- AC:END -->\n";
    let error = assert_valid_checklist_marks(bad, ChecklistKind::AcceptanceCriteria)
        .expect_err("malformed mark");
    assert!(
        error.contains(
            "Invalid Acceptance Criteria checkbox mark in row \"- [~] #1 bad\". Use [ ] or [x]."
        ),
        "unexpected error: {error}"
    );
    let fenced = "## Description\n\n```\n- [~] #1 example\n```\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 good\n<!-- AC:END -->\n";
    assert!(assert_valid_checklist_marks(fenced, ChecklistKind::AcceptanceCriteria).is_ok());
}

#[test]
fn comments_roundtrip_preserves_author_and_timestamp() {
    let (body, author, created) =
        validate_comment_input("Review note", Some("alice"), Some("2026-01-01T10:00:00Z"))
            .expect("valid comment");
    assert_eq!(body, "Review note");
    assert_eq!(author.as_deref(), Some("alice"));
    assert_eq!(created.as_deref(), Some("2026-01-01T10:00:00Z"));
    assert!(validate_comment_input("first\n---\nsecond", None, None)
        .expect_err("delimiter")
        .contains("standalone '---' delimiter"));
    assert!(
        validate_comment_input("<!-- COMMENTS:BEGIN -->", None, None)
            .expect_err("marker")
            .contains("Backlog comment markers")
    );

    let content = "## Description\n\nBody\n\n## Implementation Notes\n\n<!-- SECTION:NOTES:BEGIN -->\nNotes\n<!-- SECTION:NOTES:END -->\n";
    let comments = vec![
        TaskComment {
            index: 1,
            body: "Review note".to_string(),
            created_date: "2026-01-01T10:00:00Z".to_string(),
            author: Some("alice".to_string()),
        },
        TaskComment {
            index: 2,
            body: "Second".to_string(),
            created_date: "2026-01-02T10:00:00Z".to_string(),
            author: None,
        },
    ];
    let updated = update_comments_content(content, &comments).expect("comments");
    assert_eq!(parse_comments(&updated), comments);
    let cleared = update_comments_content(&updated, &[]).expect("clear comments");
    assert!(parse_comments(&cleared).is_empty());
    assert!(!cleared.contains("## Comments"));
    assert!(cleared.contains("Notes"));

    let compact = [
        "## Description",
        "",
        "Task description",
        "",
        "## Comments",
        "",
        "<!-- COMMENTS:BEGIN -->",
        "author: Alex",
        "created: 2026-06-07 21:21",
        "---",
        "test",
        "---",
        "",
        "author: Codex",
        "created: 2026-06-07 21:22",
        "---",
        "second comment",
        "---",
        "<!-- COMMENTS:END -->",
    ]
    .join("\n");
    let parsed = parse_comments(&compact);
    assert_eq!(parsed.len(), 2);
    assert_eq!(parsed[0].index, 1);
    assert_eq!(parsed[0].body, "test");
    assert_eq!(parsed[0].author.as_deref(), Some("Alex"));
    assert_eq!(parsed[0].created_date, "2026-06-07 21:21");
    assert_eq!(parsed[1].index, 2);
    assert_eq!(parsed[1].body, "second comment");
    assert_eq!(parsed[1].author.as_deref(), Some("Codex"));
}

#[test]
fn repeated_criteria_sections_and_comment_blocks_roundtrip() {
    let repeated = [
        "## Acceptance Criteria",
        "",
        "<!-- AC:BEGIN -->",
        "- [ ] #1 first",
        "- [x] #7 second",
        "<!-- AC:END -->",
        "",
        "## Acceptance Criteria",
        "",
        "<!-- AC:BEGIN -->",
        "- [ ] #3 first",
        "- [x] #4 third",
        "<!-- AC:END -->",
        "",
    ]
    .join("\n");
    let expected = vec![
        ChecklistItem {
            index: 1,
            text: "first".to_string(),
            checked: false,
        },
        ChecklistItem {
            index: 2,
            text: "second".to_string(),
            checked: true,
        },
        ChecklistItem {
            index: 3,
            text: "first".to_string(),
            checked: false,
        },
        ChecklistItem {
            index: 4,
            text: "third".to_string(),
            checked: true,
        },
    ];
    assert_eq!(
        parse_all_checklist_items(&repeated, ChecklistKind::AcceptanceCriteria),
        expected
    );

    let updated = update_checklist_content(&repeated, &expected, ChecklistKind::AcceptanceCriteria)
        .expect("repeated criteria sections");
    assert_eq!(updated.matches("<!-- AC:BEGIN -->").count(), 1);
    assert_eq!(
        parse_all_checklist_items(&updated, ChecklistKind::AcceptanceCriteria),
        expected
    );

    let content = "## Description\n\nBody\n";
    let comments = vec![
        TaskComment {
            index: 7,
            body: "Alpha note\nsecond line".to_string(),
            created_date: "2026-01-01T10:00:00Z".to_string(),
            author: Some("alice".to_string()),
        },
        TaskComment {
            index: 0,
            body: "Beta".to_string(),
            created_date: String::new(),
            author: None,
        },
        TaskComment {
            index: 3,
            body: "Gamma again\n\nwith blank".to_string(),
            created_date: "2026-01-03".to_string(),
            author: Some("  bob   smith ".to_string()),
        },
    ];
    let expected_comments = vec![
        TaskComment {
            index: 1,
            body: "Alpha note\nsecond line".to_string(),
            created_date: "2026-01-01T10:00:00Z".to_string(),
            author: Some("alice".to_string()),
        },
        TaskComment {
            index: 2,
            body: "Beta".to_string(),
            created_date: String::new(),
            author: None,
        },
        TaskComment {
            index: 3,
            body: "Gamma again\n\nwith blank".to_string(),
            created_date: "2026-01-03".to_string(),
            author: Some("bob smith".to_string()),
        },
    ];
    let updated = update_comments_content(content, &comments).expect("comment blocks");
    assert_eq!(parse_comments(&updated), expected_comments);
    let rewritten = update_comments_content(&updated, &comments).expect("comment blocks again");
    assert_eq!(parse_comments(&rewritten), expected_comments);
}

#[test]
fn shared_body_analysis_matches_individual_readers() {
    let body = "\
## Description\n<!-- SECTION:DESCRIPTION:BEGIN -->\nShared description.\n<!-- SECTION:DESCRIPTION:END -->\n\n\
## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 First criterion\n- [x] #2 Second criterion\n<!-- AC:END -->\n\n\
## Definition of Done\n<!-- DOD:BEGIN -->\n- [x] #1 Done item\n<!-- DOD:END -->\n\n\
## Comments\n<!-- COMMENTS:BEGIN -->\nauthor: Ana\ncreated: 2026-01-01\n\n---\n\nShared comment.\n\n---\n<!-- COMMENTS:END -->\n";
    for candidate in [body.to_string(), body.replace('\n', "\r\n")] {
        let analysis = analyze_task_body(&candidate);
        assert_eq!(analysis.sections, get_structured_sections(&candidate));
        assert_eq!(
            analysis.acceptance_criteria_items,
            parse_all_checklist_items(&candidate, ChecklistKind::AcceptanceCriteria)
        );
        assert_eq!(
            analysis.definition_of_done_items,
            parse_all_checklist_items(&candidate, ChecklistKind::DefinitionOfDone)
        );
        assert_eq!(analysis.comments, parse_comments(&candidate));
        assert_eq!(
            analysis.sections.description.as_deref(),
            Some("Shared description.")
        );
        assert_eq!(analysis.acceptance_criteria_items.len(), 2);
        assert_eq!(analysis.definition_of_done_items.len(), 1);
        assert_eq!(analysis.comments.len(), 1);
    }
}

#[test]
fn shared_body_analysis_keeps_ambiguous_and_foreign_sentinels_out() {
    // Negative control: a repeated AC begin is ambiguous, so the
    // shared analysis must yield no acceptance criteria at all.
    let ambiguous = "\
## Description\n<!-- SECTION:DESCRIPTION:BEGIN -->\nDesc.\n<!-- SECTION:DESCRIPTION:END -->\n\n\
## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 One\n<!-- AC:BEGIN -->\n- [ ] #2 Two\n<!-- AC:END -->\n";
    let analysis = analyze_task_body(ambiguous);
    assert!(analysis.acceptance_criteria_items.is_empty());
    assert_eq!(analysis.sections.description.as_deref(), Some("Desc."));

    // Foreign control: AC markers inside the Description sentinel
    // body stay description text and never become criteria.
    let foreign = "\
## Description\n<!-- SECTION:DESCRIPTION:BEGIN -->\nText before.\n<!-- AC:BEGIN -->\n- [ ] #1 Fake\n<!-- AC:END -->\nText after.\n<!-- SECTION:DESCRIPTION:END -->\n";
    let analysis = analyze_task_body(foreign);
    assert!(analysis.acceptance_criteria_items.is_empty());
    let description = analysis.sections.description.expect("description");
    assert!(description.contains("<!-- AC:BEGIN -->"));
    assert!(description.contains("- [ ] #1 Fake"));
}
