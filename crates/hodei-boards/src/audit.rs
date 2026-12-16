//! Audit trail for registry and scope-selection use cases.
//!
//! Every use case records actor (verified principal subject), tenant (verified
//! account), referenced source (when known) and outcome. The actor and tenant
//! always come from `VerifiedContext`, never from client-supplied values.

use std::sync::Mutex;

use hodei_authz::VerifiedContext;
use hodei_boards_core::SourceId;

/// One audited registry or scope-selection event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditRecord {
    /// Use-case action (for example `select_project`).
    pub action: &'static str,
    /// Verified principal subject (normally its HRN).
    pub actor: String,
    /// Verified account of the principal.
    pub tenant: String,
    /// Referenced source, when the action identifies one.
    pub source: Option<SourceId>,
    /// Outcome summary (`allowed`, `not_found`, `conflict`, `error`).
    pub outcome: &'static str,
}

impl AuditRecord {
    /// Builds a record from the verified context.
    #[must_use]
    pub fn new(
        action: &'static str,
        context: &VerifiedContext,
        source: Option<SourceId>,
        outcome: &'static str,
    ) -> Self {
        Self {
            action,
            actor: context.principal().subject().as_str().to_string(),
            tenant: context.account().as_str().to_string(),
            source,
            outcome,
        }
    }
}

/// Where audit records are delivered.
pub trait AuditSink: Send + Sync {
    /// Records one event.
    fn record(&self, record: AuditRecord);
}

/// In-memory audit sink used by tests and single-process composition.
#[derive(Debug, Default)]
pub struct InMemoryAuditSink {
    records: Mutex<Vec<AuditRecord>>,
}

impl InMemoryAuditSink {
    /// Creates an empty audit sink.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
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
            records.push(record);
        }
    }
}
