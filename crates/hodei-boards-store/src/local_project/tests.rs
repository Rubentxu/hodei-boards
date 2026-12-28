use super::storage::{build_document, compare_task_ids, ymd_from_days};
use super::*;

#[test]
fn civil_dates_match_known_unix_days() {
    assert_eq!(ymd_from_days(0), (1970, 1, 1));
    assert_eq!(ymd_from_days(11_016), (2000, 2, 29));
    assert_eq!(ymd_from_days(19_782), (2024, 2, 29));
    assert_eq!(ymd_from_days(19_723), (2024, 1, 1));
}

#[test]
fn slugs_reject_traversal_and_the_canonical_tree_name() {
    assert!(valid_slug("demo-1"));
    assert!(!valid_slug("backlog"));
    assert!(!valid_slug("Backlog"));
    assert!(!valid_slug("../x"));
    assert!(!valid_slug("a/b"));
    assert!(!valid_slug(""));
    assert!(!valid_slug(".hidden"));
}

#[test]
fn scalar_quoting_round_trips_through_the_view_parser() {
    let document = build_document(
        "TASK-1",
        "Fix: the thing",
        "To Do",
        &["TASK-0".to_string()],
        Some("Body text"),
        &[ChecklistEntry::new("works", true)],
        None,
    );
    let view = parse_view(&document, Path::new("t.md")).expect("view");
    assert_eq!(view.id, "TASK-1");
    assert_eq!(view.title, "Fix: the thing");
    assert_eq!(view.dependencies, vec!["TASK-0".to_string()]);
    let lines: Vec<String> = document.lines().map(str::to_string).collect();
    assert_eq!(
        extract_section(
            &lines,
            "<!-- SECTION:DESCRIPTION:BEGIN -->",
            "<!-- SECTION:DESCRIPTION:END -->",
            "Description"
        ),
        Some("Body text".to_string())
    );
    assert_eq!(
        parse_criteria(&lines),
        vec![ChecklistEntry::new("works", true)]
    );
}

#[test]
fn task_id_order_is_numeric() {
    assert_eq!(
        compare_task_ids("TASK-2", "TASK-10"),
        std::cmp::Ordering::Less
    );
    assert_eq!(
        compare_task_ids("TASK-10", "TASK-2"),
        std::cmp::Ordering::Greater
    );
}
