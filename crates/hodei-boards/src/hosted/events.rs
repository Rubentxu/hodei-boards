//! Hosted event log, binding cursors and subscriptions. Split
//! verbatim from `hosted.rs` (HDB-157); the only seam change is
//! `scope.source_hrn` read through its public accessor, because
//! the field is private to the authorization module.

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::locks::sha256_hex;
use hodei_hrn::Hrn;

use super::authorization::{HostedAuthorizer, HostedError, TrustedScope};

/// Generates a per-process cursor secret. Cursors are not portable
/// across restarts: a reconnect after restart must resync without a
/// cursor, which is fail-closed by construction.
#[must_use]
pub fn generate_cursor_secret() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
    sha256_hex(format!("{nanos}:{}:{sequence}", std::process::id()).as_bytes())
}

fn cursor_signature(
    secret: &str,
    principal_subject: &str,
    account: &str,
    bundle_revision: &str,
    seq: u64,
) -> String {
    sha256_hex(format!("{secret}|{principal_subject}|{account}|{bundle_revision}|{seq}").as_bytes())
}

/// Issues an opaque cursor bound to principal, account, effective
/// bundle revision and sequence. The token itself reveals none of
/// them beyond the sequence marker needed for replay bookkeeping.
#[must_use]
pub fn issue_cursor(
    secret: &str,
    context: &VerifiedContext,
    bundle_revision: &str,
    seq: u64,
) -> String {
    let principal = context.principal().subject().as_str();
    let account = context.account().as_str();
    let revision_mark = sha256_hex(bundle_revision.as_bytes())[..16].to_string();
    let signature = cursor_signature(secret, principal, account, bundle_revision, seq);
    format!("v1.{seq}.{revision_mark}.{signature}")
}

/// Validates a cursor for this principal under the *current* effective
/// revision. A cursor minted under an older revision returns
/// [`HostedError::StaleRevision`], never a replay (AC3).
pub fn validate_cursor(
    secret: &str,
    context: &VerifiedContext,
    bundle_revision: &str,
    token: &str,
) -> Result<u64, HostedError> {
    let mut parts = token.split('.');
    let (version, seq_raw, revision_mark, signature) =
        (parts.next(), parts.next(), parts.next(), parts.next());
    if version != Some("v1") || parts.next().is_some() {
        return Err(HostedError::InvalidCursor);
    }
    let (Some(seq_raw), Some(revision_mark), Some(signature)) = (seq_raw, revision_mark, signature)
    else {
        return Err(HostedError::InvalidCursor);
    };
    let seq: u64 = seq_raw.parse().map_err(|_| HostedError::InvalidCursor)?;
    let expected_mark = sha256_hex(bundle_revision.as_bytes())[..16].to_string();
    if revision_mark != expected_mark {
        return Err(HostedError::StaleRevision);
    }
    let expected = cursor_signature(
        secret,
        context.principal().subject().as_str(),
        context.account().as_str(),
        bundle_revision,
        seq,
    );
    if signature != expected {
        return Err(HostedError::InvalidCursor);
    }
    Ok(seq)
}

/// One hosted event. Task events carry the task identifier inside the
/// trusted source; replay re-authorizes every event before delivery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedEvent {
    /// Monotonic sequence inside the event log.
    pub seq: u64,
    /// Event kind, for example `task-updated` or `source-changed`.
    pub kind: String,
    /// Task identifier for task events, otherwise `None`.
    pub task_id: Option<String>,
}

/// Append-only in-process event log for the hosted profile.
#[derive(Debug, Default)]
pub struct EventLog {
    events: Mutex<Vec<HostedEvent>>,
}

impl EventLog {
    /// Builds an empty log.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends an event and returns its sequence.
    pub fn append(&self, kind: impl Into<String>, task_id: Option<String>) -> u64 {
        let mut events = self.events.lock().expect("event log lock");
        let seq = events.len() as u64 + 1;
        events.push(HostedEvent {
            seq,
            kind: kind.into(),
            task_id,
        });
        seq
    }

    /// Number of events appended so far.
    #[must_use]
    pub fn len(&self) -> u64 {
        self.events.lock().expect("event log lock").len() as u64
    }

    /// Whether the log is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn after(&self, seq: u64) -> Vec<HostedEvent> {
        self.events
            .lock()
            .expect("event log lock")
            .iter()
            .filter(|event| event.seq > seq)
            .cloned()
            .collect()
    }
}

/// Replays events after the cursor, keeping only events this
/// principal may currently read under the current effective revision.
/// Withheld task events are skipped silently (AC1/AC3).
pub fn replay_events(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    log: &EventLog,
    secret: &str,
    cursor: Option<&str>,
) -> Result<(Vec<HostedEvent>, String), HostedError> {
    let revision = authorizer.revision();
    let after = match cursor {
        Some(token) => validate_cursor(secret, context, &revision, token)?,
        None => 0,
    };
    let visible: Vec<HostedEvent> = log
        .after(after)
        .into_iter()
        .filter(|event| match &event.task_id {
            Some(task_id) => authorizer.can_read_task(context, scope, task_id),
            None => authorizer.can_read_source(context, scope),
        })
        .collect();
    let next = issue_cursor(secret, context, &revision, log.len());
    Ok((visible, next))
}

/// An active subscription bound to principal, account and the
/// effective revision at subscribe time. Revalidation compares the
/// live revision and re-decides source access; a mismatch cuts the
/// subscription instead of trusting the earlier decision (AC3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedSubscription {
    principal_subject: String,
    account: String,
    bundle_revision: String,
    source_hrn: Hrn,
}

impl HostedSubscription {
    /// Binds a new subscription to the current effective revision.
    #[must_use]
    pub fn new(
        authorizer: &HostedAuthorizer,
        context: &VerifiedContext,
        scope: &TrustedScope,
    ) -> Self {
        Self {
            principal_subject: context.principal().subject().as_str().to_string(),
            account: context.account().as_str().to_string(),
            bundle_revision: authorizer.revision(),
            source_hrn: scope.source_hrn().clone(),
        }
    }

    /// Bundle revision this subscription was bound to.
    #[must_use]
    pub fn bundle_revision(&self) -> &str {
        &self.bundle_revision
    }

    /// Whether the subscription may still receive events now.
    #[must_use]
    pub fn allows(
        &self,
        authorizer: &HostedAuthorizer,
        context: &VerifiedContext,
        scope: &TrustedScope,
    ) -> bool {
        self.principal_subject == context.principal().subject().as_str()
            && self.account == context.account().as_str()
            && self.source_hrn == *scope.source_hrn()
            && self.bundle_revision == authorizer.revision()
            && authorizer.can_read_source(context, scope)
    }
}
