//! Offline conservation journeys (HDB-74 / DIST-SYN2): the change and
//! its reproducible payload commit in one transaction, a restart
//! hands the original body and destination back, repeating a push
//! after a lost response returns the same receipt without a second
//! emission, and an indeterminate outcome is consulted before any
//! re-emission. A real subprocess is killed mid-save to prove the
//! both-records-or-neither property under process death.

#[allow(dead_code)]
mod common;

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex as StdMutex;

use async_trait::async_trait;
use hodei_boards_store::local_project::{LocalProject, LocalProjectParams, NewTask};
use hodei_boards_store::{
    payload_hash, push_queued, ObservedOutcome, OpStoreError, OperationState, OperationStore,
    PrepareOperation, PushAuthority, PushPort, QueuedOperation, Receipt, SourceProfile,
    SqliteOperationStore, SubmitOutcome,
};

const SRC_NAME: &str = "offline-queue-src";

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "hdb74-{tag}-{}-{:?}",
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

/// In-memory store with writer-a holding generation 1 on the common ref.
async fn leased_store(src: &str) -> hodei_boards_store::SqliteOperationStore {
    let store = hodei_boards_store::SqliteOperationStore::in_memory().expect("store");
    store
        .acquire_writer(src, common::REF, "writer-a", None, 0)
        .await
        .expect("acquire");
    store
}

fn prepare_req(
    key: &str,
    src: &str,
    payload: &[u8],
    expected_old: Option<&str>,
) -> PrepareOperation {
    common::prepare(
        key,
        src,
        payload,
        "writer-a",
        1,
        expected_old,
        SourceProfile::ExternalRemote,
    )
}

#[tokio::test]
async fn prepared_payload_survives_reopen_with_original_destination() {
    let dir = temp_dir("reopen");
    let db_path = dir.join("state").join("ops.db");
    let src = common::source(SRC_NAME);
    let payload: &[u8] = b"body\0\xff\xfe-original-payload";
    {
        let store = hodei_boards_store::SqliteOperationStore::open_local(&db_path).expect("open");
        store
            .acquire_writer(&src, common::REF, "writer-a", None, 0)
            .await
            .expect("acquire");
        store
            .prepare_and_enqueue_audit(prepare_req("op-body", &src, payload, Some("r-base")), None)
            .await
            .expect("prepare");
    }
    // Restart: a fresh store over the same file recovers the body and
    // the destination exactly as prepared.
    let reopened = hodei_boards_store::SqliteOperationStore::open_local(&db_path).expect("reopen");
    let queued = reopened
        .queued("op-body")
        .await
        .expect("queued lookup")
        .expect("queued op exists");
    assert_eq!(queued.payload, payload, "original body recovered verbatim");
    assert_eq!(queued.record.source_key, src, "original authority");
    assert_eq!(
        queued.record.ref_name,
        common::REF,
        "original destination ref"
    );
    assert_eq!(
        queued.record.expected_old_ref_value.as_deref(),
        Some("r-base"),
        "explicit CAS base conserved"
    );
    assert_eq!(queued.record.writer_id, "writer-a");
    assert_eq!(queued.record.generation, 1);
    assert_eq!(queued.record.profile, SourceProfile::ExternalRemote);
    assert_eq!(queued.record.state, OperationState::Prepared);
    // The remote-side hash proves identity; it is not the body.
    let receipt = reopened.receipt("op-body").await.expect("receipt");
    assert_eq!(receipt.payload_hash, payload_hash(payload));
    let queue = reopened
        .pending_queue(&src, common::REF)
        .await
        .expect("pending queue");
    assert_eq!(queue.len(), 1);
    assert_eq!(queue[0].payload, payload);
    std::fs::remove_dir_all(&dir).ok();
}

#[tokio::test]
async fn injected_failure_inside_prepare_leaves_neither_record_nor_payload() {
    let src = common::source(SRC_NAME);
    let store = leased_store(&src).await;
    let ev_ok = common::audit_event("ev-shared", "op-ok", "prepared", &src, None, None);
    store
        .prepare_and_enqueue_audit(
            prepare_req("op-ok", &src, b"ok-body", None),
            Some(ev_ok.clone()),
        )
        .await
        .expect("prepare op-ok");

    // The conflicting audit event fails *inside* the prepare
    // transaction, after the operation row was inserted: the whole
    // save must roll back, leaving neither the record nor its payload.
    let mut ev_conflict = ev_ok;
    ev_conflict.operation_key = Some("op-bad".to_string());
    ev_conflict.outcome = "tampered".to_string();
    let err = store
        .prepare_and_enqueue_audit(
            prepare_req("op-bad", &src, b"bad-body", None),
            Some(ev_conflict),
        )
        .await
        .expect_err("conflicting audit event must fail the save");
    assert!(
        matches!(err, OpStoreError::PayloadMismatch { .. }),
        "unexpected: {err:?}"
    );
    assert!(
        store.get("op-bad").await.expect("get op-bad").is_none(),
        "no operation record survived the failed save"
    );
    assert!(
        store
            .queued("op-bad")
            .await
            .expect("queued op-bad")
            .is_none(),
        "no payload body survived the failed save"
    );
    let queue = store.pending_queue(&src, common::REF).await.expect("queue");
    let keys: Vec<&str> = queue
        .iter()
        .map(|q| q.record.idempotency_key.as_str())
        .collect();
    assert_eq!(keys, vec!["op-ok"], "only the committed save is queued");
    assert_eq!(queue[0].payload, b"ok-body".to_vec());
}

/// Fake remote: counts submissions and records what it applied, so
/// `observe` can answer from its persisted state. With
/// `lose_first_response` the first submission is applied but reported
/// as `Unknown`, simulating a response lost after the remote write
/// landed.
struct FakePort {
    authority: PushAuthority,
    submits: AtomicUsize,
    observes: AtomicUsize,
    applied: StdMutex<Option<(String, String)>>,
    lose_first_response: bool,
}

impl FakePort {
    fn new(src: &str) -> Self {
        Self {
            authority: PushAuthority {
                source_key: src.to_string(),
                ref_name: common::REF.to_string(),
                profile: SourceProfile::ExternalRemote,
            },
            submits: AtomicUsize::new(0),
            observes: AtomicUsize::new(0),
            applied: StdMutex::new(None),
            lose_first_response: false,
        }
    }

    fn submit_count(&self) -> usize {
        self.submits.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl PushPort for FakePort {
    fn authority(&self) -> PushAuthority {
        self.authority.clone()
    }

    async fn submit(&self, _queued: &QueuedOperation) -> Result<SubmitOutcome, OpStoreError> {
        let n = self.submits.fetch_add(1, Ordering::SeqCst) + 1;
        *self.applied.lock().expect("applied lock") =
            Some(("c-push".to_string(), "r-push".to_string()));
        if self.lose_first_response && n == 1 {
            return Ok(SubmitOutcome::Unknown {
                reason: "response lost after remote apply".to_string(),
            });
        }
        Ok(SubmitOutcome::Applied {
            confirmed_commit: "c-push".to_string(),
            confirmed_ref_value: "r-push".to_string(),
        })
    }

    async fn observe(&self, _queued: &QueuedOperation) -> Result<ObservedOutcome, OpStoreError> {
        self.observes.fetch_add(1, Ordering::SeqCst);
        Ok(match &*self.applied.lock().expect("applied lock") {
            Some((commit, ref_value)) => ObservedOutcome::Present {
                confirmed_commit: commit.clone(),
                confirmed_ref_value: ref_value.clone(),
            },
            None => ObservedOutcome::Absent,
        })
    }
}

fn receipt_fields(receipt: &Receipt) -> (OperationState, Option<String>, Option<String>) {
    (
        receipt.state,
        receipt.confirmed_commit.clone(),
        receipt.confirmed_ref_value.clone(),
    )
}

#[tokio::test]
async fn repeating_push_after_lost_response_returns_same_receipt_once() {
    let src = common::source(SRC_NAME);
    let store = leased_store(&src).await;
    store
        .prepare_and_enqueue_audit(prepare_req("op-push", &src, b"push-body", None), None)
        .await
        .expect("prepare");
    let port = FakePort::new(&src);

    let first = push_queued(&store, &port, "op-push", "writer-a", 1)
        .await
        .expect("first push");
    assert_eq!(
        receipt_fields(&first),
        (
            OperationState::Confirmed,
            Some("c-push".to_string()),
            Some("r-push".to_string())
        )
    );
    assert_eq!(port.submit_count(), 1);

    // The first response is dropped on the floor (lost). Repeating
    // the push consults the operation and returns the same persisted
    // receipt without emitting a second change.
    let retry = push_queued(&store, &port, "op-push", "writer-a", 1)
        .await
        .expect("retry push");
    assert_eq!(retry, first, "same receipt after lost response");
    assert_eq!(port.submit_count(), 1, "no duplicate submission");
    assert_eq!(
        port.observes.load(Ordering::SeqCst),
        0,
        "a confirmed operation needs no remote consultation"
    );

    // Reusing the key with a different payload fails and changes
    // nothing; a semantic change requires a new identity.
    let err = store
        .prepare_and_enqueue_audit(prepare_req("op-push", &src, b"other-body", None), None)
        .await
        .expect_err("different payload under same key must fail");
    assert!(
        matches!(err, OpStoreError::PayloadMismatch { .. }),
        "unexpected: {err:?}"
    );
    let queued = store
        .queued("op-push")
        .await
        .expect("queued")
        .expect("still queued historically");
    assert_eq!(queued.payload, b"push-body".to_vec());
    assert_eq!(queued.record.state, OperationState::Confirmed);
    assert!(
        store
            .pending_queue(&src, common::REF)
            .await
            .expect("queue")
            .is_empty(),
        "confirmed operations leave the local queue once the receipt persists"
    );
}

#[tokio::test]
async fn unknown_outcome_is_consulted_before_any_reemission() {
    let src = common::source(SRC_NAME);
    let store = leased_store(&src).await;
    store
        .prepare_and_enqueue_audit(prepare_req("op-unknown", &src, b"unknown-body", None), None)
        .await
        .expect("prepare");
    let mut port = FakePort::new(&src);
    port.lose_first_response = true;

    let first = push_queued(&store, &port, "op-unknown", "writer-a", 1)
        .await
        .expect("first push returns indeterminate receipt");
    assert_eq!(first.state, OperationState::Indeterminate);
    assert_eq!(port.submit_count(), 1, "the payload was emitted once");

    // Retry: the operation is consulted (`observe`) and reconciled,
    // never blindly re-emitted under the same key.
    let retry = push_queued(&store, &port, "op-unknown", "writer-a", 1)
        .await
        .expect("consulting retry");
    assert_eq!(
        receipt_fields(&retry),
        (
            OperationState::Confirmed,
            Some("c-push".to_string()),
            Some("r-push".to_string())
        ),
        "consultation resolved the operation to its applied outcome"
    );
    assert_eq!(port.submit_count(), 1, "still exactly one emission");
    assert!(
        port.observes.load(Ordering::SeqCst) >= 1,
        "the remote was consulted before re-emitting"
    );

    let again = push_queued(&store, &port, "op-unknown", "writer-a", 1)
        .await
        .expect("third push");
    assert_eq!(again, retry);
    assert_eq!(port.submit_count(), 1);
}

#[tokio::test]
async fn indeterminate_absent_consultation_fails_without_emitting() {
    let src = common::source(SRC_NAME);
    let store = leased_store(&src).await;
    store
        .prepare_and_enqueue_audit(prepare_req("op-absent", &src, b"absent-body", None), None)
        .await
        .expect("prepare");
    // Crash window: marked indeterminate, but the remote never applied.
    store
        .mark_indeterminate("op-absent", "writer-a", 1, "crash after submit attempt")
        .await
        .expect("mark indeterminate");
    let port = FakePort::new(&src);

    let receipt = push_queued(&store, &port, "op-absent", "writer-a", 1)
        .await
        .expect("consulting push");
    assert_eq!(receipt.state, OperationState::Failed);
    assert_eq!(
        port.submit_count(),
        0,
        "absent outcome is never re-emitted blindly"
    );

    let retry = push_queued(&store, &port, "op-absent", "writer-a", 1)
        .await
        .expect("retry");
    assert_eq!(retry, receipt, "terminal failed receipt replays");
    assert_eq!(port.submit_count(), 0);
}

#[tokio::test]
async fn push_revalidates_identity_authority_revision_and_generation() {
    let src = common::source(SRC_NAME);

    // Generation the operation does not hold: refused before emission.
    {
        let store = leased_store(&src).await;
        store
            .prepare_and_enqueue_audit(prepare_req("op-gen", &src, b"g", None), None)
            .await
            .expect("prepare");
        let port = FakePort::new(&src);
        let err = push_queued(&store, &port, "op-gen", "writer-a", 2)
            .await
            .expect_err("stale generation must fail");
        assert!(
            matches!(err, OpStoreError::StaleGeneration { .. }),
            "unexpected: {err:?}"
        );
        assert_eq!(port.submit_count(), 0, "nothing emitted");
    }

    // A writer other than the operation's own: refused before emission.
    {
        let store = leased_store(&src).await;
        store
            .prepare_and_enqueue_audit(prepare_req("op-writer", &src, b"w", None), None)
            .await
            .expect("prepare");
        let port = FakePort::new(&src);
        let err = push_queued(&store, &port, "op-writer", "writer-b", 1)
            .await
            .expect_err("foreign writer must fail");
        assert!(
            matches!(err, OpStoreError::StaleGeneration { .. }),
            "unexpected: {err:?}"
        );
        assert_eq!(port.submit_count(), 0, "nothing emitted");
    }

    // Authority the port does not declare: refused before emission.
    {
        let store = leased_store(&src).await;
        store
            .prepare_and_enqueue_audit(prepare_req("op-auth", &src, b"a", None), None)
            .await
            .expect("prepare");
        let port = FakePort::new(&common::source("some-other-source"));
        let err = push_queued(&store, &port, "op-auth", "writer-a", 1)
            .await
            .expect_err("authority mismatch must fail");
        assert!(
            matches!(err, OpStoreError::AuthorityMismatch { .. }),
            "unexpected: {err:?}"
        );
        assert_eq!(port.submit_count(), 0, "nothing emitted");
    }

    // Revision moved past the explicit base: refused before emission.
    {
        let store = leased_store(&src).await;
        store
            .prepare_and_enqueue_audit(prepare_req("op-base", &src, b"b0", None), None)
            .await
            .expect("prepare base");
        store
            .confirm_and_enqueue_audit(
                common::confirm("op-base", "writer-a", 1, "c0", "r0", None),
                None,
            )
            .await
            .expect("confirm base");
        store
            .prepare_and_enqueue_audit(prepare_req("op-stale", &src, b"s", Some("r0")), None)
            .await
            .expect("prepare stale candidate");
        store
            .prepare_and_enqueue_audit(prepare_req("op-winner", &src, b"w", Some("r0")), None)
            .await
            .expect("prepare winner");
        store
            .confirm_and_enqueue_audit(
                common::confirm("op-winner", "writer-a", 1, "c1", "r1", Some("r0")),
                None,
            )
            .await
            .expect("confirm winner moves head past r0");
        let port = FakePort::new(&src);
        let err = push_queued(&store, &port, "op-stale", "writer-a", 1)
            .await
            .expect_err("moved revision must fail");
        assert!(
            matches!(err, OpStoreError::StaleRef { ref current } if current.as_deref() == Some("r1")),
            "unexpected: {err:?}"
        );
        assert_eq!(port.submit_count(), 0, "nothing emitted");
        let still = store.get("op-stale").await.expect("get").expect("exists");
        assert_eq!(
            still.state,
            OperationState::Prepared,
            "still queued locally"
        );
    }

    // Unknown key: consultation fails, nothing is invented or emitted.
    {
        let store = leased_store(&src).await;
        let port = FakePort::new(&src);
        let err = push_queued(&store, &port, "op-nope", "writer-a", 1)
            .await
            .expect_err("unknown key must fail");
        assert!(
            matches!(err, OpStoreError::NotFound { .. }),
            "unexpected: {err:?}"
        );
        assert_eq!(port.submit_count(), 0);
    }
}

const KILL_ENV: &str = "HDB74_KILL_DIR";
const KILL_PREFIX: &str = "op-kill-";

fn kill_payload(i: u64) -> Vec<u8> {
    format!("kill-payload-{i}-{}", "x".repeat(48)).into_bytes()
}

/// Child half of the kill journey: when `HDB74_KILL_DIR` is set, this
/// process prepares operations in a loop until the parent kills it
/// mid-save. Without the variable it returns at once.
#[tokio::test(flavor = "current_thread")]
async fn kill_child_entry() {
    let Some(dir) = std::env::var_os(KILL_ENV) else {
        return;
    };
    let dir = PathBuf::from(dir);
    let src = common::source(SRC_NAME);
    let store = SqliteOperationStore::open_local(&dir.join("ops.db")).expect("child open");
    store
        .acquire_writer(&src, common::REF, "writer-a", None, 0)
        .await
        .expect("child acquire");
    let mut i: u64 = 0;
    loop {
        let key = format!("{KILL_PREFIX}{i}");
        store
            .prepare_and_enqueue_audit(prepare_req(&key, &src, &kill_payload(i), None), None)
            .await
            .expect("child prepare");
        i += 1;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn process_kill_leaves_complete_prefix_with_recoverable_bodies() {
    let dir = temp_dir("kill");
    let exe = std::env::current_exe().expect("test binary path");
    let mut child = std::process::Command::new(exe)
        .args(["--exact", "kill_child_entry", "--nocapture"])
        .env(KILL_ENV, &dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn child");

    // Wait until the child's first save is observably durable, then
    // kill it - the cut lands somewhere inside the save loop.
    let src = common::source(SRC_NAME);
    let db_path = dir.join("ops.db");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut first_save_seen = false;
    while std::time::Instant::now() < deadline {
        if let Ok(store) = SqliteOperationStore::open_local(&db_path) {
            let first_key = format!("{KILL_PREFIX}0");
            if let Ok(Some(_)) = store.queued(&first_key).await {
                first_save_seen = true;
                break;
            }
        }
        if child.try_wait().expect("poll child").is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    // Let the loop land a few more saves so the cut falls well inside
    // the save stream rather than right after the first commit.
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    child.kill().expect("kill child");
    let status = child.wait().expect("wait child");
    assert!(
        first_save_seen,
        "child never committed a first save; status {status}"
    );

    // After the kill: a complete prefix of operations, each with its
    // original body and destination; the first missing index and
    // everything after it have neither record nor payload.
    let store = SqliteOperationStore::open_local(&db_path).expect("reopen after kill");
    let mut present: u64 = 0;
    loop {
        let key = format!("{KILL_PREFIX}{present}");
        let queued = match store.queued(&key).await.expect("queued lookup") {
            Some(q) => q,
            None => break,
        };
        assert_eq!(
            queued.payload,
            kill_payload(present),
            "body of {key} recovered verbatim"
        );
        assert_eq!(queued.record.source_key, src);
        assert_eq!(queued.record.ref_name, common::REF);
        assert_eq!(queued.record.expected_old_ref_value, None);
        assert_eq!(queued.record.writer_id, "writer-a");
        assert_eq!(queued.record.generation, 1);
        assert_eq!(
            payload_hash(&queued.payload),
            queued.record.payload_hash,
            "hash identity intact for {key}"
        );
        assert!(
            store.get(&key).await.expect("get").is_some(),
            "record present wherever payload is present ({key})"
        );
        present += 1;
        assert!(present < 1_000_000, "kill never landed");
    }
    assert!(present >= 1, "at least the first save survived");
    for j in present..present + 3 {
        let key = format!("{KILL_PREFIX}{j}");
        assert!(
            store.get(&key).await.expect("get").is_none(),
            "no record beyond the committed prefix ({key})"
        );
        assert!(
            store.queued(&key).await.expect("queued lookup").is_none(),
            "no payload beyond the committed prefix ({key})"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

fn local_params(slug: &str, profile: SourceProfile) -> LocalProjectParams {
    LocalProjectParams {
        slug: slug.to_string(),
        source_key: common::source(&format!("local-{slug}")),
        profile,
        ref_name: None,
        task_prefix: None,
        writer_id: "tester".to_string(),
    }
}

#[tokio::test]
async fn local_project_recovery_replays_prepared_bodies_and_completes_confirm() {
    // ServiceManaged: crash after prepare committed, before the file
    // write and the confirm. Recovery must restore the file verbatim
    // from the queued body and complete the exact confirmation.
    let base = temp_dir("local-project");
    let root = base.join("data").join("projects").join("demo");
    let params = local_params("demo", SourceProfile::ServiceManaged);
    let first_doc: Vec<u8>;
    {
        let project = LocalProject::create(&root, params.clone()).expect("create project");
        let created = project
            .create_task(NewTask {
                title: "Kept task".to_string(),
                ..NewTask::default()
            })
            .await
            .expect("create first task");
        assert_eq!(created.state, OperationState::Confirmed);
        first_doc = std::fs::read(root.join("tasks").join("task-1.md")).expect("first doc");

        // Simulate the crash window with the store primitives the
        // mutation itself uses: journal the second document (body and
        // destination in one transaction), then die before writing
        // its file or confirming.
        let doc2 = String::from_utf8(first_doc.clone())
            .expect("utf8")
            .replace("TASK-1", "TASK-2");
        let store = project.operation_store();
        let lease = store
            .current_writer(&params.source_key, common::REF)
            .await
            .expect("lease")
            .expect("lease exists");
        let head_tag = payload_hash(b"boards:1");
        let key = format!(
            "local:demo:task-2:{}:{}",
            payload_hash(doc2.as_bytes()),
            head_tag
        );
        store
            .prepare_and_enqueue_audit(
                PrepareOperation {
                    idempotency_key: key,
                    source_key: params.source_key.clone(),
                    ref_name: common::REF.to_string(),
                    payload: doc2.as_bytes().to_vec(),
                    profile: SourceProfile::ServiceManaged,
                    expected_old_ref_value: Some("boards:1".to_string()),
                    writer_id: "tester".to_string(),
                    generation: lease.generation,
                },
                None,
            )
            .await
            .expect("journal second document");
        assert!(
            !root.join("tasks").join("task-2.md").exists(),
            "crash window: file not written yet"
        );
    }

    let reopened = LocalProject::open(&root).expect("reopen after crash");
    let recovered = reopened.recover_pending().await.expect("recover pending");
    assert_eq!(recovered, vec!["TASK-2".to_string()]);
    let restored = std::fs::read(root.join("tasks").join("task-2.md")).expect("restored file");
    let expected_doc2: Vec<u8> = String::from_utf8(first_doc)
        .expect("utf8")
        .replace("TASK-1", "TASK-2")
        .into_bytes();
    assert_eq!(
        restored, expected_doc2,
        "body recovered verbatim from the queue"
    );
    assert_eq!(
        reopened.confirmed_head().await.expect("head").as_deref(),
        Some("boards:2"),
        "interrupted confirmation completed exactly once"
    );
    let snapshot = reopened
        .get_task("TASK-2")
        .expect("read recovered")
        .expect("recovered task exists");
    assert_eq!(snapshot.title, "Kept task");
    // Recovery is idempotent: nothing is left to replay or re-confirm.
    assert!(reopened
        .recover_pending()
        .await
        .expect("recover again")
        .is_empty());
    std::fs::remove_dir_all(&base).ok();
}

#[tokio::test]
async fn local_project_recovery_restores_file_but_never_invents_git_confirm() {
    // ExternalRemote: crash after prepare, before the file write.
    // Recovery restores the file; the operation stays Prepared until
    // the caller presents the observed Git point.
    let base = temp_dir("local-project-ext");
    let root = base.join("data").join("projects").join("demo");
    let project = LocalProject::create(&root, local_params("demo", SourceProfile::ExternalRemote))
        .expect("create project");
    let created = project
        .create_task(NewTask {
            title: "Remote task".to_string(),
            ..NewTask::default()
        })
        .await
        .expect("create task");
    assert_eq!(created.state, OperationState::Prepared);
    let file = root.join("tasks").join("task-1.md");
    let original = std::fs::read(&file).expect("task file");
    std::fs::remove_file(&file).expect("simulate crash before write");
    drop(project);

    let reopened = LocalProject::open(&root).expect("reopen");
    let recovered = reopened.recover_pending().await.expect("recover");
    assert_eq!(recovered, vec!["TASK-1".to_string()]);
    assert_eq!(std::fs::read(&file).expect("restored"), original);
    let record = reopened
        .operation(&created.idempotency_key)
        .await
        .expect("operation")
        .expect("operation exists");
    assert_eq!(
        record.state,
        OperationState::Prepared,
        "Boards never fabricates the external Git confirmation"
    );
    std::fs::remove_dir_all(&base).ok();
}

/// Remote whose every submission would land at a *different*
/// commit and ref value, and whose first response is lost after
/// the remote write landed: `submit` applies `c-loss-1`/`r-loss-1`
/// but answers `Unknown`. A blind re-emission under the same key
/// (or under a fresh identity) is therefore observable twice
/// over: the submit counter moves and the receipt changes.
struct LossyPort {
    authority: PushAuthority,
    submits: AtomicUsize,
    observes: AtomicUsize,
    applied: StdMutex<Option<(String, String)>>,
}

impl LossyPort {
    fn new(src: &str) -> Self {
        Self {
            authority: PushAuthority {
                source_key: src.to_string(),
                ref_name: common::REF.to_string(),
                profile: SourceProfile::ExternalRemote,
            },
            submits: AtomicUsize::new(0),
            observes: AtomicUsize::new(0),
            applied: StdMutex::new(None),
        }
    }

    fn submit_count(&self) -> usize {
        self.submits.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl PushPort for LossyPort {
    fn authority(&self) -> PushAuthority {
        self.authority.clone()
    }

    async fn submit(&self, _queued: &QueuedOperation) -> Result<SubmitOutcome, OpStoreError> {
        let n = self.submits.fetch_add(1, Ordering::SeqCst) + 1;
        let commit = format!("c-loss-{n}");
        let ref_value = format!("r-loss-{n}");
        *self.applied.lock().expect("applied lock") = Some((commit.clone(), ref_value.clone()));
        if n == 1 {
            return Ok(SubmitOutcome::Unknown {
                reason: "response lost after remote apply".to_string(),
            });
        }
        Ok(SubmitOutcome::Applied {
            confirmed_commit: commit,
            confirmed_ref_value: ref_value,
        })
    }

    async fn observe(&self, _queued: &QueuedOperation) -> Result<ObservedOutcome, OpStoreError> {
        self.observes.fetch_add(1, Ordering::SeqCst);
        Ok(match &*self.applied.lock().expect("applied lock") {
            Some((commit, ref_value)) => ObservedOutcome::Present {
                confirmed_commit: commit.clone(),
                confirmed_ref_value: ref_value.clone(),
            },
            None => ObservedOutcome::Absent,
        })
    }
}

/// HDB-189 characterization journey: pins the lost-response
/// parcours end to end through the public API before the durable
/// transition is separated from pending dispatch in `journal`.
/// The first push applies remotely but its response is lost, so
/// the operation stays pending and *observably* so (indeterminate
/// record, receipt, local queue and unresolved list, before and
/// after a durable reopen); retrying with the same idempotency
/// key consults the remote and reconciles instead of re-emitting,
/// so no second effect lands and every later retry returns the
/// same receipt. A mutant that blindly resubmits an indeterminate
/// operation already fails here on the submit counter and on the
/// changed receipt, and one that fabricates a confirmation for
/// the lost response fails on the pending assertions.
#[tokio::test]
async fn lost_response_leaves_pending_observable_and_same_key_retry_does_not_duplicate() {
    let dir = temp_dir("hdb189-lost");
    let db_path = dir.join("state").join("ops.db");
    let src = common::source(SRC_NAME);
    let key = "op-hdb189-lost";
    let payload: &[u8] = b"hdb189-lost-body";
    let port = LossyPort::new(&src);

    // First push: the remote applies the payload, but the
    // response is lost on the way back.
    {
        let store = SqliteOperationStore::open_local(&db_path).expect("open store");
        store
            .acquire_writer(&src, common::REF, "writer-a", None, 0)
            .await
            .expect("acquire");
        store
            .prepare_and_enqueue_audit(prepare_req(key, &src, payload, None), None)
            .await
            .expect("prepare");
        let first = push_queued(&store, &port, key, "writer-a", 1)
            .await
            .expect("first push returns a receipt");
        assert_eq!(
            first.state,
            OperationState::Indeterminate,
            "a lost response must not fabricate a confirmation: {first:?}"
        );
        assert_eq!(first.payload_hash, payload_hash(payload));
        assert_eq!(port.submit_count(), 1, "the payload was emitted once");

        // The pending operation stays observable, not just
        // remembered by the caller that lost the response.
        let record = store
            .get(key)
            .await
            .expect("get after lost response")
            .expect("operation exists");
        assert_eq!(record.state, OperationState::Indeterminate);
        let receipt = store
            .receipt(key)
            .await
            .expect("receipt after lost response");
        assert_eq!(receipt.state, OperationState::Indeterminate);
        assert_eq!(receipt.payload_hash, payload_hash(payload));
        let queue = store
            .pending_queue(&src, common::REF)
            .await
            .expect("pending queue after lost response");
        assert_eq!(queue.len(), 1, "the operation is still locally queued");
        assert_eq!(queue[0].record.idempotency_key, key);
        assert_eq!(queue[0].payload, payload.to_vec());
        let unresolved = store
            .unresolved(&src, common::REF)
            .await
            .expect("unresolved after lost response");
        assert_eq!(unresolved.len(), 1);
        assert_eq!(unresolved[0].idempotency_key, key);
        assert_eq!(unresolved[0].state, OperationState::Indeterminate);

        // Re-preparing the same key with the same payload replays
        // the pending record instead of minting a second operation.
        let replay = store
            .prepare_and_enqueue_audit(prepare_req(key, &src, payload, None), None)
            .await
            .expect("same-key replay");
        assert_eq!(replay, record, "same key replays the pending operation");
    }

    // Durable restart: the pending copy survives the reopen.
    let reopened = SqliteOperationStore::open_local(&db_path).expect("reopen store");
    let queued = reopened
        .queued(key)
        .await
        .expect("queued lookup after reopen")
        .expect("pending operation survives reopen");
    assert_eq!(queued.payload, payload.to_vec());
    assert_eq!(queued.record.state, OperationState::Indeterminate);

    // Retry with the same idempotency key: the remote is
    // consulted, the operation reconciles to the first (and
    // only) applied commit, and nothing is re-emitted.
    let retry = push_queued(&reopened, &port, key, "writer-a", 1)
        .await
        .expect("same-key retry");
    assert_eq!(
        receipt_fields(&retry),
        (
            OperationState::Confirmed,
            Some("c-loss-1".to_string()),
            Some("r-loss-1".to_string())
        ),
        "retry must resolve to the first applied effect, not a new one: {retry:?}"
    );
    assert_eq!(
        port.submit_count(),
        1,
        "same-key retry must not duplicate the effect"
    );
    assert!(
        port.observes.load(Ordering::SeqCst) >= 1,
        "the remote was consulted before any re-emission was considered"
    );

    // Losing the retry response as well changes nothing: the
    // persisted receipt is replayed verbatim.
    let again = push_queued(&reopened, &port, key, "writer-a", 1)
        .await
        .expect("second retry");
    assert_eq!(again, retry, "equivalent result after lost responses");
    assert_eq!(port.submit_count(), 1, "still exactly one emission");
    assert_eq!(
        reopened
            .confirmed_head(&src, common::REF)
            .await
            .expect("confirmed head")
            .as_deref(),
        Some("r-loss-1"),
        "the confirmed head is the first applied ref value"
    );
    assert!(
        reopened
            .pending_queue(&src, common::REF)
            .await
            .expect("pending queue at the end")
            .is_empty(),
        "nothing local awaits emission once the receipt persists"
    );

    // A semantic change under the same key still refuses: it
    // needs a new operation identity, never a reuse.
    let err = reopened
        .prepare_and_enqueue_audit(prepare_req(key, &src, b"other-body", None), None)
        .await
        .expect_err("different payload under the same key must fail");
    assert!(
        matches!(err, OpStoreError::PayloadMismatch { .. }),
        "unexpected: {err:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}
