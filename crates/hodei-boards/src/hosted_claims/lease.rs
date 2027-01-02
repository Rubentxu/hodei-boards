//! Journal lease snapshots and registry reconciliation (HDB-171).

use hodei_boards_core::{
    with_unresolved, ClaimRecord, PROVIDER_COMPATIBLE_FILE, PROVIDER_HOSTED_SQL,
};
use hodei_boards_store::WriterLease;
use hodei_hrn::Hrn;

use super::{kind_of_subject, HostedClaimError, HostedClaimService};
use crate::hosted::TrustedScope;

pub(super) fn record_from_lease(
    task_id: &str,
    lease: &WriterLease,
) -> Result<ClaimRecord, HostedClaimError> {
    let kind = kind_of_subject(&lease.writer_id).ok_or(HostedClaimError::Storage)?;
    let account = lease
        .writer_id
        .parse::<Hrn>()
        .ok()
        .map(|hrn| hrn.account().to_string());
    Ok(ClaimRecord {
        scope: task_id.to_string(),
        provider: PROVIDER_HOSTED_SQL.to_string(),
        // A durably released generation reconciles as the released
        // tombstone in every process, retaining holder and
        // generation so the next claim succeeds to a higher one.
        status: if lease.is_released() {
            "released".to_string()
        } else {
            "active".to_string()
        },
        holder_subject: Some(lease.writer_id.clone()),
        holder_kind: Some(kind),
        holder_account: account,
        generation: lease.generation.max(0) as u64,
        // Durable expiry persisted with the journal lease row
        // (0 only for legacy rows written before the column).
        lease_expires_at_unix: lease.lease_expires_at_unix,
        observed_revision: None,
        quarantined: false,
        unresolved_operations: 0,
        session_id: None,
    })
}

pub(super) async fn journal_lease(
    service: &HostedClaimService,
    source_key: &str,
    task_id: &str,
) -> Result<Option<WriterLease>, HostedClaimError> {
    Ok(service
        .store
        .current_writer(source_key, &HostedClaimService::claim_ref(task_id))
        .await?)
}

pub(super) async fn refresh_quarantine(
    service: &HostedClaimService,
    source_key: &str,
    task_id: &str,
    record: ClaimRecord,
) -> Result<ClaimRecord, HostedClaimError> {
    let unresolved = service
        .store
        .unresolved(source_key, &HostedClaimService::claim_ref(task_id))
        .await?;
    Ok(with_unresolved(record, unresolved.len() as u64))
}

pub(super) async fn current_record(
    service: &HostedClaimService,
    scope: &TrustedScope,
    task_id: &str,
    now_unix: i64,
) -> Result<Option<ClaimRecord>, HostedClaimError> {
    Ok(current_record_and_lease(service, scope, task_id, now_unix)
        .await?
        .0)
}

/// Like [`Self::current_record`], plus the journal lease snapshot
/// the record was reconciled against. Callers that go on to
/// acquire must present exactly this snapshot as the CAS
/// expectation: it is the lease their decision was taken
/// against, so a concurrent winner invalidates the acquisition.
pub(super) async fn current_record_and_lease(
    service: &HostedClaimService,
    scope: &TrustedScope,
    task_id: &str,
    now_unix: i64,
) -> Result<(Option<ClaimRecord>, Option<WriterLease>), HostedClaimError> {
    let source_key = scope.source_hrn().canonical();
    let held = {
        let registry = service.registry.lock().await;
        registry
            .get(&HostedClaimService::registry_key(&source_key, task_id))
            .cloned()
    };
    let journal_lease = journal_lease(service, &source_key, task_id).await?;
    let journal = match &journal_lease {
        Some(lease) => Some(record_from_lease(task_id, lease)?),
        None => None,
    };
    let record = match held {
        Some(registry_record) => {
            // The journal lease is the durable authority: a
            // registry record it superseded (different holder or
            // generation) must never authorize through this
            // instance. A released tombstone whose lease still
            // matches stays authoritative for succession order.
            // When holder and generation coincide, the journal
            // expiry (when durable) overrides the registry one:
            // a renewal made through another instance must not
            // leave this instance deciding on a stale expiry.
            let superseded = journal.as_ref().is_some_and(|journal_record| {
                journal_record.generation != registry_record.generation
                    || journal_record.holder_subject != registry_record.holder_subject
            });
            if superseded {
                journal
            } else {
                let mut record = registry_record;
                if let Some(expiry) = journal_lease
                    .as_ref()
                    .map(|lease| lease.lease_expires_at_unix)
                    .filter(|expiry| *expiry != 0)
                {
                    record.lease_expires_at_unix = expiry;
                }
                // The durable release is authoritative over a
                // coinciding registry record this instance still
                // holds as active (released through another
                // process): the tombstone wins so no stale active
                // view can renew or confirm the released generation.
                if journal_lease
                    .as_ref()
                    .is_some_and(|lease| lease.is_released())
                {
                    record.status = "released".to_string();
                }
                Some(record)
            }
        }
        None => journal,
    };
    let record = match record {
        Some(record) => Some(refresh_quarantine(service, &source_key, task_id, record).await?),
        None => None,
    };
    if let Some(file_store) = &service.file_store {
        let file_record = file_store
            .current(task_id)
            .map_err(|_| HostedClaimError::Storage)?;
        if let Some(file_record) = file_record {
            let now = now_unix;
            if file_record.provider == PROVIDER_COMPATIBLE_FILE
                && (record.is_none()
                    || file_record.generation >= record.as_ref().map(|r| r.generation).unwrap_or(0))
                && file_record.blocks_succession_at(now)
            {
                // The effective record is the file one while it
                // blocks succession; claim() refuses with
                // ProviderMismatch derived from this ordering.
                if record
                    .as_ref()
                    .is_none_or(|sql| !sql.blocks_succession_at(now))
                {
                    return Ok((Some(file_record), journal_lease));
                }
            }
        }
    }
    Ok((record, journal_lease))
}
