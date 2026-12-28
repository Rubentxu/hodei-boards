//! Rehearsal journeys (HDB-97 / DIST-MIG2) over a file-backed
//! journal: an interrupted apply resumes after the store is closed
//! and reopened without duplicating any element, the comparison
//! against the plan names missing, mismatched and extra files, and
//! a revert preserves post-apply test writes while leaving the
//! source as the single active authority.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_boards_store::{
    apply_rehearsal, compare_rehearsal, payload_hash, rehearsal_apply_key, rehearsal_apply_ref,
    rehearsal_authority, revert_rehearsal, ApplyEntryStatus, ApplyOptions, ComparisonStatus,
    OperationState, OperationStore, RehearsalElement, RehearsalError, RehearsalPlan, RevertOutcome,
    SqliteOperationStore, REHEARSAL_MARKER_FILE,
};

const SOURCE_KEY: &str = "hrn:hodei:boards:global:acme:BacklogSource/hdb-mig2-rehearsal";
static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let unique = COUNTER.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "hodei-boards-rehearsal-{tag}-{}-{nanos}-{unique}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn write(root: &Path, rel: &str, content: &str) {
    let path = root.join(rel);
    fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
    fs::write(&path, content).expect("write fixture");
}

fn plan_for(files: &[(&str, &str)]) -> RehearsalPlan {
    let mut elements: Vec<RehearsalElement> = files
        .iter()
        .map(|(path, content)| RehearsalElement {
            path: (*path).to_string(),
            fingerprint: payload_hash(content.as_bytes()),
        })
        .collect();
    elements.sort_by(|a, b| a.path.cmp(&b.path));
    RehearsalPlan {
        rehearsal_id: "mig2-store".to_string(),
        preview_fingerprint: payload_hash(b"mig2-store-preview"),
        source_key: SOURCE_KEY.to_string(),
        writer_id: "mig2-rehearsal".to_string(),
        elements,
    }
}

const FILES: [(&str, &str); 3] = [
    ("a.txt", "alpha\n"),
    ("b.txt", "beta\n"),
    ("sub/c.txt", "gamma\n"),
];

fn seeded_source(root: &Path) -> RehearsalPlan {
    for (path, content) in FILES {
        write(root, path, content);
    }
    plan_for(&FILES)
}

#[tokio::test]
async fn interrupted_apply_resumes_after_reopen_without_duplicates() {
    let base = scratch("resume");
    let source = base.join("source");
    let destination = base.join("destination");
    let db_path = base.join("state").join("ops.db");
    let plan = seeded_source(&source);

    // First leg: interrupt after one newly applied element, as a
    // crash between elements would leave it.
    let interrupted = {
        let store = SqliteOperationStore::open_local(&db_path).expect("open store");
        let report = apply_rehearsal(
            &store,
            &plan,
            &source,
            &destination,
            &ApplyOptions {
                interrupt_after_new: Some(1),
            },
        )
        .await
        .expect("interrupted apply");
        assert!(report.interrupted, "{report:?}");
        assert_eq!(report.remaining, 2);
        assert_eq!(report.entries.len(), 1);
        assert_eq!(report.entries[0].status, ApplyEntryStatus::Applied);
        report
    };
    assert!(destination.join("a.txt").is_file());
    assert!(!destination.join("b.txt").exists());
    assert!(destination.join(REHEARSAL_MARKER_FILE).is_file());
    assert!(rehearsal_authority(&destination)
        .expect("authority")
        .is_some());
    // The source stays byte-identical while the trial runs.
    for (path, content) in FILES {
        assert_eq!(
            fs::read_to_string(source.join(path)).expect("source"),
            content
        );
    }

    // Resume on a freshly reopened store over the same file: the
    // confirmed element replays, the rest apply exactly once.
    let store = SqliteOperationStore::open_local(&db_path).expect("reopen store");
    let resumed = apply_rehearsal(
        &store,
        &plan,
        &source,
        &destination,
        &ApplyOptions::default(),
    )
    .await
    .expect("resumed apply");
    assert!(resumed.completed(), "{resumed:?}");
    assert_eq!(resumed.entries.len(), 3);
    assert_eq!(
        resumed.entries[0].status,
        ApplyEntryStatus::AlreadyConfirmed
    );
    assert_eq!(resumed.entries[1].status, ApplyEntryStatus::Applied);
    assert_eq!(resumed.entries[2].status, ApplyEntryStatus::Applied);

    // Exactly one confirmed operation per element, nothing pending.
    for (index, element) in plan.elements.iter().enumerate() {
        let key = rehearsal_apply_key(&plan.rehearsal_id, index, &element.fingerprint);
        let record = store
            .get(&key)
            .await
            .expect("get")
            .expect("one record per element");
        assert_eq!(record.state, OperationState::Confirmed, "key {key}");
    }
    let ref_name = rehearsal_apply_ref(&plan.rehearsal_id);
    assert!(
        store
            .pending_queue(SOURCE_KEY, &ref_name)
            .await
            .expect("pending queue")
            .is_empty(),
        "no element may stay pending"
    );
    assert!(store
        .unresolved(SOURCE_KEY, &ref_name)
        .await
        .expect("unresolved")
        .is_empty());

    // A third run is a pure replay: still complete, still no copy.
    let replayed = apply_rehearsal(
        &store,
        &plan,
        &source,
        &destination,
        &ApplyOptions::default(),
    )
    .await
    .expect("replay apply");
    assert!(replayed.completed());
    assert!(replayed
        .entries
        .iter()
        .all(|entry| entry.status == ApplyEntryStatus::AlreadyConfirmed));

    let comparison = compare_rehearsal(&plan, &destination).expect("compare");
    assert!(comparison.matches_plan(), "{}", comparison.render_plain());
    let _ = fs::remove_dir_all(&base);
    let _ = interrupted;
}

#[tokio::test]
async fn compare_names_missing_mismatch_and_extras() {
    let base = scratch("compare");
    let source = base.join("source");
    let destination = base.join("destination");
    let store = SqliteOperationStore::in_memory().expect("store");
    let plan = seeded_source(&source);
    apply_rehearsal(
        &store,
        &plan,
        &source,
        &destination,
        &ApplyOptions::default(),
    )
    .await
    .expect("apply");

    fs::remove_file(destination.join("b.txt")).expect("remove b");
    write(&destination, "a.txt", "alpha edited after apply\n");
    write(&destination, "extra.txt", "not in the plan\n");

    let comparison = compare_rehearsal(&plan, &destination).expect("compare");
    assert!(!comparison.matches_plan(), "{}", comparison.render_plain());
    let by_path: std::collections::BTreeMap<&str, &ComparisonStatus> = comparison
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), &entry.status))
        .collect();
    assert!(matches!(
        by_path["a.txt"],
        ComparisonStatus::Mismatch { .. }
    ));
    assert_eq!(*by_path["b.txt"], ComparisonStatus::Missing);
    assert_eq!(*by_path["sub/c.txt"], ComparisonStatus::Matched);
    assert_eq!(comparison.extras, vec!["extra.txt".to_string()]);
    let _ = fs::remove_dir_all(&base);
}

#[tokio::test]
async fn revert_preserves_test_writes_and_leaves_one_authority() {
    let base = scratch("revert");
    let source = base.join("source");
    let destination = base.join("destination");
    let store = SqliteOperationStore::in_memory().expect("store");
    let plan = seeded_source(&source);
    apply_rehearsal(
        &store,
        &plan,
        &source,
        &destination,
        &ApplyOptions::default(),
    )
    .await
    .expect("apply");

    // Test writes after applying: one edited placed file, one new file.
    write(&destination, "b.txt", "beta plus a test write\n");
    write(&destination, "local-only.txt", "written after apply\n");

    let report = revert_rehearsal(&store, &plan, &destination)
        .await
        .expect("revert");
    assert!(report.marker_removed, "{}", report.render_plain());
    let outcomes: std::collections::BTreeMap<&str, RevertOutcome> = report
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry.outcome))
        .collect();
    assert_eq!(outcomes["a.txt"], RevertOutcome::Removed);
    assert_eq!(outcomes["b.txt"], RevertOutcome::PreservedModified);
    assert_eq!(outcomes["sub/c.txt"], RevertOutcome::Removed);

    assert!(!destination.join("a.txt").exists());
    assert!(!destination.join("sub/c.txt").exists());
    assert!(!destination.join("sub").exists(), "empty parents pruned");
    assert_eq!(
        fs::read_to_string(destination.join("b.txt")).expect("preserved b"),
        "beta plus a test write\n"
    );
    assert_eq!(
        fs::read_to_string(destination.join("local-only.txt")).expect("preserved extra"),
        "written after apply\n"
    );
    // One authority remains: the marker is gone, the source intact.
    assert!(rehearsal_authority(&destination)
        .expect("authority")
        .is_none());
    for (path, content) in FILES {
        assert_eq!(
            fs::read_to_string(source.join(path)).expect("source"),
            content
        );
    }

    // A second revert cannot delete anything: no marker, typed refusal.
    let error = revert_rehearsal(&store, &plan, &destination)
        .await
        .expect_err("second revert must be refused");
    assert!(
        matches!(error, RehearsalError::DestinationNotRehearsal),
        "{error:?}"
    );
    assert_eq!(
        fs::read_to_string(destination.join("b.txt")).expect("b survives"),
        "beta plus a test write\n"
    );
    let _ = fs::remove_dir_all(&base);
}

#[tokio::test]
async fn apply_refuses_unsafe_destinations_and_source_drift() {
    let base = scratch("refusals");
    let source = base.join("source");
    let store = SqliteOperationStore::in_memory().expect("store");
    let plan = seeded_source(&source);

    let same = apply_rehearsal(&store, &plan, &source, &source, &ApplyOptions::default())
        .await
        .expect_err("source as destination must be refused");
    assert!(
        matches!(same, RehearsalError::SourceEqualsDestination),
        "{same:?}"
    );

    let inside = apply_rehearsal(
        &store,
        &plan,
        &source,
        &source.join("trial"),
        &ApplyOptions::default(),
    )
    .await
    .expect_err("nested destination must be refused");
    assert!(
        matches!(inside, RehearsalError::DestinationInsideSource),
        "{inside:?}"
    );

    // A marker naming another rehearsal refuses the destination.
    let destination = base.join("destination");
    fs::create_dir_all(&destination).expect("destination");
    write(
        &destination,
        REHEARSAL_MARKER_FILE,
        "{\"schemaVersion\":1,\"rehearsalId\":\"other-trial\",\"previewFingerprint\":\"0000000000000000000000000000000000000000000000000000000000000000\"}\n",
    );
    let mismatched = apply_rehearsal(
        &store,
        &plan,
        &source,
        &destination,
        &ApplyOptions::default(),
    )
    .await
    .expect_err("foreign marker must be refused");
    assert!(
        matches!(mismatched, RehearsalError::MarkerMismatch { .. }),
        "{mismatched:?}"
    );

    // Source drift after the plan was pinned: nothing is copied.
    let drift_base = scratch("drift");
    let drift_source = drift_base.join("source");
    let drift_destination = drift_base.join("destination");
    let drift_plan = seeded_source(&drift_source);
    write(&drift_source, "a.txt", "alpha drifted\n");
    let drift = apply_rehearsal(
        &store,
        &drift_plan,
        &drift_source,
        &drift_destination,
        &ApplyOptions::default(),
    )
    .await
    .expect_err("drifted source must be refused");
    assert!(
        matches!(drift, RehearsalError::SourceDrift { .. }),
        "{drift:?}"
    );
    assert!(!drift_destination.join("a.txt").exists());

    let _ = fs::remove_dir_all(&base);
    let _ = fs::remove_dir_all(&drift_base);
}

/// Exact tree image: every directory and file below `root` as
/// forward-slash relative paths, files mapped to their bytes.
fn destination_snapshot(
    root: &Path,
) -> (
    std::collections::BTreeMap<String, String>,
    std::collections::BTreeSet<String>,
) {
    let mut files = std::collections::BTreeMap::new();
    let mut dirs = std::collections::BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(directory) = stack.pop() {
        for entry in fs::read_dir(&directory).expect("read dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            let relative = path
                .strip_prefix(root)
                .expect("path under root")
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                dirs.insert(relative);
                stack.push(path);
            } else {
                files.insert(
                    relative,
                    fs::read_to_string(&path).expect("read file bytes"),
                );
            }
        }
    }
    (files, dirs)
}

#[tokio::test]
async fn interrupted_apply_reverts_to_the_exact_origin_tree() {
    let base = scratch("interrupt-revert");
    let source = base.join("source");
    let destination = base.join("destination");
    let db_path = base.join("state").join("ops.db");
    let files: [(&str, &str); 4] = [
        ("a.txt", "alpha\n"),
        ("deep/nested/d.txt", "delta\n"),
        ("sub/c.txt", "gamma\n"),
        ("z.txt", "omega\n"),
    ];
    for (path, content) in files {
        write(&source, path, content);
    }
    let plan = plan_for(&files);

    // Origin tree: destination content the plan never names must
    // survive the whole rehearsal byte for byte.
    write(&destination, "keep.txt", "origin keep\n");
    write(&destination, "sub/keep.txt", "origin sibling\n");
    let origin = destination_snapshot(&destination);

    // Interrupt the apply after two newly confirmed elements, as a
    // crash between elements would leave it, then drop the store.
    {
        let store = SqliteOperationStore::open_local(&db_path).expect("open store");
        let report = apply_rehearsal(
            &store,
            &plan,
            &source,
            &destination,
            &ApplyOptions {
                interrupt_after_new: Some(2),
            },
        )
        .await
        .expect("interrupted apply");
        assert!(report.interrupted, "{report:?}");
        assert_eq!(report.remaining, 2);
        assert_eq!(report.entries.len(), 2);
    }
    assert!(destination.join("a.txt").is_file());
    assert!(destination.join("deep/nested/d.txt").is_file());
    assert!(!destination.join("sub/c.txt").exists());
    assert!(!destination.join("z.txt").exists());
    assert!(destination.join(REHEARSAL_MARKER_FILE).is_file());

    // Revert the partial rehearsal on a reopened store: placed
    // files are removed, unplaced ones are already absent, and
    // nothing the rehearsal created may remain behind.
    let store = SqliteOperationStore::open_local(&db_path).expect("reopen store");
    let report = revert_rehearsal(&store, &plan, &destination)
        .await
        .expect("revert partial apply");
    let outcomes: Vec<RevertOutcome> = report.entries.iter().map(|entry| entry.outcome).collect();
    assert_eq!(
        outcomes,
        vec![
            RevertOutcome::Removed,
            RevertOutcome::Removed,
            RevertOutcome::AlreadyAbsent,
            RevertOutcome::AlreadyAbsent,
        ],
        "{}",
        report.render_plain()
    );
    assert!(report.marker_removed, "{}", report.render_plain());
    assert!(rehearsal_authority(&destination)
        .expect("authority")
        .is_none());
    assert_eq!(destination_snapshot(&destination), origin);
    for (path, content) in files {
        assert_eq!(
            fs::read_to_string(source.join(path)).expect("source bytes"),
            content
        );
    }
    let _ = fs::remove_dir_all(&base);
}
