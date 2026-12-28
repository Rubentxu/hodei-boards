//! Remote-page application (HDB-73, HDB-103, HDB-173): parsing
//! one socket page into a [`RecoverJob`], planning it against the
//! persisted cursor and persisting the result transactionally
//! through the ordinary sync staging, and processing one received
//! page end to end. Fresh events and their cursor advance commit
//! together; a failed page moves no cursor, so no caller may
//! count a recovery for it. Provider recovery and the admission
//! budget live in [`super::scheduling`].

use std::time::Instant;

use hodei_boards_core::{FetchPage, RemoteEvent, SourceRevision, SyncCursor, SyncCursorKey};
use hodei_boards_store::daemon::{plan_recovery, RecoveryAction};
use hodei_boards_store::{SqliteOperationStore, SyncStore};
use serde_json::{json, Value};

use super::super::{err_json, invalid, latency_ms, req_str, DaemonError, Shared};
use super::metrics;

/// One remote page received over the socket, ready to persist by cursor.
#[derive(Debug)]
pub(crate) struct RecoverJob {
    pub(crate) account: String,
    pub(crate) source_key: String,
    pub(crate) ref_name: String,
    pub(crate) revision: SourceRevision,
    pub(crate) complete: bool,
    pub(crate) events: Vec<RemoteEvent>,
}

pub(crate) fn parse_recover(request: &Value) -> Result<RecoverJob, DaemonError> {
    let account = req_str(request, "account")?.to_string();
    let source = req_str(request, "source")?;
    let hrn = hodei_hrn::Hrn::parse(source).map_err(|_| invalid("source"))?;
    let source_key = hrn.canonical();
    let ref_name = req_str(request, "ref")?.to_string();
    // Validate the cursor triple before queueing any work.
    SyncCursorKey::new(account.clone(), hrn, ref_name.clone()).map_err(|_| invalid("cursorKey"))?;
    let revision = if let Some(hex) = request.get("revision_hex").and_then(Value::as_str) {
        SourceRevision::git_sha(hex.to_string(), "HEAD").map_err(|_| invalid("revision"))?
    } else if let Some(seq) = request.get("revision_seq").and_then(Value::as_u64) {
        SourceRevision::git_sha(format!("{seq:064x}"), "HEAD").map_err(|_| invalid("revision"))?
    } else {
        return Err(invalid("revision"));
    };
    let complete = request
        .get("complete")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let raw_events = request
        .get("events")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("events"))?;
    let mut events = Vec::with_capacity(raw_events.len());
    for raw in raw_events {
        let sequence = raw
            .get("sequence")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("sequence"))?;
        let item = req_str(raw, "item")?.to_string();
        let tombstone = raw
            .get("tombstone")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let event = if tombstone {
            RemoteEvent::tombstone(sequence, item)
        } else {
            let content = req_str(raw, "content")?.to_string();
            RemoteEvent::upsert(sequence, item, content)
        };
        events.push(event.map_err(|_| invalid("event"))?);
    }
    Ok(RecoverJob {
        account,
        source_key,
        ref_name,
        revision,
        complete,
        events,
    })
}

fn cursor_key_for(job: &RecoverJob) -> Result<SyncCursorKey, DaemonError> {
    let hrn = hodei_hrn::Hrn::parse(&job.source_key).map_err(|_| invalid("source"))?;
    SyncCursorKey::new(job.account.clone(), hrn, job.ref_name.clone())
        .map_err(|_| invalid("cursorKey"))
}

/// Outcome of applying one fetched page through the recovery plan.
pub(crate) struct AppliedPage {
    pub(crate) decision: &'static str,
    pub(crate) inserted: usize,
    pub(crate) duplicates: usize,
    pub(crate) cursor_sequence: u64,
    pub(crate) needs_rebuild: bool,
    pub(crate) expected_next: Option<u64>,
    pub(crate) earliest_available: Option<u64>,
    pub(crate) prefix_persisted: usize,
}

/// Why applying a fetched page failed. An invalid page and a store
/// failure stay distinguishable for socket clients; both leave the
/// cursor unmoved, so no caller may count a recovery for either.
pub(crate) enum AppliedPageError {
    /// The page does not satisfy the recovery plan contract.
    InvalidPage(String),
    /// The sync store failed; its transaction rolled back.
    Backend(String),
}

/// Plans one fetched `page` against the persisted `cursor` and
/// persists the result through the ordinary sync staging (HDB-73):
/// fresh events and their cursor advance commit together, a gap
/// persists only its contiguous prefix with the rebuild flag, and
/// an up-to-date page records only the observation. Shared by the
/// socket push path and the periodic provider recovery (HDB-103).
pub(crate) async fn apply_fetched_page(
    store: &SqliteOperationStore,
    key: &SyncCursorKey,
    cursor: Option<&SyncCursor>,
    page: &FetchPage,
    now: i64,
) -> Result<AppliedPage, AppliedPageError> {
    let plan = plan_recovery(cursor, page)
        .map_err(|error| AppliedPageError::InvalidPage(error.to_string()))?;
    let revision = page.revision();
    let digest = page.content_digest();
    let complete = page.complete();
    match plan {
        RecoveryAction::Apply {
            events,
            duplicates_skipped,
        } => {
            let outcome = store
                .persist_fetch(key, &events, revision, digest, now, complete, false)
                .await
                .map_err(|error| AppliedPageError::Backend(error.to_string()))?;
            Ok(AppliedPage {
                decision: "apply",
                inserted: outcome.inserted,
                duplicates: duplicates_skipped + outcome.duplicates,
                cursor_sequence: outcome.cursor.sequence(),
                needs_rebuild: outcome.cursor.needs_rebuild(),
                expected_next: None,
                earliest_available: None,
                prefix_persisted: outcome.inserted,
            })
        }
        RecoveryAction::UpToDate {
            cursor_sequence,
            duplicates_skipped,
        } => {
            let persisted = store
                .record_observation(key, revision, digest, now, complete, false)
                .await
                .map_err(|error| AppliedPageError::Backend(error.to_string()))?;
            Ok(AppliedPage {
                decision: "up-to-date",
                inserted: 0,
                duplicates: duplicates_skipped,
                cursor_sequence,
                needs_rebuild: persisted.needs_rebuild(),
                expected_next: None,
                earliest_available: None,
                prefix_persisted: 0,
            })
        }
        RecoveryAction::Gap {
            expected_next,
            earliest_available,
            prefix,
            duplicates_skipped,
        } => {
            let prefix_count = prefix.len();
            let cursor_sequence = if prefix.is_empty() {
                store
                    .record_observation(key, revision, digest, now, complete, true)
                    .await
                    .map_err(|error| AppliedPageError::Backend(error.to_string()))?
                    .sequence()
            } else {
                store
                    .persist_fetch(key, &prefix, revision, digest, now, complete, true)
                    .await
                    .map_err(|error| AppliedPageError::Backend(error.to_string()))?
                    .cursor
                    .sequence()
            };
            Ok(AppliedPage {
                decision: "gap",
                inserted: prefix_count,
                duplicates: duplicates_skipped,
                cursor_sequence,
                needs_rebuild: true,
                expected_next: Some(expected_next),
                earliest_available: Some(earliest_available),
                prefix_persisted: prefix_count,
            })
        }
    }
}

/// Processes one received remote page through the ordinary sync
/// staging: cursor load, pure recovery plan, persist. Offline
/// projects are refused before any fetch counter moves.
pub(crate) async fn process_recover(shared: &Shared, job: &RecoverJob) -> Value {
    let started = Instant::now();
    if shared
        .config
        .is_offline(&job.account, &job.source_key, &job.ref_name)
    {
        metrics::record_offline_refusal(&shared.metrics);
        return err_json(
            "OFFLINE_PROJECT",
            format!("project {} is offline; no fetch opened", job.source_key),
        );
    }
    let delay = shared.config.delay_for(&job.source_key, &job.source_key);
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    let key = match cursor_key_for(job) {
        Ok(key) => key,
        Err(error) => return err_json("INVALID_INPUT", error),
    };
    if let Ok(mut keys) = shared.known_keys.lock() {
        keys.insert(key.clone());
    }
    let cursor = match shared.store.load_cursor(&key).await {
        Ok(cursor) => cursor,
        Err(error) => return err_json("BACKEND", error),
    };
    let earliest = job.events.first().map_or(0, RemoteEvent::sequence);
    let page = match FetchPage::new(
        job.revision.clone(),
        None,
        earliest,
        job.events.clone(),
        job.complete,
        shared.clock.now_unix(),
    ) {
        Ok(page) => page,
        Err(error) => return err_json("INVALID_INPUT", error),
    };
    // The fetch is counted only after its page persisted: a failed
    // page (invalid or backend) moves no counter and no cursor.
    match apply_fetched_page(
        &shared.store,
        &key,
        cursor.as_ref(),
        &page,
        shared.clock.now_unix(),
    )
    .await
    {
        Ok(applied) => {
            metrics::record_socket_applied(&shared.metrics, applied.decision);
            let mut response = json!({
                "ok": true, "op": "recover", "decision": applied.decision,
                "inserted": applied.inserted,
                "duplicates": applied.duplicates,
                "cursor_sequence": applied.cursor_sequence,
                "needs_rebuild": applied.needs_rebuild,
                "latency_ms": latency_ms(started),
            });
            if let Some(expected_next) = applied.expected_next {
                response["expected_next"] = json!(expected_next);
            }
            if let Some(earliest_available) = applied.earliest_available {
                response["earliest_available"] = json!(earliest_available);
            }
            if applied.decision == "gap" {
                response["prefix_persisted"] = json!(applied.prefix_persisted);
            }
            response
        }
        Err(AppliedPageError::InvalidPage(message)) => err_json("INVALID_INPUT", message),
        Err(AppliedPageError::Backend(message)) => err_json("BACKEND", message),
    }
}
