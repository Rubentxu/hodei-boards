//! HDB-122 integration: the claim frontier binds source, task and
//! generation as distinct typed parts. Two sources exposing the
//! same short task id keep distinct identities and a reservation
//! from the wrong session never writes; construction refuses
//! malformed or mismatched parts; a moved worktree, an expired
//! lease and a different actor are refused without writing; and
//! the established JSON values round-trip without changing
//! destination or values.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards::task_claims::{
    capsule_delivery_json, claim_next, claim_task_scoped, next_claim_outcome_json,
    present_reservation, release_task, render_next_claim_plain, renew_task, CapsuleDelivery,
    ClaimGeneration, NextClaimOutcome, SourceScope,
};
use hodei_boards_backlog::claims::{task_revision, ClaimStoreError, FileClaimStore};
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::{load_all_tasks, Task};
use hodei_boards_core::{ClaimError, PROVIDER_COMPATIBLE_FILE};
use serde_json::{json, Value};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_project(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let counter = COUNTER.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "hodei-boards-hdb122-{tag}-{}-{nanos}-{counter}",
        std::process::id()
    ));
    for dir in [
        "backlog/tasks",
        "backlog/archive/tasks",
        "backlog/milestones",
        "backlog/archive/milestones",
        "backlog/drafts",
        "backlog/docs",
        "backlog/decisions",
    ] {
        fs::create_dir_all(root.join(dir)).expect("create project dir");
    }
    fs::write(
        root.join("backlog/config.yml"),
        "\"project_name\": \"Claim Identity Tests\"\ndefault_status: \"To Do\"\nstatuses: [\"To Do\", \"In Progress\", \"Done\"]\nlabels: []\ndate_format: \"yyyy-mm-dd\"\ntask_prefix: \"task\"\n",
    )
    .expect("write config");
    root
}

fn write_task(root: &Path, id: &str, priority: &str) -> PathBuf {
    let slug = id.to_lowercase();
    let content = format!(
        "---\nid: {id}\ntitle: Title {id}\nstatus: To Do\npriority: {priority}\nassignee:\n  - alice\ncreated_date: '2026-01-01T00:00:00Z'\nlabels: []\ndependencies: []\n---\n\n## Description\n\nBody {id}.\n"
    );
    let path = root.join(format!("backlog/tasks/{slug} - Title {id}.md"));
    fs::write(&path, content).expect("write task");
    path
}

fn task_in<'a>(tasks: &'a [Task], id: &str) -> &'a Task {
    tasks
        .iter()
        .find(|task| task.id == id)
        .unwrap_or_else(|| panic!("task {id} in corpus"))
}

/// Criterion 1: two sources with the same short id keep distinct
/// identities; the wrong session (same actor, same generation)
/// never writes in the other source.
#[test]
fn same_short_id_distinct_identity_wrong_session_never_writes() {
    let root_a = unique_project("source-a");
    let root_b = unique_project("source-b");
    let file_a = write_task(&root_a, "TASK-1", "high");
    let file_b = write_task(&root_b, "TASK-1", "high");

    let project_a = ProjectContext::open(&root_a).expect("open a");
    let project_b = ProjectContext::open(&root_b).expect("open b");
    let tasks_a = load_all_tasks(&project_a).expect("load a");
    let tasks_b = load_all_tasks(&project_b).expect("load b");
    let task_a = task_in(&tasks_a, "TASK-1");
    let task_b = task_in(&tasks_b, "TASK-1");

    let reservation_a =
        claim_task_scoped(&project_a, task_a, "alice", 3_600, 1_000).expect("alice claims in a");
    let reservation_b =
        claim_task_scoped(&project_b, task_b, "alice", 3_600, 1_000).expect("alice claims in b");

    // Identical loose parts, distinct typed identity.
    assert_eq!(reservation_a.task_id(), "TASK-1");
    assert_eq!(reservation_b.task_id(), "TASK-1");
    assert_eq!(reservation_a.generation(), reservation_b.generation());
    assert_eq!(
        reservation_a.holder().subject,
        reservation_b.holder().subject
    );
    assert_ne!(reservation_a.source(), reservation_b.source());
    assert_ne!(reservation_a.task(), reservation_b.task());
    assert_ne!(reservation_a, reservation_b);

    // The session of source A presented to source B refuses before
    // writing, for confirmation and for renewal alike; source B's
    // durable record and task bytes stay untouched.
    let marker_b = root_b.join("wrong-session.txt");
    let before_b = fs::read_to_string(&file_b).expect("read b before");
    let error = reservation_a
        .confirm_mutation(&project_b, 1_100, task_revision(task_b).as_deref(), || {
            fs::write(&marker_b, "written-by-wrong-session").expect("marker")
        })
        .expect_err("foreign reservation must not confirm in b");
    assert!(
        matches!(
            error,
            ClaimStoreError::Claim(ClaimError::InvalidInput("reservation source"))
        ),
        "{error:?}"
    );
    assert!(!marker_b.exists(), "wrong session wrote in source b");
    let renew_error = renew_task(&project_b, &reservation_a, 3_600, 1_100)
        .expect_err("foreign reservation must not renew in b");
    assert!(matches!(
        renew_error,
        ClaimStoreError::Claim(ClaimError::InvalidInput("reservation source"))
    ));
    let record_b = FileClaimStore::for_project(&project_b)
        .current("TASK-1")
        .expect("read b record")
        .expect("b record");
    assert_eq!(record_b.generation, 1);
    assert_eq!(record_b.holder_subject.as_deref(), Some("alice"));
    assert_eq!(record_b.lease_expires_at_unix, 4_600);
    assert_eq!(fs::read_to_string(&file_b).expect("read b after"), before_b);

    // Each reservation still confirms in its own source.
    let marker_a = root_a.join("right-session.txt");
    reservation_a
        .confirm_mutation(&project_a, 1_100, task_revision(task_a).as_deref(), || {
            fs::write(&marker_a, "a").expect("marker a")
        })
        .expect("own reservation confirms in a");
    assert_eq!(fs::read_to_string(&marker_a).expect("read a"), "a");
    reservation_b
        .confirm_mutation(&project_b, 1_100, task_revision(task_b).as_deref(), || {
            fs::write(&marker_b, "b").expect("marker b")
        })
        .expect("own reservation confirms in b");
    assert_eq!(fs::read_to_string(&marker_b).expect("read b"), "b");
    let _ = file_a;
}

/// Criterion 3 (worktree moved): a session pinned to a Git checkout
/// that moved refuses confirmation and renewal without writing.
#[test]
fn moved_worktree_refuses_confirmation_and_renewal_without_writing() {
    let root = unique_project("moved");
    let file = write_task(&root, "TASK-1", "high");
    let init = Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(&root)
        .output()
        .expect("git init");
    assert!(init.status.success(), "git init failed");

    let project = ProjectContext::open(&root).expect("open pinned project");
    assert!(
        project.checkout.is_some(),
        "fixture must pin a checkout or the moved-worktree case is vacuous"
    );
    let tasks = load_all_tasks(&project).expect("load tasks");
    let task = task_in(&tasks, "TASK-1");
    let reservation =
        claim_task_scoped(&project, task, "alice", 3_600, 1_000).expect("alice claims");

    // Sanity: the pinned session confirms at its own checkout.
    let marker_before = root.join("before-move.txt");
    reservation
        .confirm_mutation(&project, 1_100, task_revision(task).as_deref(), || {
            fs::write(&marker_before, "before").expect("marker before")
        })
        .expect("pinned session confirms before the move");
    assert!(marker_before.exists());

    // Move the whole worktree; the stale session must refuse.
    let before = fs::read_to_string(&file).expect("read task before move");
    let moved = root.with_extension("moved");
    let _ = fs::remove_dir_all(&moved);
    fs::rename(&root, &moved).expect("move worktree");
    let moved_file = moved.join("backlog/tasks/task-1 - Title TASK-1.md");
    let marker_after = moved.join("after-move.txt");
    let error = reservation
        .confirm_mutation(&project, 1_200, task_revision(task).as_deref(), || {
            fs::write(&marker_after, "after").expect("marker after")
        })
        .expect_err("moved worktree must refuse confirmation");
    assert!(
        matches!(error, ClaimStoreError::CheckoutChanged { .. }),
        "{error:?}"
    );
    assert!(!marker_after.exists(), "moved session wrote after the move");
    let renew_error = renew_task(&project, &reservation, 3_600, 1_200)
        .expect_err("moved worktree must refuse renewal");
    assert!(matches!(
        renew_error,
        ClaimStoreError::CheckoutChanged { .. }
    ));
    assert_eq!(
        fs::read_to_string(&moved_file).expect("read moved after"),
        before
    );
    let _ = fs::remove_dir_all(&moved);
}

/// Criterion 3 (session expired) and stale generation: an expired
/// lease confirms nothing, renews nothing, and an old generation
/// applied after succession stays fenced.
#[test]
fn expired_lease_and_stale_generation_never_write() {
    let root = unique_project("expired");
    write_task(&root, "TASK-1", "high");
    let project = ProjectContext::open(&root).expect("open project");
    let tasks = load_all_tasks(&project).expect("load tasks");
    let task = task_in(&tasks, "TASK-1");

    let reservation = claim_task_scoped(&project, task, "alice", 60, 1_000).expect("alice claims");
    assert_eq!(reservation.generation().get(), 1);

    let marker = root.join("expired.txt");
    let error = reservation
        .confirm_mutation(&project, 2_000, task_revision(task).as_deref(), || {
            fs::write(&marker, "expired-write").expect("marker")
        })
        .expect_err("expired lease must not confirm");
    assert!(matches!(
        error,
        ClaimStoreError::Claim(ClaimError::Expired { generation: 1 })
    ));
    assert!(!marker.exists());
    let renew_error = renew_task(&project, &reservation, 60, 2_000).expect_err("expired renew");
    assert!(matches!(
        renew_error,
        ClaimStoreError::Claim(ClaimError::Expired { generation: 1 })
    ));

    // Succession after expiry: the old generation is fenced forever.
    let successor = claim_task_scoped(&project, task, "bob", 3_600, 2_000).expect("bob succeeds");
    assert_eq!(successor.generation().get(), 2);
    let stale = reservation
        .confirm_mutation(&project, 2_010, task_revision(task).as_deref(), || {
            fs::write(&marker, "stale-write").expect("marker")
        })
        .expect_err("stale generation must not confirm after succession");
    assert!(matches!(
        stale,
        ClaimStoreError::Claim(ClaimError::StaleGeneration {
            current: 2,
            presented: 1
        })
    ));
    assert!(!marker.exists());
}

/// Criterion 3 (different actor): a reservation presented for
/// another actor over the holder's task+generation confirms and
/// renews nothing, and the durable record is unchanged.
#[test]
fn different_actor_never_confirms_or_renews() {
    let root = unique_project("actor");
    write_task(&root, "TASK-1", "high");
    let project = ProjectContext::open(&root).expect("open project");
    let tasks = load_all_tasks(&project).expect("load tasks");
    let task = task_in(&tasks, "TASK-1");
    let reservation =
        claim_task_scoped(&project, task, "alice", 3_600, 1_000).expect("alice claims");

    let presented_for_bob = present_reservation(
        &project,
        task,
        "bob",
        ClaimGeneration::new(1).expect("generation 1"),
    )
    .expect("present bob");
    assert_eq!(presented_for_bob.source(), reservation.source());
    assert_eq!(presented_for_bob.task(), reservation.task());
    assert_ne!(
        presented_for_bob.holder().subject,
        reservation.holder().subject
    );

    let marker = root.join("wrong-actor.txt");
    let error = presented_for_bob
        .confirm_mutation(&project, 1_100, task_revision(task).as_deref(), || {
            fs::write(&marker, "bob-write").expect("marker")
        })
        .expect_err("different actor must not confirm");
    assert!(matches!(
        error,
        ClaimStoreError::Claim(ClaimError::WrongHolder)
    ));
    assert!(!marker.exists());
    let renew_error =
        renew_task(&project, &presented_for_bob, 3_600, 1_100).expect_err("different actor renew");
    assert!(matches!(
        renew_error,
        ClaimStoreError::Claim(ClaimError::WrongHolder)
    ));
    let release_error =
        release_task(&project, &presented_for_bob).expect_err("different actor release");
    assert!(matches!(
        release_error,
        ClaimStoreError::Claim(ClaimError::WrongHolder)
    ));

    let record = FileClaimStore::for_project(&project)
        .current("TASK-1")
        .expect("read record")
        .expect("record");
    assert_eq!(record.generation, 1);
    assert_eq!(record.holder_subject.as_deref(), Some("alice"));
    assert_eq!(record.lease_expires_at_unix, 4_600);
    assert_eq!(record.status, "active");

    // The holder's own reservation still confirms.
    reservation
        .confirm_mutation(&project, 1_100, task_revision(task).as_deref(), || {
            fs::write(&marker, "alice-write").expect("marker")
        })
        .expect("holder confirms");
    assert_eq!(
        fs::read_to_string(&marker).expect("read marker"),
        "alice-write"
    );
}

/// Criterion 2 (JSON round-trip) through `claim_next`: the outcome
/// reservation binds the confirmed record, every established JSON
/// field keeps its value, and rebuilding a reservation from the
/// JSON values confirms only in the same destination. Recovery
/// re-running `claim_next` returns the same bound reservation.
#[test]
fn claim_next_reservation_and_json_round_trip_preserve_values_and_destination() {
    let root = unique_project("json");
    write_task(&root, "TASK-1", "high");
    write_task(&root, "TASK-2", "low");
    let project = ProjectContext::open(&root).expect("open project");
    let tasks = load_all_tasks(&project).expect("load tasks");

    let outcome = claim_next(&project, &tasks, "alice", 3_600, 5_000, 8_192).expect("claim next");
    let (record, reservation) = match &outcome {
        NextClaimOutcome::Claimed {
            record,
            reservation,
            ..
        } => (record.clone(), reservation.clone()),
        other => panic!("expected claimed, got {other:?}"),
    };
    assert_eq!(record.scope, "TASK-1");
    assert_eq!(record.generation, 1);
    assert_eq!(reservation.task_id(), record.scope);
    assert_eq!(reservation.generation().get(), record.generation);
    assert_eq!(reservation.holder().subject, "alice");
    assert_eq!(reservation.provider(), PROVIDER_COMPATIBLE_FILE);
    assert_eq!(*reservation.source(), SourceScope::from_project(&project));

    let value: Value = next_claim_outcome_json(&outcome);
    assert_eq!(value["outcome"], json!("claimed"), "{value}");
    assert_eq!(value["reserved"], json!(true), "{value}");
    assert_eq!(value["recoveredExisting"], json!(false), "{value}");
    assert_eq!(value["record"]["scope"], json!("TASK-1"), "{value}");
    assert_eq!(value["record"]["generation"], json!(1), "{value}");
    assert_eq!(value["record"]["holderSubject"], json!("alice"), "{value}");
    assert_eq!(
        value["record"]["provider"],
        json!("compatible-file"),
        "{value}"
    );
    assert_eq!(
        value["record"]["claimScopeVisibility"],
        json!("local"),
        "{value}"
    );
    assert_eq!(
        value["record"]["leaseExpiresAtUnix"],
        json!(8_600),
        "{value}"
    );
    assert_eq!(value["candidate"]["taskId"], json!("TASK-1"), "{value}");
    assert_eq!(
        value["capsuleDelivery"]["status"],
        json!("delivered"),
        "{value}"
    );

    // Round-trip: rebuild from the JSON numbers/strings and confirm
    // only in the same source (the destination did not move).
    let generation = ClaimGeneration::new(
        value["record"]["generation"]
            .as_u64()
            .expect("json generation"),
    )
    .expect("json generation is a held generation");
    let task1 = task_in(&tasks, "TASK-1");
    assert_eq!(
        task1.id,
        value["candidate"]["taskId"].as_str().expect("json task")
    );
    let rebuilt = present_reservation(&project, task1, "alice", generation).expect("rebuild");
    assert_eq!(rebuilt, reservation);
    let marker = root.join("round-trip.txt");
    rebuilt
        .confirm_mutation(&project, 5_100, task_revision(task1).as_deref(), || {
            fs::write(&marker, "round-trip").expect("marker")
        })
        .expect("rebuilt reservation confirms in its source");
    assert!(marker.exists());

    // Recovery: same reservation, recovered flag, no second task.
    let recovered = claim_next(&project, &tasks, "alice", 3_600, 5_200, 8_192).expect("recover");
    match &recovered {
        NextClaimOutcome::Claimed {
            reservation: again,
            recovered_existing,
            ..
        } => {
            assert!(recovered_existing);
            assert_eq!(*again, reservation);
        }
        other => panic!("expected recovered claim, got {other:?}"),
    }
}

/// Criterion 2 on the failure path: a failed capsule delivery
/// carries the same bound reservation as the confirmed outcome,
/// and its JSON keeps the established field values byte-for-byte
/// in meaning (`taskId`, `generation`, `holderSubject`, lease).
#[test]
fn capsule_failure_reservation_matches_record_and_json_contract() {
    let root = unique_project("capsule");
    write_task(&root, "TASK-1", "high");
    write_task(&root, "TASK-2", "low");
    let project = ProjectContext::open(&root).expect("open project");
    let tasks = load_all_tasks(&project).expect("load tasks");

    let outcome = claim_next(&project, &tasks, "alice", 3_600, 5_000, 1).expect("claim next");
    let (record, reservation, failed_reservation, lease) = match &outcome {
        NextClaimOutcome::Claimed {
            record,
            reservation,
            capsule:
                CapsuleDelivery::Failed {
                    reservation: failed,
                    lease_expires_at_unix,
                    ..
                },
            ..
        } => (
            record.clone(),
            reservation.clone(),
            failed.clone(),
            *lease_expires_at_unix,
        ),
        other => panic!("expected claimed with failed capsule, got {other:?}"),
    };
    assert_eq!(failed_reservation, reservation);
    assert_eq!(failed_reservation.task_id(), record.scope);
    assert_eq!(failed_reservation.generation().get(), record.generation);
    assert_eq!(lease, 8_600);

    let delivery = capsule_delivery_json(match &outcome {
        NextClaimOutcome::Claimed { capsule, .. } => capsule,
        other => panic!("expected claimed, got {other:?}"),
    });
    assert_eq!(delivery["status"], json!("failed"), "{delivery}");
    assert_eq!(delivery["taskId"], json!("TASK-1"), "{delivery}");
    assert_eq!(delivery["generation"], json!(1), "{delivery}");
    assert_eq!(delivery["holderSubject"], json!("alice"), "{delivery}");
    assert_eq!(delivery["leaseExpiresAtUnix"], json!(8_600), "{delivery}");
    assert_eq!(
        delivery["recovery"],
        json!("re-run next --claim for the same actor to recover this reservation"),
        "{delivery}"
    );
    assert!(
        delivery["error"].as_str().is_some_and(|e| !e.is_empty()),
        "{delivery}"
    );

    let value = next_claim_outcome_json(&outcome);
    assert_eq!(value["record"]["scope"], json!("TASK-1"), "{value}");
    assert_eq!(value["record"]["generation"], json!(1), "{value}");
    assert_eq!(value["capsuleDelivery"], delivery, "{value}");

    let plain = render_next_claim_plain(&outcome);
    assert!(
        plain.contains("Capsule delivery failed for TASK-1 generation 1 holder alice"),
        "{plain}"
    );
    assert!(
        plain.contains("Recovery: re-run next --claim for the same actor"),
        "{plain}"
    );
}
