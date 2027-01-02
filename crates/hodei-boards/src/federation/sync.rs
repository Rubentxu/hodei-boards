//! Incremental fetch synchronisation service over the sync store.

use std::sync::Arc;

use hodei_authz::VerifiedContext;
use hodei_boards_core::{
    build_status_view, decide_fetch, BacklogSource, CoverageStatus, FetchDecision, SourceRevision,
    SyncCursorKey, SyncInvocation, SyncMode, SyncPolicy, SyncStatusView,
};
use hodei_boards_store::{OpStoreError, SyncStore};
use hodei_hrn::Hrn;

use super::wire::{fetch_report_json, sync_fetch_advance_json, sync_status_json};
use super::{FederationError, FetchReport, FetchSourceAdapter, SyncFetchAdvance, SyncService};
use crate::hosted::{HostedAuthorizer, TrustedScope};
use crate::registry::RegistryService;

fn sync_store_error(error: OpStoreError) -> FederationError {
    match error {
        OpStoreError::PayloadMismatch { key } => {
            FederationError::InvalidInput(format!("sync conflict: {key}"))
        }
        OpStoreError::InvalidInput(field) => {
            FederationError::InvalidInput(format!("sync store rejected {field}"))
        }
        _ => FederationError::Storage,
    }
}

impl SyncService {
    /// Builds the service over the shared evaluator, registry, fetch
    /// adapter and durable sync store.
    #[must_use]
    pub fn new(
        authorizer: Arc<HostedAuthorizer>,
        registry: Arc<RegistryService>,
        adapter: Arc<dyn FetchSourceAdapter>,
        store: Arc<dyn SyncStore>,
    ) -> Self {
        Self {
            authorizer,
            registry,
            adapter,
            store,
        }
    }

    fn scope_for_source(
        &self,
        context: &VerifiedContext,
        source: &BacklogSource,
    ) -> Result<TrustedScope, FederationError> {
        let project_hrn = self
            .registry
            .find_project_hrn_for_source(context, source.source_id())
            .map_err(FederationError::from)?;
        TrustedScope::new(
            context.account().as_str(),
            project_hrn,
            source.hrn().clone(),
        )
        .map_err(FederationError::from)
    }

    /// Resolves source, scope and cursor key; on permission loss the
    /// staged views are purged before the redacted `NotFound` returns.
    async fn authorized(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
    ) -> Result<(BacklogSource, SyncCursorKey), FederationError> {
        let source = self.registry.select_source_hrn(context, source_hrn)?;
        let scope = self.scope_for_source(context, &source)?;
        let key = SyncCursorKey::new(context.account().as_str(), source.hrn().clone(), ref_name)?;
        if !self.authorizer.can_read_source(context, &scope) {
            self.store
                .purge_source(key.account(), key.source_key().as_str())
                .await
                .map_err(sync_store_error)?;
            return Err(FederationError::NotFound);
        }
        Ok((source, key))
    }

    /// Downloads novelties after the persisted cursor into the staged
    /// replica without integrating them or moving any HEAD.
    pub async fn fetch(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
    ) -> Result<FetchReport, FederationError> {
        let (source, key) = self.authorized(context, source_hrn, ref_name).await?;
        let cursor = self
            .store
            .load_cursor(&key)
            .await
            .map_err(sync_store_error)?;
        let cursor_before = cursor.as_ref().map_or(0, |cursor| cursor.sequence());
        let page = self
            .adapter
            .fetch_events(&source, ref_name, cursor_before)
            .await
            .map_err(FederationError::Provider)?;
        match decide_fetch(cursor.as_ref(), &page)? {
            FetchDecision::UpToDate {
                duplicates_skipped, ..
            } => {
                // An up-to-date page carries no fresh events, so it
                // cannot fill a previously observed gap: the rebuild
                // flag is preserved until a rebuild actually clears it.
                let preserve_rebuild = cursor.as_ref().is_some_and(|c| c.needs_rebuild());
                let recorded = self
                    .store
                    .record_observation(
                        &key,
                        page.revision(),
                        page.content_digest(),
                        now_unix,
                        page.complete(),
                        preserve_rebuild,
                    )
                    .await
                    .map_err(sync_store_error)?;
                Ok(self.report(
                    &key,
                    true,
                    0,
                    0,
                    duplicates_skipped,
                    cursor_before,
                    recorded.sequence(),
                    Some(page.revision().clone()),
                    if page.complete() && !recorded.needs_rebuild() {
                        CoverageStatus::Complete
                    } else {
                        CoverageStatus::Partial
                    },
                    recorded.needs_rebuild(),
                ))
            }
            FetchDecision::Apply {
                events,
                duplicates_skipped,
            } => {
                let tombstones_applied = events
                    .iter()
                    .filter(|event| event.kind().is_tombstone())
                    .count();
                let applied = events.len();
                let outcome = self
                    .store
                    .persist_fetch(
                        &key,
                        &events,
                        page.revision(),
                        page.content_digest(),
                        now_unix,
                        page.complete(),
                        false,
                    )
                    .await
                    .map_err(sync_store_error)?;
                Ok(self.report(
                    &key,
                    false,
                    applied,
                    tombstones_applied,
                    duplicates_skipped + outcome.duplicates,
                    cursor_before,
                    outcome.cursor.sequence(),
                    Some(page.revision().clone()),
                    if page.complete() {
                        CoverageStatus::Complete
                    } else {
                        CoverageStatus::Partial
                    },
                    false,
                ))
            }
            FetchDecision::Gap {
                prefix,
                duplicates_skipped,
                ..
            } => {
                let tombstones_applied = prefix
                    .iter()
                    .filter(|event| event.kind().is_tombstone())
                    .count();
                let applied = prefix.len();
                let cursor_after = if prefix.is_empty() {
                    self.store
                        .record_observation(
                            &key,
                            page.revision(),
                            page.content_digest(),
                            now_unix,
                            page.complete(),
                            true,
                        )
                        .await
                        .map_err(sync_store_error)?
                        .sequence()
                } else {
                    self.store
                        .persist_fetch(
                            &key,
                            &prefix,
                            page.revision(),
                            page.content_digest(),
                            now_unix,
                            page.complete(),
                            true,
                        )
                        .await
                        .map_err(sync_store_error)?
                        .cursor
                        .sequence()
                };
                Ok(self.report(
                    &key,
                    false,
                    applied,
                    tombstones_applied,
                    duplicates_skipped,
                    cursor_before,
                    cursor_after,
                    Some(page.revision().clone()),
                    CoverageStatus::Partial,
                    true,
                ))
            }
        }
    }

    /// Authorized rebuild of the staged replica from a full remote
    /// snapshot (after a cursor gap or a stale observation). Replaces
    /// only staged rows; local work and every HEAD stay untouched.
    /// Refused (with purge) when the principal can no longer read.
    pub async fn rebuild(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
    ) -> Result<FetchReport, FederationError> {
        let (source, key) = self.authorized(context, source_hrn, ref_name).await?;
        let cursor_before = self
            .store
            .load_cursor(&key)
            .await
            .map_err(sync_store_error)?
            .map_or(0, |cursor| cursor.sequence());
        let page = self
            .adapter
            .fetch_events(&source, ref_name, 0)
            .await
            .map_err(FederationError::Provider)?;
        page.validate()?;
        let tombstones_applied = page
            .events()
            .iter()
            .filter(|event| event.kind().is_tombstone())
            .count();
        let applied = page.events().len();
        let cursor = self
            .store
            .rebuild_staged(
                &key,
                page.events(),
                page.revision(),
                page.content_digest(),
                now_unix,
                page.complete(),
            )
            .await
            .map_err(sync_store_error)?;
        Ok(self.report(
            &key,
            false,
            applied,
            tombstones_applied,
            0,
            cursor_before,
            cursor.sequence(),
            Some(page.revision().clone()),
            if page.complete() && !cursor.needs_rebuild() {
                CoverageStatus::Complete
            } else {
                CoverageStatus::Partial
            },
            // The persisted cursor is authoritative for the report.
            cursor.needs_rebuild(),
        ))
    }

    /// Mode-gated download advance (HDB-77 / DIST-SYN5).
    ///
    /// The mode and trigger come from `policy`; the source policy
    /// is always re-derived from the registered source, never
    /// trusted from the caller. Offline runs and manual runs
    /// without an explicit order never call the adapter and
    /// return the already-staged replica as provisional.
    /// Dry runs may call the adapter to preview the page but
    /// persist nothing: no staged rows, no cursor movement.
    /// Every other run delegates to [`SyncService::fetch`], which
    /// only stages events and never integrates or moves a HEAD.
    /// Permission loss purges the staged replica first, exactly
    /// as in `fetch` and `status`.
    pub async fn sync_fetch(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
        policy: &SyncPolicy,
    ) -> Result<SyncFetchAdvance, FederationError> {
        let (source, key) = self.authorized(context, source_hrn, ref_name).await?;
        let mode = policy.mode();
        let dry_run = policy.dry_run();
        let skipped_reason = if matches!(mode, SyncMode::Offline) {
            Some("offline")
        } else if matches!(mode, SyncMode::Manual)
            && matches!(policy.invocation(), SyncInvocation::BackgroundEvent)
        {
            Some("manual-requires-explicit-order")
        } else if !source.capabilities().can_read() {
            Some("source-not-readable")
        } else {
            None
        };
        if let Some(reason) = skipped_reason {
            let staged = self
                .store
                .staged_events(&key)
                .await
                .map_err(sync_store_error)?;
            return Ok(SyncFetchAdvance {
                mode,
                network_opened: false,
                dry_run,
                provisional: true,
                skipped_reason: Some(reason),
                report: None,
                staged,
            });
        }
        if dry_run {
            let cursor = self
                .store
                .load_cursor(&key)
                .await
                .map_err(sync_store_error)?;
            let cursor_before = cursor.as_ref().map_or(0, |cursor| cursor.sequence());
            let page = self
                .adapter
                .fetch_events(&source, ref_name, cursor_before)
                .await
                .map_err(FederationError::Provider)?;
            let (already_up_to_date, applied, tombstones, duplicates, needs_rebuild) =
                match decide_fetch(cursor.as_ref(), &page)? {
                    FetchDecision::UpToDate {
                        duplicates_skipped, ..
                    } => (
                        true,
                        0,
                        0,
                        duplicates_skipped,
                        cursor.as_ref().is_some_and(|c| c.needs_rebuild()),
                    ),
                    FetchDecision::Apply {
                        events,
                        duplicates_skipped,
                    } => {
                        let tombstones = events
                            .iter()
                            .filter(|event| event.kind().is_tombstone())
                            .count();
                        (false, events.len(), tombstones, duplicates_skipped, false)
                    }
                    FetchDecision::Gap {
                        prefix,
                        duplicates_skipped,
                        ..
                    } => {
                        let tombstones = prefix
                            .iter()
                            .filter(|event| event.kind().is_tombstone())
                            .count();
                        (false, prefix.len(), tombstones, duplicates_skipped, true)
                    }
                };
            let staged = self
                .store
                .staged_events(&key)
                .await
                .map_err(sync_store_error)?;
            return Ok(SyncFetchAdvance {
                mode,
                network_opened: true,
                dry_run: true,
                provisional: false,
                skipped_reason: None,
                report: Some(self.report(
                    &key,
                    already_up_to_date,
                    applied,
                    tombstones,
                    duplicates,
                    cursor_before,
                    cursor_before,
                    Some(page.revision().clone()),
                    if needs_rebuild || !page.complete() {
                        CoverageStatus::Partial
                    } else {
                        CoverageStatus::Complete
                    },
                    needs_rebuild,
                )),
                staged,
            });
        }
        let report = self.fetch(context, source_hrn, ref_name, now_unix).await?;
        let staged = self
            .store
            .staged_events(&key)
            .await
            .map_err(sync_store_error)?;
        Ok(SyncFetchAdvance {
            mode,
            network_opened: true,
            dry_run: false,
            provisional: false,
            skipped_reason: None,
            report: Some(report),
            staged,
        })
    }

    /// Serializes a mode-gated sync advance to the wire JSON shape.
    pub async fn sync_fetch_json(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
        policy: &SyncPolicy,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(sync_fetch_advance_json(
            &self
                .sync_fetch(context, source_hrn, ref_name, now_unix, policy)
                .await?,
        ))
    }

    /// Offline status from persisted facts only: local base label and
    /// pending-local count are caller-supplied local facts (for
    /// example the journal head and unresolved count); no adapter is
    /// called, so this works with no network. Permission loss purges
    /// staged views and reports `PermissionDenied` with no remote data.
    #[allow(clippy::too_many_arguments)]
    pub async fn status(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        base_label: Option<String>,
        pending_local: usize,
        now_unix: i64,
        max_age_seconds: u64,
    ) -> Result<SyncStatusView, FederationError> {
        let key = SyncCursorKey::new(context.account().as_str(), source_hrn.clone(), ref_name)?;
        let source = match self.registry.select_source_hrn(context, source_hrn) {
            Ok(source) => source,
            Err(_) => {
                // A failed purge must surface instead of reporting a
                // denied view while the staged rows still exist.
                self.store
                    .purge_source(key.account(), key.source_key().as_str())
                    .await
                    .map_err(sync_store_error)?;
                return Ok(build_status_view(
                    key,
                    None,
                    0,
                    0,
                    base_label,
                    pending_local,
                    false,
                    now_unix,
                    max_age_seconds,
                ));
            }
        };
        let scope = self.scope_for_source(context, &source)?;
        if !self.authorizer.can_read_source(context, &scope) {
            self.store
                .purge_source(key.account(), key.source_key().as_str())
                .await
                .map_err(sync_store_error)?;
            return Ok(build_status_view(
                key,
                None,
                0,
                0,
                base_label,
                pending_local,
                false,
                now_unix,
                max_age_seconds,
            ));
        }
        let cursor = self
            .store
            .load_cursor(&key)
            .await
            .map_err(sync_store_error)?;
        let (staged_upserts, staged_tombstones) = match &cursor {
            Some(_) => self
                .store
                .staged_counts(&key)
                .await
                .map_err(sync_store_error)?,
            None => (0, 0),
        };
        Ok(build_status_view(
            key,
            cursor.as_ref(),
            staged_upserts,
            staged_tombstones,
            base_label,
            pending_local,
            true,
            now_unix,
            max_age_seconds,
        ))
    }

    fn report(
        &self,
        key: &SyncCursorKey,
        already_up_to_date: bool,
        applied: usize,
        tombstones_applied: usize,
        duplicates_skipped: usize,
        cursor_before: u64,
        cursor_after: u64,
        revision: Option<SourceRevision>,
        coverage: CoverageStatus,
        needs_rebuild: bool,
    ) -> FetchReport {
        FetchReport {
            source_hrn: key.source_hrn().clone(),
            ref_name: key.ref_name().to_string(),
            already_up_to_date,
            applied,
            tombstones_applied,
            duplicates_skipped,
            cursor_before,
            cursor_after,
            revision,
            coverage,
            needs_rebuild,
        }
    }

    /// Fetches and serializes the report to the wire JSON shape.
    pub async fn fetch_json(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(fetch_report_json(
            &self.fetch(context, source_hrn, ref_name, now_unix).await?,
        ))
    }

    /// Rebuilds and serializes the report.
    pub async fn rebuild_json(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(fetch_report_json(
            &self
                .rebuild(context, source_hrn, ref_name, now_unix)
                .await?,
        ))
    }

    /// Serializes an offline status view.
    #[allow(clippy::too_many_arguments)]
    pub async fn status_json(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        base_label: Option<String>,
        pending_local: usize,
        now_unix: i64,
        max_age_seconds: u64,
    ) -> Result<serde_json::Value, FederationError> {
        Ok(sync_status_json(
            &self
                .status(
                    context,
                    source_hrn,
                    ref_name,
                    base_label,
                    pending_local,
                    now_unix,
                    max_age_seconds,
                )
                .await?,
        ))
    }
}
