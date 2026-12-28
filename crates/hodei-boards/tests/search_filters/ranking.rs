//! Ranking of search results: the Fuse-compatible core scores and match
//! ranges, the identifier variants, the shared index order and the
//! numeric task-id ordering. The shared fixtures live in the parent module.

use super::*;

#[test]
fn fuse_core_reproduces_the_scores_of_the_reference_build() {
    let docs = reference_corpus();
    let hits = fuse::search(&docs, "auth", &task_keys(), &options());

    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].index, 0);
    assert!((score_of(&hits[0]) - 0.054575786109127104).abs() < 1e-15);
    assert_eq!(hits[1].index, 2);
    assert!((score_of(&hits[1]) - 0.22619253135551887).abs() < 1e-15);
}

#[test]
fn fuse_core_reproduces_the_match_ranges_of_the_reference_build() {
    let docs = reference_corpus();
    let hits = fuse::search(&docs, "auth", &task_keys(), &options());

    let keys: Vec<&str> = hits[0]
        .matches
        .iter()
        .map(|found| found.key.as_str())
        .collect();
    assert_eq!(keys, vec!["title", "bodyText", "modifiedFiles"]);
    assert_eq!(hits[0].matches[0].indices, vec![(0, 3)]);
    assert_eq!(hits[0].matches[1].indices, vec![(54, 57), (67, 70)]);
    assert_eq!(hits[0].matches[2].indices, vec![(4, 7)]);
}

#[test]
fn fuse_core_ranks_an_approximate_identifier_below_an_exact_one() {
    let docs = reference_corpus();
    let hits = fuse::search(&docs, "TASK-1", &task_keys(), &options());

    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].index, 0);
    assert!((score_of(&hits[0]) - 0.0000035915635610538072).abs() < 1e-18);
    assert_eq!(hits[1].index, 1);
    assert_eq!(hits[2].index, 2);
    assert!((score_of(&hits[1]) - score_of(&hits[2])).abs() < 1e-15);
}

#[test]
fn fuse_core_finds_a_task_by_its_numeric_identifier_segment() {
    let docs = reference_corpus();
    let hits = fuse::search(&docs, "1", &task_keys(), &options());

    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].index, 0);
    assert!((score_of(&hits[0]) - 0.003938606817470889).abs() < 1e-15);
    assert_eq!(hits[0].matches[0].indices, vec![(5, 5)]);
}

#[test]
fn fuse_core_reports_no_hit_when_the_query_does_not_match() {
    let docs = reference_corpus();
    let hits = fuse::search(&docs, "zzz", &task_keys(), &options());

    assert!(hits.is_empty());
}

#[test]
fn fuse_core_matches_unicode_titles_with_the_same_ranges_as_the_original() {
    let docs = reference_corpus();
    let hits = fuse::search(&docs, "busqueda", &task_keys(), &options());

    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].index, 1);
    assert!((score_of(&hits[0]) - 0.22619253135551887).abs() < 1e-15);
    assert_eq!(hits[0].matches[0].indices, vec![(0, 7)]);
}

#[test]
fn fuse_core_resolves_ties_in_the_order_of_the_corpus() {
    let docs = vec![
        field("Same Title", "Same body.", "TASK-1", &["TASK-1"], &[]),
        field("Same Title", "Same body.", "TASK-2", &["TASK-2"], &[]),
    ];
    let hits = fuse::search(&docs, "same", &task_keys(), &options());

    assert_eq!(hits.len(), 2);
    assert!((score_of(&hits[0]) - score_of(&hits[1])).abs() < 1e-18);
    assert_eq!(hits[0].index, 0);
    assert_eq!(hits[1].index, 1);
}

#[test]
fn id_variants_cover_the_original_the_lowercase_form_and_every_segment() {
    assert_eq!(
        create_task_id_search_variants("TASK-1"),
        vec!["TASK-1".to_string(), "task-1".to_string(), "1".to_string()]
    );
    assert_eq!(
        create_task_id_search_variants("task-2.1"),
        vec![
            "task-2.1".to_string(),
            "task-2.1".to_string(),
            "task-2.1".to_string(),
            "task-2.1".to_string(),
            "2.1".to_string(),
            "2".to_string(),
            "1".to_string(),
        ]
        .into_iter()
        .fold(Vec::new(), |mut unique: Vec<String>, value: String| {
            if !unique.contains(&value) {
                unique.push(value);
            }
            unique
        })
    );
    assert_eq!(
        create_task_id_search_variants("ABC"),
        vec!["ABC".to_string(), "abc".to_string()]
    );
}

#[test]
fn task_search_keeps_the_tasks_that_match_the_query() {
    let tasks = vec![
        task_from(&task_markdown(
            "TASK-1",
            "Authentication Service",
            "backend",
            "Login body.",
        )),
        task_from(&task_markdown(
            "TASK-2",
            "Documentation",
            "ui",
            "Docs body.",
        )),
    ];

    let matched = search_tasks(&tasks, "auth", &TaskFilterOptions::default());
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].id, "TASK-1");

    let empty = search_tasks(&tasks, "   ", &TaskFilterOptions::default());
    assert_eq!(empty.len(), 2);
}

#[test]
fn the_shared_index_keeps_the_type_and_the_order_of_every_record() {
    let tasks = vec![task_from(&task_markdown(
        "TASK-1",
        "Authentication Service",
        "backend",
        "Login body.",
    ))];
    let corpus = SearchCorpus {
        tasks: &tasks,
        documents: &[],
        decisions: &[],
    };

    let results = search_corpus(
        &corpus,
        "auth",
        SearchTypes::default(),
        &TaskFilterOptions::default(),
        None,
    );

    assert_eq!(results.len(), 1);
    assert_eq!(results[0].entity.kind(), SearchResultKind::Task);
    assert!(matches!(results[0].entity, SearchEntity::Task(_)));
    assert!(results[0].score.is_some());
}

#[test]
fn the_search_surface_reports_every_kind_with_its_score() {
    let project = fixture_project("kinds");
    let output = run(&project, &["search", "--plain"]);
    let text = stdout(&output);

    assert!(output.status.success(), "{text}");
    assert!(text.contains("Tasks:"));
    assert!(text.contains("Documents:"));
    assert!(text.contains("Decisions:"));
    assert!(text.contains("TASK-1 - Authentication Service (To Do) [HIGH]"));
    assert!(text.contains("doc-1 - Arquitectura del Portal"));
    assert!(text.contains("decision-1 - Adoptar Fuse para la Busqueda"));
}

#[test]
fn the_document_search_surface_lists_the_documents_of_the_shared_index() {
    let project = fixture_project("doc-search");
    let output = run(&project, &["doc", "search", "Arquitectura"]);
    let text = stdout(&output);

    assert!(output.status.success(), "{text}");
    assert!(text.contains("Documents:"));
    assert!(text.contains("doc-1 - Arquitectura del Portal"));
    assert!(text
        .contains("(path: doc-1 - Arquitectura del Portal.md, type: architecture, tags: portal)"));
    assert!(text.contains("View: backlog doc view doc-1"));
}

#[test]
fn the_search_surface_orders_the_corpus_by_numeric_task_id() {
    let project = unique_project("numeric-order");
    for (index, (id, title, body)) in [
        ("TASK-20", "Other twenty", "Other body."),
        ("TASK-2", "Empate real", "Same title and body for the tie."),
        ("TASK-11", "Other eleven", "Other body."),
        ("TASK-10", "Empate real", "Same title and body for the tie."),
        ("TASK-1", "Other one", "Other body."),
    ]
    .iter()
    .enumerate()
    {
        write_file(
            &project,
            &format!("backlog/tasks/task-{id} - {index}.md"),
            &format!(
                "---\nid: {id}\ntitle: {title}\nstatus: To Do\ncreated_date: '2026-01-01T00:00:00Z'\ndependencies: []\n---\n\n## Description\n\n{body}\n"
            ),
        );
    }
    let empty = run(&project, &["search", "--plain"]);
    let empty_text = stdout(&empty);
    assert!(empty.status.success(), "{empty_text}");
    let ids: Vec<&str> = empty_text
        .lines()
        .filter_map(|line| line.trim().strip_prefix("TASK-"))
        .filter_map(|rest| rest.split(' ').next())
        .collect();
    assert_eq!(ids, ["1", "2", "10", "11", "20"]);

    let tie = run(&project, &["search", "Empate real", "--plain"]);
    let tie_text = stdout(&tie);
    assert!(tie.status.success(), "{tie_text}");
    let rows: Vec<&str> = tie_text
        .lines()
        .filter(|line| line.trim().starts_with("TASK-"))
        .collect();
    assert_eq!(rows.len(), 2, "{tie_text}");
    assert!(rows[0].trim().starts_with("TASK-2 "), "{}", rows[0]);
    assert!(rows[1].trim().starts_with("TASK-10 "), "{}", rows[1]);
    let score = |row: &str| -> Option<String> {
        row.split("[score ")
            .nth(1)
            .and_then(|rest| rest.split(']').next())
            .map(str::to_string)
    };
    assert_eq!(score(rows[0]), score(rows[1]));
    assert!(score(rows[0]).is_some());
}
