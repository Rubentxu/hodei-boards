//! Socket transport (HDB-84; isolated in HDB-121): the
//! per-project workers behind the private Unix socket, request
//! handling and per-connection ordering. Transport owns no
//! recovery or observation policy: recover jobs are delegated
//! to [`super::recovery::process_recover`] and watch notices
//! arrive through the same per-project worker channel. The
//! socket protocol is unchanged by this isolation.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hodei_boards_core::SyncCursorKey;
use hodei_boards_store::daemon::{
    missed_after, BurstCoalescer, MAX_DETAIL_LEN, MAX_PROJECT_KEY_LEN,
};
use serde_json::{json, Value};

use hodei_boards_store::SyncStore;

use super::recovery::{parse_recover, process_recover, RecoverJob};
use super::{err_json, events_json, latency_ms, req_str, DaemonError, Shared};

pub(crate) enum WorkerRequest {
    Notify {
        detail: String,
        reply: tokio::sync::oneshot::Sender<Value>,
    },
    Recover {
        job: RecoverJob,
        reply: tokio::sync::oneshot::Sender<Value>,
    },
}

/// Per-project worker: collects notices into one coalesced batch
/// (quiet-window debounce or batch cap), applies the configured
/// processing delay, records latency, then answers every waiter of
/// the burst with the same batch identity. Recover jobs for this
/// project stay ordered behind the current collection.
pub(super) async fn run_worker(
    project: String,
    mut receiver: tokio::sync::mpsc::Receiver<WorkerRequest>,
    shared: Arc<Shared>,
) {
    loop {
        let Some(first) = receiver.recv().await else {
            break;
        };
        match first {
            WorkerRequest::Recover { job, reply } => {
                let response = process_recover(&shared, &job).await;
                let _ = reply.send(response);
            }
            WorkerRequest::Notify { detail, reply } => {
                let started = Instant::now();
                let mut coalescer = BurstCoalescer::new(shared.config.debounce);
                let mut waiters = Vec::new();
                let mut closed = false;
                if let Err(error) = coalescer.push(&project, &detail, Instant::now()) {
                    let _ = reply.send(err_json("INVALID_INPUT", error));
                    continue;
                }
                waiters.push(reply);
                let mut deadline = Instant::now() + shared.config.debounce;
                loop {
                    if coalescer.pending_count(&project) >= 1024 {
                        break;
                    }
                    let now = Instant::now();
                    let remaining = if deadline > now {
                        deadline.duration_since(now)
                    } else {
                        Duration::ZERO
                    };
                    match tokio::time::timeout(remaining, receiver.recv()).await {
                        Ok(Some(WorkerRequest::Notify { detail, reply })) => {
                            match coalescer.push(&project, &detail, Instant::now()) {
                                Ok(()) => {
                                    waiters.push(reply);
                                    deadline = Instant::now() + shared.config.debounce;
                                }
                                Err(error) => {
                                    let _ = reply.send(err_json("INVALID_INPUT", error));
                                }
                            }
                        }
                        Ok(Some(WorkerRequest::Recover { job, reply })) => {
                            let response = process_recover(&shared, &job).await;
                            let _ = reply.send(response);
                        }
                        Ok(None) => {
                            closed = true;
                            break;
                        }
                        Err(_) => break,
                    }
                }
                if let Some(batch) = coalescer.drain_all().pop() {
                    // The configured delay happens before any store
                    // access, so this project's slowness holds only
                    // its own queue.
                    let delay = shared.config.delay_for(&project, &project);
                    if !delay.is_zero() {
                        tokio::time::sleep(delay).await;
                    }
                    let latency = started.elapsed();
                    if let Ok(mut metrics) = shared.metrics.lock() {
                        metrics.record_batch(batch.count(), latency);
                    }
                    shared
                        .pending_notifies
                        .fetch_sub(batch.count(), Ordering::SeqCst);
                    let batch_id = shared.batch_counter.fetch_add(1, Ordering::SeqCst) + 1;
                    let response = json!({
                        "ok": true, "op": "notify", "project": project,
                        "batch_id": batch_id, "batch_size": batch.count(),
                        "latency_ms": latency_ms(started),
                    });
                    for waiter in waiters {
                        let _ = waiter.send(response.clone());
                    }
                }
                if closed {
                    break;
                }
            }
        }
    }
}

fn daemon_err_json(error: &DaemonError) -> Value {
    match error {
        DaemonError::InvalidInput(field) => err_json("INVALID_INPUT", format!("invalid {field}")),
        DaemonError::Remote { code, message } => err_json(code, message.clone()),
        DaemonError::NotRunning => err_json("NOT_RUNNING", error.to_string()),
        DaemonError::Backend(message) => err_json("BACKEND", message.clone()),
    }
}

async fn handle_request(shared: &Arc<Shared>, request: &Value) -> (Value, bool) {
    let op = request.get("op").and_then(Value::as_str).unwrap_or("");
    match op {
        "ping" => (shared.status_json("ping"), false),
        "status" => (shared.status_json("status"), false),
        "shutdown" => {
            let _ = shared.shutdown.send(true);
            (
                json!({ "ok": true, "op": "shutdown", "stopping": true }),
                true,
            )
        }
        "notify" => {
            let project = match req_str(&request, "project") {
                Ok(value) => value.to_string(),
                Err(error) => return (daemon_err_json(&error), false),
            };
            if project.len() > MAX_PROJECT_KEY_LEN || project.chars().any(char::is_control) {
                return (err_json("INVALID_INPUT", "invalid project"), false);
            }
            let detail = request
                .get("detail")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if detail.len() > MAX_DETAIL_LEN || detail.chars().any(char::is_control) {
                return (err_json("INVALID_INPUT", "invalid detail"), false);
            }
            if let Ok(mut metrics) = shared.metrics.lock() {
                metrics.record_notify();
            }
            shared.pending_notifies.fetch_add(1, Ordering::SeqCst);
            let sender = shared.worker_for(&project).await;
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            if sender
                .send(WorkerRequest::Notify {
                    detail,
                    reply: reply_tx,
                })
                .await
                .is_err()
            {
                shared.pending_notifies.fetch_sub(1, Ordering::SeqCst);
                return (err_json("BACKEND", "project worker stopped"), false);
            }
            match tokio::time::timeout(Duration::from_secs(15), reply_rx).await {
                Ok(Ok(response)) => (response, false),
                _ => {
                    shared.pending_notifies.fetch_sub(1, Ordering::SeqCst);
                    (err_json("BACKEND", "project worker did not answer"), false)
                }
            }
        }
        "recover" => {
            let job = match parse_recover(&request) {
                Ok(job) => job,
                Err(error) => return (daemon_err_json(&error), false),
            };
            let project = job.source_key.clone();
            let sender = shared.worker_for(&project).await;
            let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
            if sender
                .send(WorkerRequest::Recover {
                    job,
                    reply: reply_tx,
                })
                .await
                .is_err()
            {
                return (err_json("BACKEND", "project worker stopped"), false);
            }
            match tokio::time::timeout(Duration::from_secs(15), reply_rx).await {
                Ok(Ok(response)) => (response, false),
                _ => (err_json("BACKEND", "project worker did not answer"), false),
            }
        }
        "resume" => {
            let account = match req_str(&request, "account") {
                Ok(value) => value.to_string(),
                Err(error) => return (daemon_err_json(&error), false),
            };
            let source = match req_str(&request, "source") {
                Ok(value) => value.to_string(),
                Err(error) => return (daemon_err_json(&error), false),
            };
            let ref_name = match req_str(&request, "ref") {
                Ok(value) => value.to_string(),
                Err(error) => return (daemon_err_json(&error), false),
            };
            let after = request.get("after").and_then(Value::as_u64).unwrap_or(0);
            let hrn = match hodei_hrn::Hrn::parse(&source) {
                Ok(hrn) => hrn,
                Err(_) => return (err_json("INVALID_INPUT", "invalid source"), false),
            };
            let key = match SyncCursorKey::new(account, hrn, ref_name) {
                Ok(key) => key,
                Err(_) => return (err_json("INVALID_INPUT", "invalid cursorKey"), false),
            };
            if let Ok(mut keys) = shared.known_keys.lock() {
                keys.insert(key.clone());
            }
            let cursor = match shared.store.load_cursor(&key).await {
                Ok(cursor) => cursor,
                Err(error) => return (err_json("BACKEND", error), false),
            };
            let staged = match shared.store.staged_events(&key).await {
                Ok(events) => events,
                Err(error) => return (err_json("BACKEND", error), false),
            };
            let missed = missed_after(&staged, after);
            (
                json!({
                    "ok": true, "op": "resume",
                    "cursor_sequence": cursor.as_ref().map(|c| c.sequence()),
                    "needs_rebuild": cursor.as_ref().is_some_and(|c| c.needs_rebuild()),
                    "after": after,
                    "missed_count": missed.len(),
                    "missed": events_json(&missed),
                }),
                false,
            )
        }
        "wake" => {
            // The wake cycle reads the project corpus and feed
            // state from disk; keep that blocking work off the
            // async workers (HDB-369).
            let request = request.clone();
            let response =
                tokio::task::spawn_blocking(move || super::wake::wake_response(&request))
                    .await
                    .unwrap_or_else(|_| err_json("BACKEND", "wake task failed"));
            (response, false)
        }
        _ => (err_json("UNKNOWN_OP", format!("unknown op {op}")), false),
    }
}

#[cfg(unix)]
pub(super) async fn handle_connection(stream: tokio::net::UnixStream, shared: Arc<Shared>) {
    use std::collections::BTreeMap;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let (reader, mut writer) = stream.into_split();
    let mut lines = tokio::io::BufReader::new(reader).lines();
    // Responses are written through one ordering task. Notify
    // requests are dispatched concurrently so a pipelined burst on
    // this connection reaches the project worker together and is
    // coalesced into one batch; every other op keeps sequential
    // per-connection order. The writer emits strictly by sequence.
    let (resp_tx, mut resp_rx) = tokio::sync::mpsc::channel::<(u64, Value)>(64);
    let writer_task = tokio::spawn(async move {
        let mut next: u64 = 0;
        let mut buffer: BTreeMap<u64, Value> = BTreeMap::new();
        while let Some((seq, value)) = resp_rx.recv().await {
            buffer.insert(seq, value);
            while let Some(ready) = buffer.remove(&next) {
                let mut payload = ready.to_string();
                payload.push('\n');
                if writer.write_all(payload.as_bytes()).await.is_err() {
                    return;
                }
                let _ = writer.flush().await;
                next += 1;
            }
        }
    });
    let mut seq: u64 = 0;
    let mut stop = false;
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        shared.record_request();
        let request: Value = match serde_json::from_str(line.trim()) {
            Ok(value @ Value::Object(_)) => value,
            _ => {
                let _ = resp_tx
                    .send((
                        seq,
                        err_json("INVALID_INPUT", "request must be a JSON object"),
                    ))
                    .await;
                seq += 1;
                continue;
            }
        };
        let current = seq;
        seq += 1;
        let op = request
            .get("op")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if op == "notify" {
            let task_shared = Arc::clone(&shared);
            let task_tx = resp_tx.clone();
            tokio::spawn(async move {
                let (response, _) = handle_request(&task_shared, &request).await;
                let _ = task_tx.send((current, response)).await;
            });
        } else {
            let (response, request_stop) = handle_request(&shared, &request).await;
            if resp_tx.send((current, response)).await.is_err() {
                break;
            }
            if request_stop || op == "shutdown" {
                stop = true;
                break;
            }
        }
    }
    let _ = stop;
    drop(resp_tx);
    let _ = writer_task.await;
}
