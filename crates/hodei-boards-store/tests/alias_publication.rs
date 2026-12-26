//! Alias publication journeys (HDB-76 / DIST-SYN4): two disconnected
//! clones mint the same provisional number and publish in reverse
//! order, both tasks survive with unique finals; structured
//! references (dependencies, subtasks, evidence links) move together
//! while free text and ambiguous links never change; an interrupted
//! assignment repeated after reopening yields the same alias map and
//! pre-existing numbers never move.

use std::collections::BTreeSet;
use std::path::PathBuf;

use hodei_boards_core::{
    rewrite_structured_refs, AliasError, HumanAlias, LinkRelation, PendingAssignment,
    PublicationMap, StableWorkItemId, TaskStructuredRefs, TypedLink,
};
use hodei_boards_store::{
    payload_hash, AliasStore, AliasStoreError, OperationStore, PrepareOperation, SourceProfile,
    SqliteOperationStore,
};

const REF: &str = "refs/heads/main";

fn source() -> String {
    "hrn:hodei:boards:global:acme:BacklogSource/alias-src".to_string()
}

fn stable(key: &str) -> StableWorkItemId {
    StableWorkItemId::from_operation_key(key).expect("valid operation key")
}

fn alias(value: &str) -> HumanAlias {
    HumanAlias::parse(value).expect("valid alias")
}

fn pending(key: &str, provisional: &str) -> PendingAssignment {
    PendingAssignment::new(stable(key), alias(provisional))
}

fn child_pending(key: &str, provisional: &str, parent_key: &str) -> PendingAssignment {
    PendingAssignment::child(stable(key), alias(provisional), stable(parent_key))
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hdb76-{tag}-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

async fn seeded_store() -> SqliteOperationStore {
    let store = SqliteOperationStore::in_memory().expect("store");
    store
        .record_pre_existing(&source(), &stable("op-seed"), &alias("TASK-7"))
        .await
        .expect("seed pre-existing TASK-7");
    store
}

fn finals(assignments: &[hodei_boards_core::AliasAssignment]) -> Vec<String> {
    assignments
        .iter()
        .map(|item| item.final_alias().as_str().to_string())
        .collect()
}

#[tokio::test]
async fn reverse_order_publication_both_survive_with_unique_finals() {
    let src = source();
    let store = seeded_store().await;

    // Clone A's creation is journaled under its SYN2 operation
    // identity; the stable work-item identity composes from that same
    // key instead of inventing a second one.
    store
        .acquire_writer(&src, REF, "writer-a", None, 0)
        .await
        .expect("acquire writer");
    let prepared = store
        .prepare_and_enqueue_audit(
            PrepareOperation {
                idempotency_key: "op-create-a".to_string(),
                source_key: src.clone(),
                ref_name: REF.to_string(),
                payload: b"create-task-a".to_vec(),
                profile: SourceProfile::ExternalRemote,
                expected_old_ref_value: None,
                writer_id: "writer-a".to_string(),
                generation: 1,
            },
            None,
        )
        .await
        .expect("prepare clone a creation");
    assert_eq!(prepared.payload_hash, payload_hash(b"create-task-a"));
    let stable_a = stable("op-create-a");
    assert_eq!(stable_a.operation_key(), prepared.idempotency_key);

    // Both clones were disconnected and minted TASK-8 locally.
    // Reverse publication order: B publishes first and keeps it.
    let b = store
        .assign(&src, &pending("op-create-b", "TASK-8"))
        .await
        .expect("publish b");
    assert_eq!(b.final_alias(), &alias("TASK-8"));

    // A publishes second: its task survives at the next free number.
    let a = store
        .assign(&src, &PendingAssignment::new(stable_a, alias("TASK-8")))
        .await
        .expect("publish a");
    assert_eq!(a.final_alias(), &alias("TASK-9"));
    assert_ne!(a.stable(), b.stable(), "distinct stable identities");

    let all = store.assignments(&src).await.expect("assignments");
    assert_eq!(all.len(), 3, "seed + both clones survive: {all:?}");
    let unique: BTreeSet<String> = finals(&all).into_iter().collect();
    assert_eq!(unique.len(), 3, "finals are unique: {unique:?}");

    // Opposite order on a fresh authority swaps who keeps TASK-8.
    let store2 = seeded_store().await;
    let a_first = store2
        .assign(&src, &pending("op-create-a", "TASK-8"))
        .await
        .expect("publish a first");
    let b_second = store2
        .assign(&src, &pending("op-create-b", "TASK-8"))
        .await
        .expect("publish b second");
    assert_eq!(a_first.final_alias(), &alias("TASK-8"));
    assert_eq!(b_second.final_alias(), &alias("TASK-9"));
}

/// Local view of a clone task: free text stays outside the structured
/// references the rewriter is allowed to touch.
struct LocalTask {
    description: String,
    refs: TaskStructuredRefs,
}

#[tokio::test]
async fn structured_refs_move_together_free_text_and_ambiguous_links_stay() {
    let src = source();
    let store = seeded_store().await;
    // Clone B already published and owns TASK-8.
    store
        .assign(&src, &pending("op-create-b", "TASK-8"))
        .await
        .expect("publish b");

    // Clone A's offline batch: parent, two subtasks, and a dependent
    // task whose local numbering continued at TASK-9.
    let batch_a = vec![
        pending("op-a", "TASK-8"),
        child_pending("op-a1", "TASK-8.1", "op-a"),
        child_pending("op-a2", "TASK-8.2", "op-a"),
        pending("op-az", "TASK-9"),
    ];
    let assigned = store
        .publish_batch(&src, &batch_a)
        .await
        .expect("publish batch a");
    assert_eq!(
        finals(&assigned),
        vec!["TASK-9", "TASK-9.1", "TASK-9.2", "TASK-10"],
        "parent moves, subtasks follow, dependent moves past it"
    );

    // A map merged across clones is ambiguous by design and refused.
    let all = store.assignments(&src).await.expect("assignments");
    assert!(matches!(
        PublicationMap::from_assignments(&all),
        Err(AliasError::AmbiguousProvisional { .. })
    ));

    // The publishing clone rewrites only its own batch references.
    let map = PublicationMap::from_assignments(&assigned).expect("batch map");

    let mut dependent = LocalTask {
        description: "Blocked by TASK-8; see TASK-8 for the runbook".to_string(),
        refs: TaskStructuredRefs {
            dependencies: vec![alias("TASK-8"), alias("TASK-7"), alias("TASK-99")],
            parent_task_id: None,
            subtasks: vec![],
            evidence_links: vec![
                TypedLink {
                    relation: LinkRelation::Evidence,
                    target: "hrn:hodei:boards:global:acme:WorkItem/TASK-8".to_string(),
                    provenance: "https://example.invalid/run/1".to_string(),
                    revision: Some("sha256:abc123".to_string()),
                },
                TypedLink {
                    relation: LinkRelation::WorkItem,
                    target: "hrn:hodei:boards:global:acme:WorkItem/TASK-7".to_string(),
                    provenance: "https://example.invalid/seed".to_string(),
                    revision: None,
                },
                TypedLink {
                    relation: LinkRelation::Evidence,
                    target: "https://example.invalid/runs/TASK-8".to_string(),
                    provenance: "https://example.invalid/run/2".to_string(),
                    revision: Some("sha256:def456".to_string()),
                },
            ],
        },
    };
    let report = rewrite_structured_refs(&mut dependent.refs, &map);
    assert_eq!(
        dependent.refs.dependencies,
        vec![alias("TASK-9"), alias("TASK-7"), alias("TASK-99")],
        "batch-local dependency rewritten; pre-existing and unknown stay"
    );
    assert_eq!(
        dependent.refs.evidence_links[0].target, "hrn:hodei:boards:global:acme:WorkItem/TASK-9",
        "evidence HRN follows the moved parent"
    );
    assert_eq!(
        dependent.refs.evidence_links[1].target, "hrn:hodei:boards:global:acme:WorkItem/TASK-7",
        "pre-existing link unchanged"
    );
    assert_eq!(
        dependent.refs.evidence_links[2].target, "https://example.invalid/runs/TASK-8",
        "non-HRN target is never guessed"
    );
    assert_eq!(report.rewritten(), 2);
    assert_eq!(report.unresolved(), &[alias("TASK-7"), alias("TASK-99")],);
    assert_eq!(
        dependent.description, "Blocked by TASK-8; see TASK-8 for the runbook",
        "free text mentioning the provisional number is untouched"
    );

    // Subtasks and parent pointers move in the same rewrite pass.
    let mut parent = LocalTask {
        description: "Parent mentions TASK-8 in prose".to_string(),
        refs: TaskStructuredRefs {
            dependencies: vec![],
            parent_task_id: None,
            subtasks: vec![alias("TASK-8.1"), alias("TASK-8.2")],
            evidence_links: vec![],
        },
    };
    let report = rewrite_structured_refs(&mut parent.refs, &map);
    assert_eq!(
        parent.refs.subtasks,
        vec![alias("TASK-9.1"), alias("TASK-9.2")]
    );
    assert_eq!(report.rewritten(), 2);
    assert_eq!(parent.description, "Parent mentions TASK-8 in prose");

    let mut child = LocalTask {
        description: String::new(),
        refs: TaskStructuredRefs {
            dependencies: vec![],
            parent_task_id: Some(alias("TASK-8")),
            subtasks: vec![],
            evidence_links: vec![],
        },
    };
    let report = rewrite_structured_refs(&mut child.refs, &map);
    assert_eq!(child.refs.parent_task_id, Some(alias("TASK-9")));
    assert_eq!(report.rewritten(), 1);
}

#[tokio::test]
async fn interrupted_assignment_repeated_after_reopen_yields_same_map() {
    let src = source();
    let dir = temp_dir("interrupted");
    let db_path = dir.join("state").join("ops.db");
    let batch_a = vec![
        pending("op-a", "TASK-8"),
        child_pending("op-a1", "TASK-8.1", "op-a"),
        pending("op-az", "TASK-9"),
    ];

    // First delivery attempt: B owns TASK-8, then the process dies
    // after only the first assignment of A's batch was persisted.
    let first_of_a;
    {
        let store = SqliteOperationStore::open_local(&db_path).expect("open");
        store
            .record_pre_existing(&src, &stable("op-seed"), &alias("TASK-7"))
            .await
            .expect("seed");
        store
            .assign(&src, &pending("op-create-b", "TASK-8"))
            .await
            .expect("publish b");
        first_of_a = store
            .assign(&src, &batch_a[0])
            .await
            .expect("assign a parent");
        assert_eq!(first_of_a.final_alias(), &alias("TASK-9"));
        // Simulated interruption: the store is dropped here, mid-batch.
    }

    // Restart and repeat the whole delivery: the durable prefix
    // replays and the remainder completes with the same map.
    let reopened = SqliteOperationStore::open_local(&db_path).expect("reopen");
    let completed = reopened
        .publish_batch(&src, &batch_a)
        .await
        .expect("repeat delivery after interruption");
    assert_eq!(
        completed[0], first_of_a,
        "interrupted prefix keeps its final"
    );
    assert_eq!(finals(&completed), vec!["TASK-9", "TASK-9.1", "TASK-10"]);

    // Repeating once more is a pure replay: identical assignments.
    let repeated = reopened
        .publish_batch(&src, &batch_a)
        .await
        .expect("second repeat");
    assert_eq!(repeated, completed);

    let all = reopened.assignments(&src).await.expect("assignments");
    assert_eq!(
        all.len(),
        5,
        "seed + b + 3 of a, nothing minted twice: {all:?}"
    );
    drop(reopened);

    // The map also survives another reopen verbatim (ordered by final).
    let again = SqliteOperationStore::open_local(&db_path).expect("reopen again");
    let all_again = again.assignments(&src).await.expect("assignments again");
    assert_eq!(all_again, all);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn pre_existing_number_is_preserved_and_never_renumbered() {
    let src = source();
    let store = SqliteOperationStore::in_memory().expect("store");
    let seed = store
        .record_pre_existing(&src, &stable("op-seed"), &alias("TASK-7"))
        .await
        .expect("seed");
    assert!(seed.is_pre_existing());

    // Replay is idempotent; renumbering the historical task is not.
    assert_eq!(
        store
            .record_pre_existing(&src, &stable("op-seed"), &alias("TASK-7"))
            .await
            .expect("seed replay"),
        seed
    );
    assert!(matches!(
        store
            .record_pre_existing(&src, &stable("op-seed"), &alias("TASK-70"))
            .await,
        Err(AliasStoreError::Core(
            AliasError::PreExistingImmutable { .. }
        ))
    ));
    assert!(matches!(
        store.assign(&src, &pending("op-seed", "TASK-70")).await,
        Err(AliasStoreError::Core(
            AliasError::PreExistingImmutable { .. }
        ))
    ));

    // A new task proposing the historical number moves instead, and
    // the historical assignment is still exactly where it was.
    let newcomer = store
        .assign(&src, &pending("op-new", "TASK-7"))
        .await
        .expect("newcomer");
    assert_eq!(newcomer.final_alias(), &alias("TASK-8"));
    let stored_seed = store
        .assignment_for(&src, &stable("op-seed"))
        .await
        .expect("lookup seed")
        .expect("seed stored");
    assert_eq!(stored_seed, seed);
    assert_eq!(stored_seed.final_alias(), &alias("TASK-7"));
}
