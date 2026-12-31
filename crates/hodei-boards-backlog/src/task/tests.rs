use super::identity::sort_tasks_by_id;
use super::serialize::{
    decode_task_cache, encode_task_cache, load_task_cache, CacheOutcome, FileStamp,
};
use super::*;

#[test]
fn parses_crlf_legacy_dates_and_sections() {
    let content = "---\r\nid: TASK-2\r\ntitle: Legacy\r\nstatus: In Progress\r\ncreated_date: 15-03-24\r\nupdated_date: 2024-03-16\r\nlabels: [legacy, crlf]\r\npriority: medium\r\ntype: bug\r\nproject: alpha\r\ncustom_field: keep\r\n---\r\n\r\n## Description\r\n\r\nLegacy body\r\n";
    let task = parse_task(content, None).expect("parse");
    assert_eq!(task.id, "TASK-2");
    assert_eq!(task.created_date, "2024-03-15");
    assert_eq!(task.updated_date.as_deref(), Some("2024-03-16"));
    assert_eq!(task.labels, vec!["legacy", "crlf"]);
    assert_eq!(task.priority.as_deref(), Some("medium"));
    assert_eq!(task.task_type.as_deref(), Some("bug"));
    assert_eq!(task.description, "Legacy body");
    assert_eq!(
        task.unknown_fields.get("custom_field").map(String::as_str),
        Some("keep")
    );
}

#[test]
fn parses_folded_block_scalar_title_and_reference_items() {
    let content = "---\nid: TASK-4\ntitle: >-\n  Folded title with\n  two lines\nstatus: To Do\nreferences:\n  - >-\n    https://example.invalid/first\n  - >-\n    https://example.invalid/second\n---\n\n## Description\n\nBody\n";
    let task = parse_task(content, None).expect("parse");
    assert_eq!(task.title, "Folded title with two lines");
    assert_eq!(
        task.references,
        vec![
            "https://example.invalid/first".to_string(),
            "https://example.invalid/second".to_string()
        ]
    );
}

#[test]
fn task_ids_match_numeric_shorthand_and_custom_prefix() {
    assert!(task_ids_equal("1", "TASK-1", "task"));
    assert!(task_ids_equal("task-1", "TASK-01", "task"));
    assert!(task_ids_equal("1", "JIRA-1", "task"));
    assert!(!task_ids_equal("2", "TASK-1", "task"));
}

#[test]
fn task_ids_with_different_explicit_prefixes_never_match_on_body() {
    // HDB-318: a cross-project dependency (HOD-101 -> ND-101) must
    // not read as a self-dependency or resolve to the wrong project.
    assert!(!task_ids_equal("ND-101", "HOD-101", "HOD"));
    assert!(!task_ids_equal("HOD-101", "ND-101", "HOD"));
    assert!(!task_ids_equal("nd-101", "HOD-101", "HOD"));
    assert!(task_ids_equal("ND-101", "nd-0101", "HOD"));
    assert!(task_ids_equal("101", "ND-101", "HOD"));
}

#[test]
fn readiness_index_matches_linear_readiness_on_tricky_ids() {
    fn task(id: &str, status: &str, dependencies: &[&str]) -> Task {
        Task {
            id: id.into(),
            status: status.into(),
            dependencies: dependencies.iter().map(|value| (*value).into()).collect(),
            ..Task::default()
        }
    }
    let mut config = BacklogConfig::default();
    config.statuses = vec!["To Do".into(), "In Progress".into(), "Done".into()];
    config.task_prefix = Some("task".into());
    let corpus = vec![
        task("TASK-1", "Done", &[]),
        task("FOO-2", "To Do", &[]),
        task("TASK-2", "Done", &[]),
        task("custom", "In Progress", &[]),
        task(
            "TASK-3",
            "To Do",
            &[
                "1",
                "TASK-01",
                "2",
                "FOO-2",
                "missing-9",
                "custom",
                "CUSTOM",
            ],
        ),
        task("TASK-4", "To Do", &["3"]),
        task("TASK-5", "Done", &["3"]),
    ];
    let index = ReadinessIndex::new(&corpus, &config);
    for candidate in &corpus {
        assert_eq!(
            index.readiness(candidate, &config),
            task_readiness(candidate, &corpus, &config),
            "readiness mismatch for {}",
            candidate.id
        );
    }
    // "2" matches both FOO-2 and TASK-2 (prefix-agnostic numeric branch),
    // so it is missing, exactly like the linear scan.
    let third = index.readiness(&corpus[4], &config);
    assert!(third.missing_dependencies.contains(&"2".to_string()));
    assert!(third.blocking_dependencies.contains(&"custom".to_string()));
}

#[test]
fn default_order_uses_ordinal_then_priority_then_id() {
    let mut low = Task {
        id: "TASK-1".into(),
        title: "Low".into(),
        status: "To Do".into(),
        priority: Some("low".into()),
        ordinal: Some(1000),
        ..Task::default()
    };
    let high = Task {
        id: "TASK-2".into(),
        title: "High".into(),
        status: "To Do".into(),
        priority: Some("high".into()),
        ordinal: Some(1000),
        ..Task::default()
    };
    let config = BacklogConfig::default();
    let sorted = sort_tasks(&[low.clone(), high.clone()], None, &config);
    assert_eq!(sorted[0].id, "TASK-2");
    low.ordinal = Some(500);
    let sorted = sort_tasks(&[low, high], None, &config);
    assert_eq!(sorted[0].id, "TASK-1");
}

#[test]
fn normalizes_missing_id_and_partial_unclosed_frontmatter() {
    let plain = parse_task("Just a body\n\n## Description\n\nHello\n", None).expect("plain");
    assert_eq!(plain.id, "TASK-");
    let partial = parse_task("---\nid: TASK-1\ntitle: x\nstatus: To Do\n", None).expect("partial");
    assert_eq!(partial.id, "TASK-1");
    assert_eq!(partial.title, "x");
    assert_eq!(partial.status, "To Do");
    assert!(parse_task(
        "---\nid: TASK-1\ntitle: x\nstatus: To Do\n\n## Description\n\nBody\n",
        None
    )
    .is_err());
    let four = parse_task(
        "---\nid: TASK-1\ntitle: x\nstatus: To Do\n----\nBody\n",
        None,
    )
    .expect("four dashes close");
    assert_eq!(four.id, "TASK-1");
    let bad = parse_task("---\nid: TASK-1\ntitle: [unclosed\n---\nBody\n", None);
    assert!(bad.is_err());
}

#[test]
fn reports_structured_dependency_entries_with_index() {
    let error = parse_task(
        "---\nid: TASK-5\ntitle: x\ndependencies:\n  - TASK-1\n  - a: b\n---\nBody\n",
        None,
    )
    .expect_err("structured entry");
    assert_eq!(
        error,
        TaskError::Dependencies {
            task_id: "TASK-5".to_string(),
            entry_index: Some(1),
        }
    );
    assert!(error.to_string().contains("entry 2 contains a mapping"));
    let error = parse_task(
        "---\nid: TASK-7\ntitle: x\ndependencies:\n  a: b\n---\nBody\n",
        None,
    )
    .expect_err("mapping field");
    assert_eq!(
        error,
        TaskError::Dependencies {
            task_id: "TASK-7".to_string(),
            entry_index: None,
        }
    );
    assert!(error.to_string().contains("the field contains a mapping"));
    let scalar = parse_task(
        "---\nid: TASK-3\ntitle: x\ndependencies: nope\n---\nBody\n",
        None,
    )
    .expect("scalar ignored");
    assert!(scalar.dependencies.is_empty());
    let nested = parse_task(
        "---\nid: TASK-6\ndependencies:\n  - - TASK-1\n---\nBody\n",
        None,
    )
    .expect_err("nested list");
    assert_eq!(
        nested,
        TaskError::Dependencies {
            task_id: "TASK-6".to_string(),
            entry_index: Some(0),
        }
    );
}

#[test]
fn compares_task_ids_like_the_oracle() {
    fn sorted(ids: &[&str]) -> Vec<String> {
        let mut values: Vec<String> = ids.iter().map(|id| (*id).to_string()).collect();
        values.sort_by(|left, right| compare_task_ids(left, right));
        values
    }
    assert_eq!(
        sorted(&["TASK-20", "TASK-11", "TASK-3", "TASK-10", "TASK-2", "TASK-1"]),
        ["TASK-1", "TASK-2", "TASK-3", "TASK-10", "TASK-11", "TASK-20"]
    );
    assert_eq!(
        sorted(&["TASK-2A.3", "TASK-2.1", "TASK-2.0", "TASK-2A", "TASK-2"]),
        ["TASK-2", "TASK-2.0", "TASK-2A", "TASK-2.1", "TASK-2A.3"]
    );
    assert_eq!(
        sorted(&["TASK-2.10", "TASK-2", "TASK-2.2", "TASK-2.1"]),
        ["TASK-2", "TASK-2.1", "TASK-2.2", "TASK-2.10"]
    );
    assert_eq!(
        sorted(&["TASK-1B", "TASK-1", "TASK-1A", "TASK-0"]),
        ["TASK-0", "TASK-1", "TASK-1A", "TASK-1B"]
    );
    assert_eq!(
        sorted(&["Z-2", "TASK-2", "JIRA-2", "DRAFT-2", "ABC-2"]),
        ["ABC-2", "DRAFT-2", "JIRA-2", "TASK-2", "Z-2"]
    );
    assert_eq!(
        sorted(&["TASK-01", "TASK-2", "TASK-001", "TASK-20"]),
        ["TASK-01", "TASK-001", "TASK-2", "TASK-20"]
    );
    assert_eq!(
        compare_task_ids("TASK-2A01", "TASK-2A1"),
        std::cmp::Ordering::Equal
    );
    assert_eq!(
        compare_task_ids("TASK-2Ñ", "TASK-2N"),
        std::cmp::Ordering::Equal
    );
}

/// Durable round trip (HDB-153): parsing the canonical fixture and
/// rendering it back through the preserving writer without touching
/// the file reproduces the original bytes, keeps the unknown field,
/// and leaves custom-prefix identity and Unicode text intact.
#[test]
fn round_trip_preserves_bytes_prefixes_unicode_and_unknown_fields() {
    let content = "---\nid: HDB-7\ntitle: Título con ñ — café\nstatus: To Do\nassignee: []\ncreated_date: '2026-01-02'\nupdated_date: '2026-01-03T10:00:00Z'\nlabels:\n  - café\ndependencies:\n  - HDB-1\npriority: medium\ncustom_field: keepme\n---\n\n## Description\n\nCuerpo con Unicode: ñ, café, ☕ y — guion.\n\n## Acceptance Criteria\n\n- [ ] Primero con ñ\n";
    let task = parse_task(content, None).expect("parse fixture");
    assert_eq!(task.id, "HDB-7");
    assert_eq!(task.title, "Título con ñ — café");
    assert_eq!(task.labels, vec!["café".to_string()]);
    assert!(task.description.contains("☕"), "unicode body survives");
    assert_eq!(
        task.unknown_fields.get("custom_field").map(String::as_str),
        Some("keepme")
    );
    // Identity traversal: custom prefix, shorthand and zero padding.
    assert!(task_ids_equal("7", "HDB-7", "hdb"));
    assert!(task_ids_equal("hdb-7", "HDB-07", "task"));
    assert_eq!(
        canonical_task_id("hdb-07", "task"),
        "HDB-7",
        "custom prefix wins over the default"
    );
    assert_eq!(numeric_body_key("HDB-07.2"), Some("7.2".to_string()));
    assert_eq!(extract_any_prefix("HDB-7"), Some("hdb".to_string()));
    let lowered =
        parse_task(&content.replace("id: HDB-7", "id: hdb-7"), None).expect("parse lowered id");
    assert_eq!(lowered.id, "HDB-7", "parse normalizes the id prefix");
    // Byte-equivalent round trip through the preserving writer.
    let rendered = crate::mutate::render_task_document(content, &task).expect("render");
    assert_eq!(
        rendered, content,
        "unchanged round trip must not move a byte"
    );
}

fn cache_test_content(id: &str, title: &str) -> String {
    format!(
        "---\nid: {id}\ntitle: {title}\nstatus: To Do\ncreated_date: '2026-01-02T00:00:00Z'\nlabels: [one]\ndependencies: [TASK-1]\ncustom_field: keepme\n---\n\n## Description\n\nBody for {id}\n"
    )
}

fn cache_test_dirs(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("hb-task-cache-{}-{tag}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let tasks = root.join("tasks");
    fs::create_dir_all(&tasks).expect("tasks dir");
    let cache = root.join("cache.bin");
    (root, tasks, cache)
}

fn read_cached(tasks_dir: &Path, cache: &Path, light: bool) -> Vec<Task> {
    let mut entries: Vec<PathBuf> = fs::read_dir(tasks_dir)
        .expect("read tasks dir")
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
        .collect();
    entries.sort_by(|left, right| left.file_name().cmp(&right.file_name()));
    let mode = if light {
        TaskLoadMode::ViewLight
    } else {
        TaskLoadMode::Full
    };
    read_task_dir_cached(tasks_dir, TaskOrigin::Local, &entries, cache, mode).expect("cached read")
}

fn titles(tasks: &[Task]) -> Vec<(String, String)> {
    tasks
        .iter()
        .map(|task| (task.id.clone(), task.title.clone()))
        .collect()
}

fn titled(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(id, title)| ((*id).to_string(), (*title).to_string()))
        .collect()
}

#[test]
fn cache_hot_freshness_add_delete_rename_and_corruption() {
    let (root, tasks_dir, cache) = cache_test_dirs("fresh");
    for (number, title) in [(1, "One"), (2, "Two"), (3, "Three")] {
        fs::write(
            tasks_dir.join(format!("task-{number} - {title}.md")),
            cache_test_content(&format!("TASK-{number}"), title),
        )
        .expect("write task");
    }
    let first = read_cached(&tasks_dir, &cache, false);
    assert_eq!(
        titles(&first),
        titled(&[("TASK-1", "One"), ("TASK-2", "Two"), ("TASK-3", "Three")])
    );
    assert!(cache.exists(), "cold load must build the cache file");
    assert_eq!(
        first[0]
            .unknown_fields
            .get("custom_field")
            .map(String::as_str),
        Some("keepme"),
        "full decode keeps unknown fields"
    );

    let hot = read_cached(&tasks_dir, &cache, false);
    assert_eq!(titles(&hot), titles(&first));

    // One-file mutation: the changed file is re-parsed, a sibling is
    // served intact (size changes, so the stamp cannot collide).
    fs::write(
        tasks_dir.join("task-2 - Two.md"),
        cache_test_content("TASK-2", "Two mutated with a longer title"),
    )
    .expect("mutate task 2");
    let after_mutation = read_cached(&tasks_dir, &cache, false);
    assert_eq!(
        titles(&after_mutation),
        titled(&[
            ("TASK-1", "One"),
            ("TASK-2", "Two mutated with a longer title"),
            ("TASK-3", "Three")
        ])
    );

    // Light loads keep only relation fields for other tasks.
    let light = read_cached(&tasks_dir, &cache, true);
    let light_two = light
        .iter()
        .find(|task| task.id == "TASK-2")
        .expect("TASK-2");
    assert_eq!(light_two.title, "Two mutated with a longer title");
    assert_eq!(light_two.dependencies, vec!["TASK-1".to_string()]);
    assert!(light_two.description.is_empty());
    assert!(light_two.raw_content.is_empty());
    assert!(light_two.unknown_fields.is_empty());

    // Addition, deletion and rename are all picked up.
    fs::write(
        tasks_dir.join("task-4 - Four.md"),
        cache_test_content("TASK-4", "Four"),
    )
    .expect("add task 4");
    fs::remove_file(tasks_dir.join("task-1 - One.md")).expect("delete task 1");
    fs::rename(
        tasks_dir.join("task-3 - Three.md"),
        tasks_dir.join("task-3 - Three renamed.md"),
    )
    .expect("rename task 3");
    let after_churn = read_cached(&tasks_dir, &cache, false);
    assert_eq!(
        titles(&after_churn),
        titled(&[
            ("TASK-2", "Two mutated with a longer title"),
            ("TASK-3", "Three"),
            ("TASK-4", "Four")
        ])
    );

    // Corruption and deletion rebuild silently.
    fs::write(&cache, b"garbage-not-a-cache").expect("corrupt cache");
    let after_corruption = read_cached(&tasks_dir, &cache, false);
    assert_eq!(titles(&after_corruption), titles(&after_churn));
    assert!(
        load_task_cache(&cache, &tasks_dir, TaskLoadMode::Full).is_some(),
        "corrupt cache must be rebuilt"
    );
    fs::remove_file(&cache).expect("delete cache");
    let after_delete = read_cached(&tasks_dir, &cache, false);
    assert_eq!(titles(&after_delete), titles(&after_churn));
    let _ = fs::remove_dir_all(&root);
}

/// HDB-359: the card-light decode keeps exactly the card fields
/// (identity, status, labels, stamps, checklists, priority, ordinal)
/// and drops bodies and relation fields, cold and hot alike.
#[test]
fn cache_card_light_keeps_card_fields_and_drops_bodies() {
    let (root, tasks_dir, cache) = cache_test_dirs("card");
    let content = "---\nid: TASK-7\ntitle: Carded\nstatus: Done\nassignee: [ana]\ncreated_date: '2026-01-02T00:00:00Z'\nlabels: [one, two]\nmilestone: launch\ndependencies: [TASK-1]\npriority: high\nordinal: 42\ncompleted_at: '2026-02-03T04:05:06Z'\ncompleted_at_origin: shared-write\ncustom_field: keepme\n---\n\n## Description\n\nBody for TASK-7\n\n## Acceptance Criteria\n\n- [x] first\n- [ ] second\n\n## Definition of Done\n\n- [x] dod done\n- [ ] dod pending\n";
    fs::write(tasks_dir.join("task-7 - Carded.md"), content).expect("write task");
    let entries: Vec<PathBuf> = vec![tasks_dir.join("task-7 - Carded.md")];
    for _ in 0..2 {
        // First pass builds the cache from full parses; the second is
        // served by the card-light cache decode. Both must agree.
        let card = read_task_dir_cached(
            &tasks_dir,
            TaskOrigin::Local,
            &entries,
            &cache,
            TaskLoadMode::CardLight,
        )
        .expect("card read");
        assert_eq!(card.len(), 1);
        let task = &card[0];
        assert_eq!(task.id, "TASK-7");
        assert_eq!(task.title, "Carded");
        assert_eq!(task.status, "Done");
        assert_eq!(task.assignee, vec!["ana".to_string()]);
        assert_eq!(task.labels, vec!["one".to_string(), "two".to_string()]);
        assert_eq!(task.milestone.as_deref(), Some("launch"));
        assert_eq!(task.ordinal, Some(42));
        assert_eq!(
            task.completed_at.as_ref().map(|stamp| stamp.at.as_str()),
            Some("2026-02-03T04:05:06Z")
        );
        assert_eq!(task.acceptance_criteria_items.len(), 2);
        assert_eq!(
            task.acceptance_criteria_items
                .iter()
                .filter(|item| item.checked)
                .count(),
            1
        );
        assert_eq!(
            task.definition_of_done_items
                .iter()
                .filter(|item| item.checked)
                .count(),
            1,
            "strip/decode must keep DoD items"
        );
        assert_eq!(task.definition_of_done_items.len(), 2);
        assert_eq!(
            task.priority.as_deref(),
            Some("high"),
            "strip/decode must keep priority"
        );
        assert!(task.description.is_empty(), "card light drops bodies");
        assert!(task.raw_content.is_empty());
        assert!(task.dependencies.is_empty());
        assert!(task.created_date.is_empty());
        assert!(task.unknown_fields.is_empty());
        assert!(task.file_path.is_some());
    }
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cache_concurrent_writers_never_tear_the_cache_file() {
    let (root, tasks_dir, cache) = cache_test_dirs("concurrent");
    for (number, title) in [(1, "One"), (2, "Two"), (3, "Three")] {
        fs::write(
            tasks_dir.join(format!("task-{number} - {title}.md")),
            cache_test_content(&format!("TASK-{number}"), title),
        )
        .expect("write task");
    }
    let _ = read_cached(&tasks_dir, &cache, false);
    let mut handles = Vec::new();
    for _ in 0..4 {
        let tasks_dir = tasks_dir.clone();
        let cache = cache.clone();
        handles.push(std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..15 {
                seen.push(titles(&read_cached(&tasks_dir, &cache, false)));
            }
            seen
        }));
    }
    for handle in handles {
        for seen in handle.join().expect("worker finished") {
            assert_eq!(seen.len(), 3);
            assert_eq!((seen[0].0.as_str(), seen[0].1.as_str()), ("TASK-1", "One"));
        }
    }
    assert!(
        load_task_cache(&cache, &tasks_dir, TaskLoadMode::Full).is_some(),
        "concurrent publishes must leave a whole cache file"
    );
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn cache_encode_decode_roundtrip_preserves_fields_and_rejects_corruption() {
    let mut task = parse_task(&cache_test_content("TASK-9", "Nine"), None).expect("parse fixture");
    task.comments.push(crate::structured::TaskComment {
        index: 1,
        body: "hello".into(),
        created_date: "2026-01-03".into(),
        author: Some("@ana".into()),
    });
    task.questions.push(crate::questions::TaskQuestion {
        index: 2,
        body: "Why?".into(),
        created_date: "2026-01-04".into(),
        author: None,
        answer: Some(crate::questions::TaskQuestionMessage {
            body: "Because.".into(),
            created_date: "2026-01-05".into(),
            author: Some("@bo".into()),
        }),
        decision_id: Some("DECISION-1".into()),
        pending_decision_id: None,
        promotion_id: Some("promo-1".into()),
    });
    task.question_decision_links
        .insert(2, "DECISION-1".to_string());
    task.ordinal = Some(42);
    let stamp = FileStamp {
        size: 11,
        mtime_secs: 22,
        mtime_nanos: 33,
        inode: 44,
        mode: 0o100_644,
    };
    let directory = Path::new("/some/project/backlog/tasks");
    let bytes = encode_task_cache(
        directory,
        &["task-9 - Nine.md".to_string()],
        &[stamp],
        &[TaskReadOutcome::Loaded(task.clone())],
    )
    .expect("encode");
    let (header, entries, perm) = decode_task_cache(&bytes, directory).expect("decode");
    assert_eq!(header.count, 1);
    assert_eq!(perm, vec![0]);
    let (name, entry) = &entries[0];
    assert_eq!(name, "task-9 - Nine.md");
    assert_eq!(entry.stamp, stamp);
    match &entry.outcome {
        CacheOutcome::Loaded(decoded) => {
            assert_eq!(decoded.id, task.id);
            assert_eq!(decoded.description, task.description);
            assert_eq!(decoded.raw_content, task.raw_content);
            assert_eq!(decoded.comments, task.comments);
            assert_eq!(decoded.questions, task.questions);
            assert_eq!(
                decoded.question_decision_links,
                task.question_decision_links
            );
            assert_eq!(decoded.unknown_fields, task.unknown_fields);
            assert_eq!(decoded.ordinal, task.ordinal);
            assert_eq!(decoded.dependencies, task.dependencies);
        }
        CacheOutcome::Skip => panic!("expected a loaded entry"),
    }
    assert!(decode_task_cache(&bytes[..bytes.len() - 3], directory).is_none());
    assert!(decode_task_cache(b"garbage", directory).is_none());
    assert!(decode_task_cache(&bytes, Path::new("/elsewhere/tasks")).is_none());
    let mut bad_magic = bytes.clone();
    bad_magic[0] = b'X';
    assert!(decode_task_cache(&bad_magic, directory).is_none());
}

#[test]
fn sort_tasks_by_id_matches_compare_task_ids() {
    let ids = [
        "TASK-20",
        "TASK-12345678901234567890123",
        "custom",
        "TASK-2A.3",
        "TASK-1",
        "FOO-2",
        "TASK-2.10",
        "TASK-3",
        "TASK-001",
        "TASK-2",
    ];
    let mut expected: Vec<String> = ids.iter().map(|id| (*id).to_string()).collect();
    expected.sort_by(|left, right| compare_task_ids(left, right));
    let mut tasks: Vec<Task> = ids
        .iter()
        .map(|id| Task {
            id: (*id).to_string(),
            ..Task::default()
        })
        .collect();
    sort_tasks_by_id(&mut tasks);
    let actual: Vec<String> = tasks.iter().map(|task| task.id.clone()).collect();
    assert_eq!(actual, expected);
}

fn full_sentinel_task(crlf: bool) -> String {
    let lf = "---\nid: HDB-2740\ntitle: Full\nstatus: To Do\ncreated_date: 2026-01-01\n---\n\n## Description\n<!-- SECTION:DESCRIPTION:BEGIN -->\nFull description.\n<!-- SECTION:DESCRIPTION:END -->\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 Criterion one\n<!-- AC:END -->\n\n## Definition of Done\n<!-- DOD:BEGIN -->\n- [x] #1 Done one\n<!-- DOD:END -->\n\n## Comments\n<!-- COMMENTS:BEGIN -->\nauthor: Ana\ncreated: 2026-01-01\n\n---\n\nA comment.\n\n---\n<!-- COMMENTS:END -->\n\n## Questions & answers\n<!-- SECTION:QUESTIONS:BEGIN -->\n### Q1\n\nAsked 2026-01-01 by Ana\n\n> Body?\n\nAnswered 2026-01-02 by Ben\n\n> Because.\n<!-- SECTION:QUESTIONS:END -->\n";
    if crlf {
        lf.replace('\n', "\r\n")
    } else {
        lf.to_string()
    }
}

#[test]
fn parses_full_sentinel_task_identically_with_lf_and_crlf() {
    let lf_task = parse_task(&full_sentinel_task(false), None).expect("lf parse");
    let crlf_task = parse_task(&full_sentinel_task(true), None).expect("crlf parse");
    assert_eq!(lf_task.description, "Full description.");
    assert_eq!(lf_task.acceptance_criteria_items.len(), 1);
    assert_eq!(lf_task.definition_of_done_items.len(), 1);
    assert_eq!(lf_task.comments.len(), 1);
    assert_eq!(lf_task.questions.len(), 1);
    assert!(lf_task.questions[0].answer.is_some());
    assert_eq!(lf_task.raw_content, crlf_task.raw_content);
    assert_eq!(lf_task.description, crlf_task.description);
    assert_eq!(
        lf_task.acceptance_criteria_items,
        crlf_task.acceptance_criteria_items
    );
    assert_eq!(
        lf_task.definition_of_done_items,
        crlf_task.definition_of_done_items
    );
    assert_eq!(lf_task.comments, crlf_task.comments);
    assert_eq!(lf_task.questions, crlf_task.questions);
}

#[test]
fn ambiguous_ac_sentinels_yield_no_criteria_through_parse_task() {
    // Negative control: the repeated begin stays ambiguous, so no
    // criterion may appear and the description must survive intact.
    let content = "---\nid: HDB-2741\ntitle: Ambiguous\nstatus: To Do\n---\n\n## Description\n<!-- SECTION:DESCRIPTION:BEGIN -->\nDesc.\n<!-- SECTION:DESCRIPTION:END -->\n\n## Acceptance Criteria\n<!-- AC:BEGIN -->\n- [ ] #1 One\n<!-- AC:BEGIN -->\n- [ ] #2 Two\n<!-- AC:END -->\n";
    let task = parse_task(content, None).expect("parse");
    assert!(task.acceptance_criteria_items.is_empty());
    assert_eq!(task.description, "Desc.");
}
