//! Native Boards HTTP sync adapter: fetch and publish over the
//! team sync profile.
//!
//! The adapter speaks to the sync routes of a Boards team server
//! (`GET /sources/{account}/{source}/sync-page` and
//! `POST /sources/{account}/{source}/sync-push`) through the
//! existing remote client, so authentication, protocol
//! negotiation and TLS behaviour are exactly the team profile's.
//! Git is not involved in this transport, storage or permission
//! path at any point: pages are sequenced journal events and the
//! remote confirms publications under its own operation journal.
//!
//! Guarantees at this edge:
//!
//! - Fetch downloads one page and integrates nothing; the sync
//!   service stages it and advances the cursor only inside the
//!   transaction that persists the events.
//! - Publish presents one idempotent batch. The confirmed commit
//!   is derived here from the canonical batch body, so retrying
//!   the identical batch after a lost response presents the
//!   identical confirmation and recovers the original receipt.
//! - A response whose echoed identity (ref, after-sequence,
//!   idempotency key, writer, commit) does not match the request,
//!   or whose body does not parse into the page/receipt contract,
//!   is a typed provider failure: local staging, cursor and work
//!   stay untouched and the same operation can be retried.

use async_trait::async_trait;
use hodei_boards_core::{sha256_hex, BacklogSource, FetchPage, ProviderFailure, RemoteEvent};
use serde_json::{json, Value};

use super::wire::parse_revision_json;
use super::{FetchSourceAdapter, PublishBatch, PublishSourceAdapter, RemoteReceipt};
use crate::interfaces::remote_cli::{RemoteClient, RemoteError};

/// Page size requested from the remote in one fetch. Pages are
/// keyset reads on the remote, so this bound keeps one response
/// finite; the sync service loops by cursor, not by page count.
const SYNC_PAGE_LIMIT: usize = 500;

/// Fetch and publish adapter over one remote-client profile.
///
/// The profile names the account/source space; the adapter acts
/// for the `BacklogSource` the sync service resolved, whose HRN
/// must name that same space (a mismatch is refused before any
/// network use rather than silently publishing elsewhere).
pub struct HttpSyncAdapter {
    client: RemoteClient,
}

impl HttpSyncAdapter {
    /// Builds the adapter over an authenticated remote client.
    #[must_use]
    pub fn new(client: RemoteClient) -> Self {
        Self { client }
    }
}

fn provider_failure(error: &RemoteError) -> ProviderFailure {
    match error {
        RemoteError::Unauthenticated(_) | RemoteError::Forbidden(_) => {
            ProviderFailure::PermissionDenied
        }
        // The retained window moved past the caller's cursor: the
        // remote answered, so this is never flattened to
        // `Unavailable`. The sync service marks the cursor for
        // rebuild without advancing it.
        RemoteError::JournalCursorExpired { earliest_available } => {
            ProviderFailure::CursorExpired {
                earliest_available: *earliest_available,
            }
        }
        // Every other refusal (unreachable, TLS, protocol,
        // conflict, malformed answer) is retryable as-is: the
        // caller retries the identical operation and the remote's
        // idempotency decides the outcome. A payload conflict is
        // a caller bug — the same key must never carry a second
        // body — and surfaces here as unavailable, never as a
        // silent success.
        _ => ProviderFailure::Unavailable,
    }
}

fn corrupt<T>() -> Result<T, ProviderFailure> {
    Err(ProviderFailure::Unavailable)
}

fn parse_page(
    value: &Value,
    ref_name: &str,
    after_sequence: u64,
) -> Result<FetchPage, ProviderFailure> {
    if value.get("refName").and_then(Value::as_str) != Some(ref_name)
        || value.get("afterSequence").and_then(Value::as_u64) != Some(after_sequence)
    {
        return corrupt();
    }
    let earliest_available = value
        .get("earliestAvailable")
        .and_then(Value::as_u64)
        .ok_or(ProviderFailure::Unavailable)?;
    let complete = value
        .get("complete")
        .and_then(Value::as_bool)
        .ok_or(ProviderFailure::Unavailable)?;
    let observed_at_unix = value
        .get("observedAtUnix")
        .and_then(Value::as_i64)
        .ok_or(ProviderFailure::Unavailable)?;
    let revision = parse_revision_json(value.get("revision").ok_or(ProviderFailure::Unavailable)?)
        .map_err(|_| ProviderFailure::Unavailable)?;
    let mut events = Vec::new();
    for entry in value
        .get("events")
        .and_then(Value::as_array)
        .ok_or(ProviderFailure::Unavailable)?
    {
        let sequence = entry
            .get("sequence")
            .and_then(Value::as_u64)
            .ok_or(ProviderFailure::Unavailable)?;
        let item_id = entry
            .get("itemId")
            .and_then(Value::as_str)
            .ok_or(ProviderFailure::Unavailable)?;
        let event = match entry.get("kind").and_then(Value::as_str) {
            Some("upsert") => {
                let content = entry
                    .get("content")
                    .and_then(Value::as_str)
                    .ok_or(ProviderFailure::Unavailable)?;
                RemoteEvent::upsert(sequence, item_id, content)
            }
            Some("tombstone") => RemoteEvent::tombstone(sequence, item_id),
            _ => return corrupt(),
        }
        .map_err(|_| ProviderFailure::Unavailable)?;
        events.push(event);
    }
    FetchPage::new(
        revision,
        None,
        earliest_available,
        events,
        complete,
        observed_at_unix,
    )
    .map_err(|_| ProviderFailure::Unavailable)
}

/// Canonical JSON body of one batch's events. Deterministic key
/// order (serde_json maps) makes the derived confirmed commit a
/// pure function of the batch: the same batch rebuilt for a
/// retry derives the same commit.
fn events_json(batch: &PublishBatch) -> Value {
    json!(batch
        .events
        .iter()
        .map(|event| match &event.content {
            Some(content) => json!({
                "itemId": event.item_id,
                "kind": "upsert",
                "content": content,
            }),
            None => json!({
                "itemId": event.item_id,
                "kind": "tombstone",
            }),
        })
        .collect::<Vec<_>>())
}

fn confirmed_commit(batch: &PublishBatch) -> String {
    sha256_hex(events_json(batch).to_string().as_bytes())
}

fn parse_receipt(
    value: &Value,
    batch: &PublishBatch,
    ref_name: &str,
    expected_commit: &str,
) -> Result<RemoteReceipt, ProviderFailure> {
    let string_field = |name: &str| {
        value
            .get(name)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or(ProviderFailure::Unavailable)
    };
    let receipt = RemoteReceipt {
        idempotency_key: string_field("idempotencyKey")?,
        writer_id: string_field("writerId")?,
        generation: value
            .get("generation")
            .and_then(Value::as_i64)
            .ok_or(ProviderFailure::Unavailable)?,
        confirmed_commit: string_field("confirmedCommit")?,
        confirmed_ref_value: string_field("confirmedRefValue")?,
        sequences: value
            .get("sequences")
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_u64).collect::<Vec<_>>())
            .ok_or(ProviderFailure::Unavailable)?,
    };
    if receipt.idempotency_key != batch.idempotency_key
        || receipt.writer_id != batch.writer_id
        || receipt.confirmed_commit != expected_commit
        || receipt.confirmed_ref_value != ref_name
        || value.get("state").and_then(Value::as_str) != Some("confirmed")
        || value
            .get("sequences")
            .and_then(Value::as_array)
            .is_some_and(|items| items.iter().any(|item| !item.is_number()))
    {
        return corrupt();
    }
    Ok(receipt)
}

#[async_trait]
impl FetchSourceAdapter for HttpSyncAdapter {
    async fn fetch_events(
        &self,
        source: &BacklogSource,
        ref_name: &str,
        after_sequence: u64,
    ) -> Result<FetchPage, ProviderFailure> {
        if source.hrn().account() != self.client.profile().account
            || source.hrn().resource_path() != self.client.profile().source
        {
            return Err(ProviderFailure::Unavailable);
        }
        let page = self
            .client
            .fetch_sync_page(ref_name, after_sequence, SYNC_PAGE_LIMIT)
            .await
            .map_err(|error| provider_failure(&error))?;
        parse_page(&page, ref_name, after_sequence)
    }
}

#[async_trait]
impl PublishSourceAdapter for HttpSyncAdapter {
    async fn publish_events(
        &self,
        source: &BacklogSource,
        ref_name: &str,
        batch: &PublishBatch,
    ) -> Result<RemoteReceipt, ProviderFailure> {
        if source.hrn().account() != self.client.profile().account
            || source.hrn().resource_path() != self.client.profile().source
        {
            return Err(ProviderFailure::Unavailable);
        }
        let commit = confirmed_commit(batch);
        let payload = json!({
            "refName": ref_name,
            "idempotencyKey": batch.idempotency_key,
            "writerId": batch.writer_id,
            "confirmedCommit": commit,
            "events": events_json(batch),
        });
        let receipt = self
            .client
            .publish_sync_batch(&payload)
            .await
            .map_err(|error| provider_failure(&error))?;
        parse_receipt(&receipt, batch, ref_name, &commit)
    }
}
