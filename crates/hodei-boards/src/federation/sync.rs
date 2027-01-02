//! Incremental fetch synchronisation service over the sync store.

use std::sync::Arc;

use hodei_authz::VerifiedContext;
use hodei_boards_core::{
    build_status_view, decide_fetch, BacklogSource, CoverageStatus, FetchDecision, ProviderFailure,
    RemoteEvent, SourceRevision, SyncCursor, SyncCursorKey, SyncInvocation, SyncMode, SyncPolicy,
    SyncStatusView,
};
use hodei_boards_store::{OpStoreError, SyncStore};
use hodei_hrn::Hrn;

use super::wire::{fetch_report_json, sync_fetch_advance_json, sync_status_json};
use super::{
    FederationError, FetchReport, FetchSourceAdapter, InitialCopyOutcome, SyncFetchAdvance,
    SyncService,
};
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

/// One downloaded page applied against the persisted cursor: the
/// unit [`SyncService::fetch`] reports directly and
/// [`SyncService::fetch_all`] loops by cursor until a page brings
/// nothing fresh. `up_to_date` and `gap` are the loop terminals: an
/// up-to-date page ends the download complete, a gap ends it with
/// the rebuild flag set, and any other page must have advanced the
/// cursor past its starting sequence.
struct PageStep {
    applied: usize,
    tombstones_applied: usize,
    duplicates_skipped: usize,
    cursor_before: u64,
    cursor_after: u64,
    revision: Option<SourceRevision>,
    coverage: CoverageStatus,
    needs_rebuild: bool,
    up_to_date: bool,
    gap: bool,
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

    /// Marks the persisted cursor for rebuild without moving its
    /// sequence: the observation is rewritten with the flag set
    /// and the store keeps the sequence (see
    /// `record_observation`).
    ///
    /// A persisted cursor without a known revision cannot be
    /// rewritten, because recording an observation requires a
    /// revision; every staging writer (`record_observation`,
    /// `persist_fetch`, `rebuild_staged`) persists a non-null
    /// revision, so a revision-less persisted cursor cannot arise
    /// through the store API today. When no cursor exists yet and
    /// `fallback` names an observed revision, the marker is
    /// recorded at sequence zero instead of being lost.
    async fn mark_needs_rebuild(
        &self,
        key: &SyncCursorKey,
        now_unix: i64,
        fallback: Option<(&SourceRevision, Option<&str>)>,
    ) -> Result<(), FederationError> {
        let cursor = self
            .store
            .load_cursor(key)
            .await
            .map_err(sync_store_error)?;
        match cursor {
            Some(cursor) => {
                if let Some(revision) = cursor.revision() {
                    let revision = revision.clone();
                    self.store
                        .record_observation(
                            key,
                            &revision,
                            cursor.content_digest(),
                            now_unix,
                            false,
                            true,
                        )
                        .await
                        .map_err(sync_store_error)?;
                }
                Ok(())
            }
            None => {
                if let Some((revision, content_digest)) = fallback {
                    self.store
                        .record_observation(key, revision, content_digest, now_unix, false, true)
                        .await
                        .map_err(sync_store_error)?;
                }
                Ok(())
            }
        }
    }

    /// Marks the persisted cursor for rebuild after the remote
    /// reported it expired, without moving its sequence.
    async fn mark_cursor_expired(
        &self,
        key: &SyncCursorKey,
        now_unix: i64,
    ) -> Result<(), FederationError> {
        self.mark_needs_rebuild(key, now_unix, None).await
    }

    /// Downloads and persists exactly one page after the persisted
    /// cursor. This is the step [`SyncService::fetch`] reports and
    /// [`SyncService::fetch_all`] loops; authorization stays with
    /// the public entry points.
    async fn fetch_step(
        &self,
        source: &BacklogSource,
        key: &SyncCursorKey,
        now_unix: i64,
    ) -> Result<PageStep, FederationError> {
        let cursor = self
            .store
            .load_cursor(key)
            .await
            .map_err(sync_store_error)?;
        let cursor_before = cursor.as_ref().map_or(0, |cursor| cursor.sequence());
        let page = match self
            .adapter
            .fetch_events(source, key.ref_name(), cursor_before)
            .await
        {
            Ok(page) => page,
            Err(ProviderFailure::CursorExpired { earliest_available }) => {
                self.mark_cursor_expired(key, now_unix).await?;
                return Err(FederationError::CursorExpired { earliest_available });
            }
            Err(failure) => return Err(FederationError::Provider(failure)),
        };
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
                        key,
                        page.revision(),
                        page.content_digest(),
                        now_unix,
                        page.complete(),
                        preserve_rebuild,
                    )
                    .await
                    .map_err(sync_store_error)?;
                Ok(PageStep {
                    applied: 0,
                    tombstones_applied: 0,
                    duplicates_skipped,
                    cursor_before,
                    cursor_after: recorded.sequence(),
                    revision: Some(page.revision().clone()),
                    coverage: if page.complete() && !recorded.needs_rebuild() {
                        CoverageStatus::Complete
                    } else {
                        CoverageStatus::Partial
                    },
                    needs_rebuild: recorded.needs_rebuild(),
                    up_to_date: true,
                    gap: false,
                })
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
                        key,
                        &events,
                        page.revision(),
                        page.content_digest(),
                        now_unix,
                        page.complete(),
                        false,
                    )
                    .await
                    .map_err(sync_store_error)?;
                Ok(PageStep {
                    applied,
                    tombstones_applied,
                    duplicates_skipped: duplicates_skipped + outcome.duplicates,
                    cursor_before,
                    cursor_after: outcome.cursor.sequence(),
                    revision: Some(page.revision().clone()),
                    coverage: if page.complete() {
                        CoverageStatus::Complete
                    } else {
                        CoverageStatus::Partial
                    },
                    needs_rebuild: false,
                    up_to_date: false,
                    gap: false,
                })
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
                            key,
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
                            key,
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
                Ok(PageStep {
                    applied,
                    tombstones_applied,
                    duplicates_skipped,
                    cursor_before,
                    cursor_after,
                    revision: Some(page.revision().clone()),
                    coverage: CoverageStatus::Partial,
                    needs_rebuild: true,
                    up_to_date: false,
                    gap: true,
                })
            }
        }
    }

    /// Downloads novelties after the persisted cursor into the staged
    /// replica without integrating them or moving any HEAD.
    ///
    /// Exactly one adapter page is downloaded, as before; use
    /// [`SyncService::fetch_all`] to keep paging by cursor until the
    /// remote has nothing fresh left.
    pub async fn fetch(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
    ) -> Result<FetchReport, FederationError> {
        let (source, key) = self.authorized(context, source_hrn, ref_name).await?;
        let step = self.fetch_step(&source, &key, now_unix).await?;
        Ok(self.report(
            &key,
            step.up_to_date,
            step.applied,
            step.tombstones_applied,
            step.duplicates_skipped,
            step.cursor_before,
            step.cursor_after,
            step.revision,
            step.coverage,
            step.needs_rebuild,
        ))
    }

    /// Pages the download by cursor until the remote has nothing
    /// fresh left (HDB-389 initial-copy and delta catch-up).
    ///
    /// Every page persists in its own transaction with the cursor
    /// advance, so an interrupted run keeps every page completed so
    /// far and repeating the call resumes at the persisted cursor:
    /// the staged replica is always a gapless prefix of the remote
    /// journal, including tombstones, and publishes landing during
    /// the copy simply extend that prefix for the next delta run.
    /// A corrupt or failed page is discarded whole (its cursor
    /// never moves); a cursor the remote reports expired stops the
    /// loop with the typed `CursorExpired` error after marking the
    /// persisted cursor for rebuild without advancing it, distinct
    /// from an unreachable provider.
    pub async fn fetch_all(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
        ref_name: &str,
        now_unix: i64,
    ) -> Result<FetchReport, FederationError> {
        let (source, key) = self.authorized(context, source_hrn, ref_name).await?;
        let mut applied = 0usize;
        let mut tombstones_applied = 0usize;
        let mut duplicates_skipped = 0usize;
        let mut cursor_before: Option<u64> = None;
        let mut cursor_after: u64;
        let mut revision: Option<SourceRevision> = None;
        let mut coverage: CoverageStatus;
        let mut needs_rebuild = false;
        let mut first_up_to_date = false;
        loop {
            let step = self.fetch_step(&source, &key, now_unix).await?;
            let terminal = step.up_to_date || step.gap;
            let progressed = step.cursor_after > step.cursor_before;
            if cursor_before.is_none() {
                cursor_before = Some(step.cursor_before);
                first_up_to_date = step.up_to_date;
            }
            applied += step.applied;
            tombstones_applied += step.tombstones_applied;
            duplicates_skipped += step.duplicates_skipped;
            cursor_after = step.cursor_after;
            needs_rebuild |= step.needs_rebuild;
            coverage = step.coverage;
            if step.revision.is_some() {
                revision = step.revision;
            }
            if terminal || !progressed {
                break;
            }
        }
        Ok(self.report(
            &key,
            first_up_to_date,
            applied,
            tombstones_applied,
            duplicates_skipped,
            cursor_before.unwrap_or(0),
            cursor_after,
            revision,
            if needs_rebuild {
                CoverageStatus::Partial
            } else {
                coverage
            },
            needs_rebuild,
        ))
    }

    /// Runs the paged download over several streams in order
    /// (HDB-389). Each stream is independent: a completed stream
    /// keeps its staged rows and cursor even when a later stream
    /// fails, and the failure is reported on its own outcome as
    /// pending instead of discarding the batch.
    pub async fn fetch_all_many(
        &self,
        context: &VerifiedContext,
        targets: &[(Hrn, String)],
        now_unix: i64,
    ) -> Vec<InitialCopyOutcome> {
        let mut outcomes = Vec::with_capacity(targets.len());
        for (source_hrn, ref_name) in targets {
            let result = self
                .fetch_all(context, source_hrn, ref_name, now_unix)
                .await;
            outcomes.push(InitialCopyOutcome {
                source_hrn: source_hrn.clone(),
                ref_name: ref_name.clone(),
                result,
            });
        }
        outcomes
    }

    /// Rebuilds the staged replica from a full snapshot downloaded
    /// page by page (HDB-389): pages accumulate by cursor until an
    /// empty page ends the snapshot, and only then does the atomic
    /// replace run. Interrupting the download therefore leaves the
    /// previously staged replica and cursor untouched, exactly as
    /// one failed page leaves a [`SyncService::fetch_all`] run at
    /// its last completed page.
    ///
    /// Completeness is certified before the replace, never
    /// assumed from the last page: the first page must report a
    /// retained window starting at sequence 1, and every event
    /// must continue the accumulated prefix at exactly the next
    /// sequence (within and across pages). A truncated window or
    /// a jump keeps the previous replica, marks the cursor for
    /// rebuild and returns the typed `IncompleteSnapshot` error,
    /// distinct from an unreachable provider.
    pub async fn rebuild_all(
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
        let mut events: Vec<RemoteEvent> = Vec::new();
        let mut after = 0u64;
        let mut complete: bool;
        let mut revision: Option<SourceRevision>;
        let mut content_digest: Option<String>;
        let mut first_page = true;
        loop {
            let page = match self
                .adapter
                .fetch_events(&source, key.ref_name(), after)
                .await
            {
                Ok(page) => page,
                Err(ProviderFailure::CursorExpired { earliest_available }) => {
                    self.mark_cursor_expired(&key, now_unix).await?;
                    return Err(FederationError::CursorExpired { earliest_available });
                }
                Err(failure) => return Err(FederationError::Provider(failure)),
            };
            page.validate()?;
            if first_page && page.earliest_available() > 1 {
                self.mark_needs_rebuild(
                    &key,
                    now_unix,
                    Some((page.revision(), page.content_digest())),
                )
                .await?;
                return Err(FederationError::IncompleteSnapshot {
                    earliest_available: page.earliest_available(),
                    expected_next: after + 1,
                });
            }
            first_page = false;
            // Strict contiguity: every event must continue the
            // accumulated prefix at exactly the next sequence,
            // within the page and across pages. `decide_fetch`
            // cannot certify this: against a zero cursor it
            // deliberately adopts the retained window as its
            // base, which is exactly the truncation a full
            // snapshot rebuild must refuse.
            let mut expected_next = after + 1;
            for event in page.events() {
                if event.sequence() != expected_next {
                    self.mark_needs_rebuild(
                        &key,
                        now_unix,
                        Some((page.revision(), page.content_digest())),
                    )
                    .await?;
                    return Err(FederationError::IncompleteSnapshot {
                        earliest_available: page.earliest_available(),
                        expected_next,
                    });
                }
                expected_next = expected_next.saturating_add(1);
            }
            complete = page.complete();
            revision = Some(page.revision().clone());
            content_digest = page.content_digest().map(str::to_string);
            if page.events().is_empty() {
                break;
            }
            after = page.events().last().expect("non-empty page").sequence();
            events.extend(page.events().iter().cloned());
        }
        let revision = revision.expect("at least one snapshot page");
        let tombstones_applied = events
            .iter()
            .filter(|event| event.kind().is_tombstone())
            .count();
        let applied = events.len();
        let cursor = self
            .store
            .rebuild_staged(
                &key,
                &events,
                &revision,
                content_digest.as_deref(),
                now_unix,
                complete,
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
            Some(revision),
            if complete && !cursor.needs_rebuild() {
                CoverageStatus::Complete
            } else {
                CoverageStatus::Partial
            },
            cursor.needs_rebuild(),
        ))
    }

    /// Authorized rebuild of the staged replica from a full remote
    /// snapshot (after a cursor gap or a stale observation). Replaces
    /// only staged rows; local work and every HEAD stay untouched.
    /// Refused (with purge) when the principal can no longer read.
    /// Downloads exactly one adapter page; for remotes larger than
    /// one page use [`SyncService::rebuild_all`]. A cursor the
    /// remote reports expired is marked for rebuild and propagated
    /// typed, exactly as on the paged paths.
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
        let page = match self.adapter.fetch_events(&source, ref_name, 0).await {
            Ok(page) => page,
            Err(ProviderFailure::CursorExpired { earliest_available }) => {
                self.mark_cursor_expired(&key, now_unix).await?;
                return Err(FederationError::CursorExpired { earliest_available });
            }
            Err(failure) => return Err(FederationError::Provider(failure)),
        };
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

    /// Pages a dry-run download preview by cursor without
    /// persisting anything: every page is decided against a
    /// virtual cursor that advances only in memory, so the counts
    /// describe the whole download `fetch_all` would stage (not
    /// just its first page) while the persisted cursor, staged rows
    /// and observations stay untouched. A page the remote gaps or
    /// expires ends the preview with the rebuild flag set; a
    /// provider failure after at least one previewed page also
    /// ends it, reported as partial with the rebuild flag clear so
    /// the caller sees exactly how much was previewable before
    /// the failure. A failure on the very first page propagates.
    async fn preview_fetch_all(
        &self,
        source: &BacklogSource,
        key: &SyncCursorKey,
        ref_name: &str,
        now_unix: i64,
    ) -> Result<FetchReport, FederationError> {
        let persisted = self
            .store
            .load_cursor(key)
            .await
            .map_err(sync_store_error)?;
        let cursor_before = persisted.as_ref().map_or(0, |cursor| cursor.sequence());
        let mut virtual_cursor = persisted.clone();
        let mut applied = 0usize;
        let mut tombstones_applied = 0usize;
        let mut duplicates_skipped = 0usize;
        let mut revision: Option<SourceRevision> = None;
        let mut complete = false;
        let mut needs_rebuild = persisted
            .as_ref()
            .is_some_and(|cursor| cursor.needs_rebuild());
        let mut first_up_to_date = false;
        let mut previewed_any = false;
        loop {
            let after = virtual_cursor
                .as_ref()
                .map_or(0, |cursor| cursor.sequence());
            let page = match self.adapter.fetch_events(source, ref_name, after).await {
                Ok(page) => page,
                Err(ProviderFailure::CursorExpired { .. }) => {
                    needs_rebuild = true;
                    break;
                }
                Err(failure) => {
                    if previewed_any {
                        complete = false;
                        break;
                    }
                    return Err(FederationError::Provider(failure));
                }
            };
            previewed_any = true;
            if revision.is_none() {
                revision = Some(page.revision().clone());
            }
            let terminal = match decide_fetch(virtual_cursor.as_ref(), &page)? {
                FetchDecision::UpToDate {
                    duplicates_skipped: skipped,
                    ..
                } => {
                    duplicates_skipped += skipped;
                    first_up_to_date = applied == 0 && duplicates_skipped == skipped;
                    complete = page.complete();
                    true
                }
                FetchDecision::Apply {
                    events,
                    duplicates_skipped: skipped,
                } => {
                    tombstones_applied += events
                        .iter()
                        .filter(|event| event.kind().is_tombstone())
                        .count();
                    applied += events.len();
                    duplicates_skipped += skipped;
                    complete = page.complete();
                    let next_sequence = events.last().map_or(after, |event| event.sequence());
                    virtual_cursor = Some(SyncCursor::new(
                        key.clone(),
                        next_sequence,
                        Some(page.revision().clone()),
                        page.content_digest().map(str::to_string),
                        now_unix,
                        page.complete(),
                        false,
                    ));
                    if next_sequence <= after {
                        true
                    } else {
                        revision = Some(page.revision().clone());
                        false
                    }
                }
                FetchDecision::Gap {
                    prefix,
                    duplicates_skipped: skipped,
                    ..
                } => {
                    tombstones_applied += prefix
                        .iter()
                        .filter(|event| event.kind().is_tombstone())
                        .count();
                    applied += prefix.len();
                    duplicates_skipped += skipped;
                    needs_rebuild = true;
                    complete = false;
                    true
                }
            };
            if terminal {
                break;
            }
        }
        Ok(self.report(
            key,
            first_up_to_date,
            applied,
            tombstones_applied,
            duplicates_skipped,
            cursor_before,
            cursor_before,
            revision,
            if needs_rebuild || !complete {
                CoverageStatus::Partial
            } else {
                CoverageStatus::Complete
            },
            needs_rebuild,
        ))
    }

    /// Mode-gated download advance (HDB-77 / DIST-SYN5).
    ///
    /// The mode and trigger come from `policy`; the source policy
    /// is always re-derived from the registered source, never
    /// trusted from the caller. Offline runs and manual runs
    /// without an explicit order never call the adapter and
    /// return the already-staged replica as provisional.
    /// Dry runs may call the adapter to preview the whole paged
    /// download by cursor but persist nothing: no staged rows, no
    /// cursor movement. Every other run delegates to the paged
    /// download ([`SyncService::fetch_all`]), recovering through
    /// [`SyncService::rebuild_all`] when the cursor needs a
    /// rebuild or the remote reports it expired; staging only
    /// ever persists events and never integrates or moves a HEAD.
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
            let report = self
                .preview_fetch_all(&source, &key, ref_name, now_unix)
                .await?;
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
                report: Some(report),
                staged,
            });
        }
        // Productive runs page the whole download (`fetch_all`);
        // a cursor already marked for rebuild, or one the remote
        // reports expired mid-download, recovers through the
        // certified full-snapshot `rebuild_all` instead of
        // stalling on the single-page path.
        let needs_rebuild = self
            .store
            .load_cursor(&key)
            .await
            .map_err(sync_store_error)?
            .is_some_and(|cursor| cursor.needs_rebuild());
        let report = if needs_rebuild {
            self.rebuild_all(context, source_hrn, ref_name, now_unix)
                .await?
        } else {
            match self
                .fetch_all(context, source_hrn, ref_name, now_unix)
                .await
            {
                Ok(report) => report,
                Err(FederationError::CursorExpired { .. }) => {
                    self.rebuild_all(context, source_hrn, ref_name, now_unix)
                        .await?
                }
                Err(error) => return Err(error),
            }
        };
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
