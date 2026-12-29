//! Audit trail for registry and scope-selection use cases, plus the
//! explicit adapter from the durable audit outbox to this sink.
//!
//! Every use case records actor (verified principal subject), tenant
//! (verified account), referenced source (when known) and outcome. The
//! actor and tenant always come from `VerifiedContext`, never from
//! client-supplied values.
//!
//! Outbox adaptation (declared): the store-side outbox is asynchronous
//! and durable — an enqueued event is only *pending*. Delivery happens
//! here, draining is synchronous through [`AuditSink::record`], and an
//! event counts as delivered only after `record` returns and the drain
//! marks it delivered in the outbox. A crash between the two steps
//! redelivers the event; sinks must deduplicate by `event_id`, which
//! [`InMemoryAuditSink`] does. Actor HRNs are copied verbatim: no
//! 256-byte limit applies to identity (the 256-byte limits elsewhere in
//! the product govern display names), so a canonical HRN longer than
//! 256 bytes reaches the sink intact.

use std::fmt;
use std::sync::Mutex;

use hodei_authz::VerifiedContext;
use hodei_boards_core::SourceId;
use hodei_boards_store::{
    ActorProvenance, AuditOutboxEvent, OpStoreError, OperationStore, PENDING_AUDIT_PAGE_SIZE,
};

/// One audited registry or scope-selection event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRecord {
    /// Use-case action (for example `select_project`).
    pub action: String,
    /// Verified principal subject (normally its HRN), copied verbatim.
    /// For externally authored changes this holds the *declared*
    /// author; `actor_kind` then says so explicitly.
    pub actor: String,
    /// Attribution kind: `verified` or `external-declared`.
    pub actor_kind: &'static str,
    /// Verified account of the principal. For external provenance it
    /// is the account segment of the source HRN, when known.
    pub tenant: String,
    /// Referenced source, when the action identifies one.
    pub source: Option<SourceId>,
    /// Outcome summary (`allowed`, `not_found`, `conflict`, `error`, …).
    pub outcome: String,
    /// Outbox deduplication identity, when drained from the outbox.
    pub event_id: Option<String>,
    /// Operation identity this event belongs to, when known.
    pub operation_key: Option<String>,
    /// Confirmed commit the event points at, when confirmed.
    pub confirmed_commit: Option<String>,
    /// Confirmed ref value, when confirmed.
    pub confirmed_ref: Option<String>,
    /// Effective policy bundle revision that decided the action,
    /// when the hosted gate stamped it (HDB-33 / HST-05).
    pub policy_revision: Option<String>,
}

impl AuditRecord {
    /// Builds a record from the verified context.
    #[must_use]
    pub fn new(
        action: impl Into<String>,
        context: &VerifiedContext,
        source: Option<SourceId>,
        outcome: impl Into<String>,
    ) -> Self {
        Self {
            action: action.into(),
            actor: context.principal().subject().as_str().to_string(),
            actor_kind: "verified",
            tenant: context.account().as_str().to_string(),
            source,
            outcome: outcome.into(),
            event_id: None,
            operation_key: None,
            confirmed_commit: None,
            confirmed_ref: None,
            policy_revision: None,
        }
    }

    /// Builds a record from one durable outbox event, preserving the
    /// attributed identity (including HRNs over 256 bytes) verbatim.
    #[must_use]
    pub fn from_outbox_event(event: &AuditOutboxEvent) -> Self {
        let (actor_kind, tenant) = match &event.provenance {
            ActorProvenance::Verified { account, .. } => ("verified", account.clone()),
            ActorProvenance::ExternalDeclared { .. } => {
                let tenant = event
                    .source_key
                    .as_deref()
                    .and_then(|source| hodei_hrn::Hrn::parse(source).ok())
                    .map_or_else(String::new, |hrn| hrn.account().to_string());
                ("external-declared", tenant)
            }
        };
        Self {
            action: event.action.clone(),
            actor: event.provenance.identity().to_string(),
            actor_kind,
            tenant,
            source: event
                .source_key
                .as_deref()
                .and_then(|source| hodei_hrn::Hrn::parse(source).ok())
                .and_then(|hrn| SourceId::new(hrn.resource_path()).ok()),
            outcome: event.outcome.clone(),
            event_id: Some(event.event_id.clone()),
            operation_key: event.operation_key.clone(),
            confirmed_commit: event.confirmed_commit.clone(),
            confirmed_ref: event.confirmed_ref_value.clone(),
            policy_revision: None,
        }
    }
}

/// Sanitizes one audit token (action or outcome) to a fixed safe
/// vocabulary shape. Anything outside `[a-z0-9_.:-]` collapses to
/// `fallback`, so payload text, credentials or record content can
/// never be smuggled into an audit field through these tokens.
#[must_use]
pub fn sanitize_audit_token(token: &str, fallback: &str) -> String {
    let cleaned: String = token
        .chars()
        .filter(|ch| {
            ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '_' | '.' | ':' | '-')
        })
        .collect();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned.chars().take(64).collect()
    }
}

/// Builds a hosted-profile denial record (HDB-33 / HST-05). The
/// actor and tenant come only from the verified context (or the
/// fixed `unauthenticated` identity); action and outcome are
/// sanitized tokens, and no credential, payload or record content
/// is ever copied into the record.
#[must_use]
pub fn denial_record(
    action: &str,
    context: Option<&VerifiedContext>,
    tenant_fallback: &str,
    source: Option<SourceId>,
    outcome: &str,
    policy_revision: Option<String>,
) -> AuditRecord {
    let (actor, tenant) = match context {
        Some(context) => (
            context.principal().subject().as_str().to_string(),
            context.account().as_str().to_string(),
        ),
        None => ("unauthenticated".to_string(), tenant_fallback.to_string()),
    };
    AuditRecord {
        action: sanitize_audit_token(action, "hosted.request"),
        actor,
        actor_kind: if context.is_some() {
            "verified"
        } else {
            "unauthenticated"
        },
        tenant,
        source,
        outcome: sanitize_audit_token(outcome, "denied"),
        event_id: None,
        operation_key: None,
        confirmed_commit: None,
        confirmed_ref: None,
        policy_revision,
    }
}

/// Builds verified provenance from a verified context (never from
/// client-supplied actor values).
#[must_use]
pub fn verified_provenance(context: &VerifiedContext) -> ActorProvenance {
    ActorProvenance::Verified {
        actor_hrn: context.principal().subject().as_str().to_string(),
        account: context.account().as_str().to_string(),
    }
}

/// Where audit records are delivered.
pub trait AuditSink: Send + Sync {
    /// Records one event. Returning normally is this sink contract's
    /// delivery confirmation used by the outbox drain.
    fn record(&self, record: AuditRecord);
}

/// Failure of an outbox drain at the store boundary.
#[derive(Debug)]
pub enum DrainError {
    /// The operation store failed.
    Store(OpStoreError),
}

impl fmt::Display for DrainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(error) => write!(f, "audit outbox drain failed: {error}"),
        }
    }
}

impl std::error::Error for DrainError {}

impl From<OpStoreError> for DrainError {
    fn from(error: OpStoreError) -> Self {
        Self::Store(error)
    }
}

/// Drains pending outbox events into `sink` in enqueue order.
///
/// Each event is recorded synchronously and only then marked
/// delivered with its own `event_id` as the delivery reference. If
/// the process stops between `record` and the mark, the event stays
/// pending and is redelivered; sinks deduplicate by `event_id`.
/// Returns the number of events delivered by this drain.
///
/// Batched (HDB-307): pending rows are fetched one page at a
/// time ([`PENDING_AUDIT_PAGE_SIZE`]) and each page is marked
/// delivered before the next fetch, so a large backlog is never
/// materialized in memory all at once.
pub async fn drain_audit_outbox(
    store: &dyn OperationStore,
    sink: &dyn AuditSink,
) -> Result<usize, DrainError> {
    drain_audit_outbox_batched(store, sink, PENDING_AUDIT_PAGE_SIZE).await
}

/// [`drain_audit_outbox`] with an explicit page bound (HDB-307).
/// A zero batch is clamped to one row per fetch.
pub async fn drain_audit_outbox_batched(
    store: &dyn OperationStore,
    sink: &dyn AuditSink,
    batch: usize,
) -> Result<usize, DrainError> {
    let batch = batch.max(1);
    let mut delivered = 0;
    loop {
        let page = store.pending_audit_page(batch, 0).await?;
        let page_len = page.len();
        for record in &page {
            sink.record(AuditRecord::from_outbox_event(&record.event));
            store
                .mark_audit_delivered(&record.event.event_id, &record.event.event_id)
                .await?;
            delivered += 1;
        }
        if page_len < batch {
            break;
        }
    }
    Ok(delivered)
}

/// Default retained-record bound of [`InMemoryAuditSink`]
/// (HDB-307). No production composition retains audit records in
/// memory (the team composition writes JSON lines), so this sink
/// is bounded for tests and single-process use: overflow evicts
/// the oldest records and counts them in
/// [`InMemoryAuditSink::dropped`].
pub const IN_MEMORY_AUDIT_MAX_RECORDS: usize = 10_000;

/// In-memory audit sink used by tests and single-process composition.
///
/// Deduplicates by `event_id` when present, which is the contract a
/// redelivered outbox event relies on after a crash between sink
/// acceptance and outbox marking.
///
/// Bounded (HDB-307): at most `capacity` records are retained;
/// overflow drops the oldest (counted, never silent).
#[derive(Debug)]
pub struct InMemoryAuditSink {
    records: Mutex<Vec<AuditRecord>>,
    capacity: usize,
    dropped: std::sync::atomic::AtomicUsize,
}

impl Default for InMemoryAuditSink {
    fn default() -> Self {
        Self::with_capacity(IN_MEMORY_AUDIT_MAX_RECORDS)
    }
}

impl InMemoryAuditSink {
    /// Creates an empty audit sink with the default bound.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty audit sink retaining at most `capacity`
    /// records (HDB-307; clamped to at least one).
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            records: Mutex::new(Vec::new()),
            capacity: capacity.max(1),
            dropped: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Retained-record bound currently enforced.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Records evicted by the bound so far (HDB-307).
    #[must_use]
    pub fn dropped(&self) -> usize {
        self.dropped.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Returns a snapshot of the recorded events.
    #[must_use]
    pub fn records(&self) -> Vec<AuditRecord> {
        self.records
            .lock()
            .map_or_else(|_| Vec::new(), |records| records.clone())
    }
}

impl AuditSink for InMemoryAuditSink {
    fn record(&self, record: AuditRecord) {
        if let Ok(mut records) = self.records.lock() {
            if let Some(event_id) = &record.event_id {
                if records
                    .iter()
                    .any(|existing| existing.event_id.as_ref() == Some(event_id))
                {
                    return;
                }
            }
            records.push(record);
            if records.len() > self.capacity {
                let excess = records.len() - self.capacity;
                records.drain(..excess);
                self.dropped
                    .fetch_add(excess, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hodei_authz::{
        verify_principal, AccountId, AuthenticationError, Credentials, PrincipalAuthenticator,
        PrincipalClaims, PrincipalId,
    };
    use hodei_boards_store::{OperationStore, SqliteOperationStore};
    use std::sync::OnceLock;

    fn long_actor() -> String {
        format!("hrn:hodei:iam:global:acme:User/{}", "u".repeat(280))
    }

    struct LongActorAuthenticator;

    #[async_trait::async_trait]
    impl PrincipalAuthenticator for LongActorAuthenticator {
        async fn authenticate(
            &self,
            _credentials: &Credentials,
        ) -> Result<PrincipalClaims, AuthenticationError> {
            Ok(PrincipalClaims::new(
                PrincipalId::new(long_actor()).expect("subject"),
                AccountId::new("acme").expect("account"),
            ))
        }
    }

    fn long_context() -> VerifiedContext {
        static CONTEXT: OnceLock<VerifiedContext> = OnceLock::new();
        CONTEXT
            .get_or_init(|| {
                // Build on a fresh thread (HDB-307): initializing
                // here with block_on panics when the first caller
                // is itself a tokio test thread, making the drain
                // tests scheduling-dependent.
                std::thread::spawn(|| {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("runtime");
                    let principal = runtime
                        .block_on(verify_principal(
                            &LongActorAuthenticator,
                            &Credentials::bearer("token"),
                        ))
                        .expect("verified principal");
                    VerifiedContext::from_principal(principal)
                })
                .join()
                .expect("context thread")
            })
            .clone()
    }

    fn store_event(event_id: &str) -> AuditOutboxEvent {
        AuditOutboxEvent {
            event_id: event_id.to_string(),
            operation_key: Some("op-42".to_string()),
            action: "task.create".to_string(),
            provenance: verified_provenance(&long_context()),
            source_key: Some(
                "hrn:hodei:boards:global:acme:BacklogSource/home-repo-hdb".to_string(),
            ),
            outcome: "confirmed".to_string(),
            confirmed_commit: Some("c42".to_string()),
            confirmed_ref_value: Some("r42".to_string()),
        }
    }

    #[test]
    fn verified_record_keeps_long_actor_hrn_verbatim() {
        let record = AuditRecord::new("task.create", &long_context(), None, "allowed");
        assert!(
            record.actor.len() > 256,
            "actor HRN is {} bytes",
            record.actor.len()
        );
        assert_eq!(record.actor, long_actor());
        assert_eq!(record.actor_kind, "verified");
        assert_eq!(record.tenant, "acme");
    }

    #[tokio::test]
    async fn drain_delivers_pending_once_with_operation_link() {
        let store = SqliteOperationStore::in_memory().expect("store");
        let sink = InMemoryAuditSink::new();
        store
            .enqueue_audit(store_event("ev-1"))
            .await
            .expect("enqueue");

        // Queued is pending only: nothing reached the sink yet.
        assert_eq!(store.pending_audit().await.expect("pending").len(), 1);
        assert!(sink.records().is_empty());

        let delivered = drain_audit_outbox(&store, &sink).await.expect("drain");
        assert_eq!(delivered, 1);
        assert!(store.pending_audit().await.expect("pending").is_empty());

        let records = sink.records();
        assert_eq!(records.len(), 1);
        assert_eq!(
            records[0].actor,
            long_actor(),
            "HRN intact through the outbox"
        );
        assert!(records[0].actor.len() > 256);
        assert_eq!(records[0].event_id.as_deref(), Some("ev-1"));
        assert_eq!(records[0].operation_key.as_deref(), Some("op-42"));
        assert_eq!(records[0].confirmed_commit.as_deref(), Some("c42"));
        assert_eq!(records[0].confirmed_ref.as_deref(), Some("r42"));
        assert_eq!(
            records[0].source.as_ref().map(|s| s.to_string()).as_deref(),
            Some("home-repo-hdb")
        );
        assert_eq!(records[0].actor_kind, "verified");

        // A second drain has nothing pending and records nothing new.
        assert_eq!(
            drain_audit_outbox(&store, &sink)
                .await
                .expect("drain again"),
            0
        );
        assert_eq!(sink.records().len(), 1);
    }

    #[tokio::test]
    async fn crash_between_record_and_mark_redelivers_without_duplicate() {
        let store = SqliteOperationStore::in_memory().expect("store");
        let sink = InMemoryAuditSink::new();
        let event = store_event("ev-crash");
        store.enqueue_audit(event.clone()).await.expect("enqueue");

        // Simulate the crash window: the sink accepted the event but
        // the outbox was never marked, so the drain redelivers it.
        sink.record(AuditRecord::from_outbox_event(&event));
        assert_eq!(store.pending_audit().await.expect("pending").len(), 1);

        let delivered = drain_audit_outbox(&store, &sink).await.expect("drain");
        assert_eq!(delivered, 1);
        assert_eq!(
            sink.records().len(),
            1,
            "redelivery deduplicated by event_id"
        );
        assert!(store.pending_audit().await.expect("pending").is_empty());
    }

    #[tokio::test]
    async fn external_provenance_stays_declared_not_verified() {
        let store = SqliteOperationStore::in_memory().expect("store");
        let sink = InMemoryAuditSink::new();
        let event = AuditOutboxEvent {
            event_id: "ev-ext".to_string(),
            operation_key: None,
            action: "task.import".to_string(),
            provenance: ActorProvenance::ExternalDeclared {
                declared_author: "External Dev <dev@example.invalid>".to_string(),
            },
            source_key: Some(
                "hrn:hodei:boards:global:acme:BacklogSource/home-repo-hdb".to_string(),
            ),
            outcome: "observed".to_string(),
            confirmed_commit: Some("c-ext".to_string()),
            confirmed_ref_value: Some("r-ext".to_string()),
        };
        store.enqueue_audit(event).await.expect("enqueue");
        drain_audit_outbox(&store, &sink).await.expect("drain");
        let records = sink.records();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].actor_kind, "external-declared");
        assert_eq!(records[0].actor, "External Dev <dev@example.invalid>");
        assert_eq!(records[0].tenant, "acme");
    }

    #[tokio::test]
    async fn batched_drain_delivers_every_page_in_order() {
        // HDB-307 AC3: drain fetches LIMIT pages and marks each
        // delivered before the next fetch, in enqueue order.
        let store = SqliteOperationStore::in_memory().expect("store");
        let sink = InMemoryAuditSink::new();
        for index in 0..5 {
            store
                .enqueue_audit(store_event(&format!("ev-batch-{index}")))
                .await
                .expect("enqueue");
        }
        let page = store.pending_audit_page(2, 0).await.expect("page");
        assert_eq!(page.len(), 2, "LIMIT bounds the fetched page");
        assert_eq!(page[0].event.event_id, "ev-batch-0");
        let delivered = drain_audit_outbox_batched(&store, &sink, 2)
            .await
            .expect("batched drain");
        assert_eq!(delivered, 5);
        let ids: Vec<_> = sink
            .records()
            .iter()
            .map(|record| record.event_id.clone())
            .collect();
        assert_eq!(
            ids,
            (0..5)
                .map(|index| Some(format!("ev-batch-{index}")))
                .collect::<Vec<_>>()
        );
        assert!(store.pending_audit().await.expect("pending").is_empty());
    }

    #[test]
    fn in_memory_sink_evicts_oldest_and_counts_dropped() {
        // HDB-307 AC2: the bound holds and eviction is counted.
        let sink = InMemoryAuditSink::with_capacity(3);
        for index in 0..7 {
            let mut record = AuditRecord::new("task.create", &long_context(), None, "allowed");
            record.event_id = Some(format!("ev-{index}"));
            sink.record(record);
        }
        let records = sink.records();
        assert_eq!(records.len(), 3);
        assert_eq!(sink.dropped(), 4);
        assert_eq!(records[0].event_id.as_deref(), Some("ev-4"));
        // Redelivery of a retained event still deduplicates.
        let mut duplicate = AuditRecord::new("task.create", &long_context(), None, "allowed");
        duplicate.event_id = Some("ev-6".to_string());
        sink.record(duplicate);
        assert_eq!(sink.records().len(), 3);
        assert_eq!(sink.dropped(), 4);
    }
}
