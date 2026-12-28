//! Daemon core journeys (HDB-84 / DIST-DAE1): private runtime
//! directory permissions, burst grouping, cursor recovery planning
//! against the pure fetch rule, missed-event recovery and isolated
//! per-project processing where a slow project does not block others.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hodei_boards_core::{FetchPage, RemoteEvent, SourceRevision, SyncCursor, SyncCursorKey};
use hodei_boards_store::daemon::{
    daemon_socket_path, ensure_private_runtime_dir, missed_after, plan_recovery,
    run_project_batches, BurstCoalescer, DaemonMetrics, ProjectBatch, RecoveryAction,
};
use hodei_hrn::Hrn;

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("hdb84-core-{tag}-{}-{nanos}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[cfg(unix)]
fn mode_of(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).expect("metadata").mode() & 0o777
}

#[test]
fn private_runtime_dir_is_owner_only_and_socket_path_is_private() {
    let base = temp_dir("runtime");
    let runtime = base.join("run");
    std::fs::create_dir_all(&runtime).expect("runtime base");
    // Pre-create loose so the tightening is exercised, not just creation.
    let loose = runtime.join("hodei-boards");
    std::fs::create_dir_all(&loose).expect("loose dir");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755))
            .expect("loosen dir");
    }
    let dir = ensure_private_runtime_dir(&runtime).expect("ensure private dir");
    assert_eq!(dir, loose);
    #[cfg(unix)]
    assert_eq!(mode_of(&dir), 0o700, "daemon dir must be owner-only");
    let socket = daemon_socket_path(&runtime);
    assert_eq!(socket, runtime.join("hodei-boards").join("daemon.sock"));
    assert!(socket.starts_with(&runtime));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn burst_of_notices_flushes_as_one_batch_after_quiet_window() {
    let start = Instant::now();
    let mut coalescer = BurstCoalescer::new(Duration::from_millis(50));
    for index in 0..30 {
        coalescer
            .push("proj-a", &format!("notice-{index}"), start)
            .expect("push notice");
    }
    coalescer
        .push("proj-b", "other-project", start)
        .expect("push other");
    assert_eq!(coalescer.pending_count("proj-a"), 30);
    assert_eq!(coalescer.pending_count("proj-b"), 1);
    // Still inside the quiet window: nothing is ready.
    assert!(coalescer
        .drain_ready(start + Duration::from_millis(10))
        .is_empty());
    // After the window both bursts flush, oldest first.
    let ready = coalescer.drain_ready(start + Duration::from_millis(60));
    assert_eq!(ready.len(), 2);
    let burst_a = &ready[0];
    assert_eq!(burst_a.project, "proj-a");
    assert_eq!(burst_a.count(), 30);
    assert_eq!(burst_a.details[0], "notice-0");
    assert_eq!(burst_a.details[29], "notice-29");
    assert_eq!(ready[1].project, "proj-b");
    assert_eq!(coalescer.total_pending(), 0);

    // The cap flushes early without waiting for the window.
    let mut capped = BurstCoalescer::new(Duration::from_secs(60)).with_max_batch(4);
    for index in 0..4 {
        capped.push("p", &format!("n{index}"), start).expect("push");
    }
    let flushed = capped.drain_ready(start);
    assert_eq!(flushed.len(), 1);
    assert_eq!(flushed[0].count(), 4);
}

fn cursor_key() -> SyncCursorKey {
    let hrn = Hrn::new(
        "hodei",
        "boards",
        "global",
        "acme",
        "BacklogSource",
        "src-a",
    )
    .expect("source hrn");
    SyncCursorKey::new("acme", hrn, "refs/heads/main").expect("cursor key")
}

fn rev(n: u64) -> SourceRevision {
    SourceRevision::git_sha(format!("{n:064x}"), "HEAD").expect("revision")
}

fn page(revision: SourceRevision, earliest: u64, events: Vec<RemoteEvent>) -> FetchPage {
    FetchPage::new(revision, None, earliest, events, true, 1_000).expect("fetch page")
}

#[test]
fn recovery_plan_applies_fresh_gaps_prefix_only_and_skips_duplicates() {
    let key = cursor_key();
    let cursor = SyncCursor::new(key.clone(), 2, Some(rev(2)), None, 1_000, true, false);

    let fresh = page(
        rev(4),
        1,
        vec![
            RemoteEvent::upsert(1, "HDB-1", "dup").expect("e1"),
            RemoteEvent::upsert(3, "HDB-3", "doc-3").expect("e3"),
            RemoteEvent::tombstone(4, "HDB-4").expect("e4"),
        ],
    );
    match plan_recovery(Some(&cursor), &fresh).expect("plan fresh") {
        RecoveryAction::Apply {
            events,
            duplicates_skipped,
        } => {
            assert_eq!(duplicates_skipped, 1);
            let seqs: Vec<u64> = events.iter().map(RemoteEvent::sequence).collect();
            assert_eq!(seqs, vec![3, 4]);
        }
        other => panic!("expected Apply, got {other:?}"),
    }

    let jumped = page(
        rev(9),
        8,
        vec![RemoteEvent::upsert(8, "HDB-8", "doc-8").expect("e8")],
    );
    match plan_recovery(Some(&cursor), &jumped).expect("plan gap") {
        RecoveryAction::Gap {
            expected_next,
            earliest_available,
            prefix,
            duplicates_skipped,
        } => {
            assert_eq!(expected_next, 3);
            assert_eq!(earliest_available, 8);
            assert!(prefix.is_empty());
            assert_eq!(duplicates_skipped, 0);
        }
        other => panic!("expected Gap, got {other:?}"),
    }

    // Internal jump: only the contiguous prefix may persist.
    let internal = page(
        rev(6),
        1,
        vec![
            RemoteEvent::upsert(3, "HDB-3", "doc-3").expect("e3"),
            RemoteEvent::upsert(5, "HDB-5", "doc-5").expect("e5"),
        ],
    );
    match plan_recovery(Some(&cursor), &internal).expect("plan internal gap") {
        RecoveryAction::Gap { prefix, .. } => {
            assert_eq!(prefix.len(), 1);
            assert_eq!(prefix[0].sequence(), 3);
        }
        other => panic!("expected Gap prefix, got {other:?}"),
    }

    let replay = page(
        rev(2),
        1,
        vec![RemoteEvent::upsert(2, "HDB-2", "dup").expect("e2")],
    );
    match plan_recovery(Some(&cursor), &replay).expect("plan replay") {
        RecoveryAction::UpToDate {
            cursor_sequence,
            duplicates_skipped,
        } => {
            assert_eq!(cursor_sequence, 2);
            assert_eq!(duplicates_skipped, 1);
        }
        other => panic!("expected UpToDate, got {other:?}"),
    }
    let _ = key;
}

#[test]
fn missed_after_recovers_only_events_past_the_cursor() {
    let events = vec![
        RemoteEvent::upsert(1, "HDB-1", "a").expect("e1"),
        RemoteEvent::upsert(2, "HDB-2", "b").expect("e2"),
        RemoteEvent::tombstone(3, "HDB-1").expect("e3"),
        RemoteEvent::upsert(4, "HDB-4", "d").expect("e4"),
    ];
    let missed = missed_after(&events, 2);
    let seqs: Vec<u64> = missed.iter().map(RemoteEvent::sequence).collect();
    assert_eq!(seqs, vec![3, 4]);
    assert!(missed_after(&events, 4).is_empty());
    assert_eq!(missed_after(&events, 0).len(), 4);
}

#[test]
fn slow_project_does_not_block_fast_one_and_failure_is_isolated() {
    let calls = Arc::new(AtomicUsize::new(0));
    let handler_calls = Arc::clone(&calls);
    let handler: Arc<dyn Fn(&ProjectBatch) -> Result<(), String> + Send + Sync> =
        Arc::new(move |batch: &ProjectBatch| {
            handler_calls.fetch_add(1, Ordering::SeqCst);
            match batch.project.as_str() {
                "slow" => {
                    std::thread::sleep(Duration::from_millis(400));
                    Ok(())
                }
                "broken" => Err("handler refused".to_string()),
                "panicky" => panic!("handler exploded"),
                _ => Ok(()),
            }
        });
    let batches = vec![
        ProjectBatch {
            project: "slow".to_string(),
            details: vec!["s1".to_string()],
        },
        ProjectBatch {
            project: "fast".to_string(),
            details: vec!["f1".to_string(), "f2".to_string()],
        },
        ProjectBatch {
            project: "broken".to_string(),
            details: vec!["b1".to_string()],
        },
        ProjectBatch {
            project: "panicky".to_string(),
            details: vec!["p1".to_string()],
        },
    ];
    let started = Instant::now();
    let outcomes = run_project_batches(batches, &handler);
    let wall = started.elapsed();
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    assert_eq!(outcomes.len(), 4);
    let by_project = |name: &str| {
        outcomes
            .iter()
            .find(|outcome| outcome.project == name)
            .unwrap_or_else(|| panic!("outcome for {name}"))
    };
    assert!(by_project("slow").ok);
    assert!(by_project("slow").duration >= Duration::from_millis(400));
    assert!(by_project("fast").ok);
    assert!(
        by_project("fast").duration < Duration::from_millis(400),
        "fast project must not wait for the slow one: {:?}",
        by_project("fast").duration
    );
    assert!(!by_project("broken").ok);
    assert_eq!(by_project("broken").message, "handler refused");
    assert!(!by_project("panicky").ok);
    assert_eq!(by_project("panicky").message, "handler panicked");
    assert!(
        wall < Duration::from_millis(900),
        "isolated run took {wall:?}; projects must overlap"
    );
}

#[test]
fn metrics_count_coalescing_fetches_offline_and_latency() {
    let mut metrics = DaemonMetrics::default();
    metrics.record_request();
    metrics.record_request();
    metrics.record_notify();
    metrics.record_batch(30, Duration::from_millis(12));
    metrics.record_batch(1, Duration::from_millis(3));
    metrics.record_fetch();
    metrics.record_offline_refusal();
    metrics.record_gap();
    metrics.record_recovery_cycle();
    assert_eq!(metrics.requests_total(), 2);
    assert_eq!(metrics.notifies_total(), 1);
    assert_eq!(metrics.batches_total(), 2);
    assert_eq!(metrics.coalesced_events(), 29);
    assert_eq!(metrics.fetches_total(), 1);
    assert_eq!(metrics.offline_refusals(), 1);
    assert_eq!(metrics.gap_refusals(), 1);
    assert_eq!(metrics.recovery_cycles(), 1);
    assert_eq!(metrics.last_batch_latency_ms(), 3);
    assert_eq!(metrics.max_batch_latency_ms(), 12);
}

#[test]
fn metrics_separate_cursor_reads_from_effective_recoveries() {
    // HDB-103: loading a cursor is a read, never a recovery. A
    // scheduler cycle with only reads moves no recovery counter;
    // a failed page moves only the failure counter.
    let mut metrics = DaemonMetrics::default();
    metrics.record_cursor_read();
    metrics.record_cursor_read();
    metrics.record_recovery_cycle();
    assert_eq!(metrics.cursor_reads_total(), 2);
    assert_eq!(metrics.recovery_cycles(), 1);
    assert_eq!(metrics.recoveries_total(), 0);
    assert_eq!(metrics.recovery_failures_total(), 0);

    metrics.record_recovery_failure();
    assert_eq!(metrics.recoveries_total(), 0);
    assert_eq!(metrics.recovery_failures_total(), 1);

    metrics.record_recovery_success();
    assert_eq!(metrics.recoveries_total(), 1);
    assert_eq!(metrics.recovery_failures_total(), 1);
    assert_eq!(metrics.cursor_reads_total(), 2);
}

#[test]
fn metrics_separate_cancelled_and_worker_failed_recovery_tasks() {
    // HDB-120: cancellation and internal worker failures count
    // apart from completed cycles, and admission pressure is
    // observable through the active peak and the pending gauge.
    let mut metrics = DaemonMetrics::default();
    metrics.observe_recovery_active(3);
    metrics.observe_recovery_active(8);
    metrics.observe_recovery_active(2);
    metrics.set_recovery_pending(42);
    assert_eq!(metrics.recovery_active_max(), 8);
    assert_eq!(metrics.recovery_pending(), 42);
    metrics.set_recovery_pending(0);
    assert_eq!(metrics.recovery_pending(), 0);

    metrics.record_recovery_tasks_cancelled(5);
    metrics.record_recovery_worker_failures(1);
    metrics.record_recovery_cycle_interrupted();
    assert_eq!(metrics.recovery_tasks_cancelled_total(), 5);
    assert_eq!(metrics.recovery_worker_failures_total(), 1);
    assert_eq!(metrics.recovery_cycles_interrupted_total(), 1);
    assert_eq!(metrics.recovery_cycles(), 0);
    assert_eq!(metrics.recovery_failures_total(), 0);
    assert_eq!(metrics.recoveries_total(), 0);
}
