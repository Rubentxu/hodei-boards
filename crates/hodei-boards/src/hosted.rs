//! Hosted-profile authorization for queries, events, exports and indexes
//! (HDB-27 / HST-03).
//!
//! Security boundary, in one place: the hosted use cases below load a
//! corpus through a trusted loader bound to a trusted scope (account,
//! project and source derived from the registry and the verified
//! principal, never from record text), evaluate `Authorizer::decide`
//! synchronously per record, and only then serialize. No surface in the
//! hosted profile may serialize tasks, documents, decisions, search
//! results, counts, facets, readiness explanations, exports or event
//! replays without passing through these filters. A UI filter is never
//! the boundary: the TUI, the React client and the local CLI consume
//! these server-side results or remain local-profile surfaces.
//!
//! Declared limits:
//! - The journal of HDB-22 (HST-02) is not composed into the local CLI
//!   mutation flows yet, so hosted authorization never relies on journal
//!   receipts as proof over CLI mutations; writes are authorized at the
//!   use case that performs them.
//! - PostgreSQL RLS is not used in this cut. The registry has no hosted
//!   PostgreSQL deployment composed here, and RLS would only reinforce
//!   the actor/action/source/resource decisions made below; it must
//!   never replace them.
//! - The on-disk task cache of HDB-21 is bypassed in hosted mode
//!   (`HODEI_BOARDS_HOSTED_MODE`): its file is keyed by directory path
//!   only and cannot distinguish principals. Hosted queries use
//!   [`HostedQueryCache`], keyed by account, principal, source, bundle
//!   revision and query fingerprint, purged on revision change.

/// Hosted profile split (HDB-157): the declared schema, bundles,
/// trusted scope and evaluator live in the private `authorization`
/// module; corpus loading and per-record filtering in `corpus`;
/// search, counts, readiness and the query cache in `query`; the
/// event log, cursors and subscriptions in `events`; and the export
/// snapshot in `export`. This facade re-exports every public item at
/// its original `hosted::` path and keeps the coordination:
/// [`HostedQueryService`] sequences load, filter and present, and
/// [`HostedGate`] binds the same evaluator to the compat API.
mod authorization;
mod corpus;
mod events;
mod export;
mod query;

pub use authorization::{
    authz_action_to_hrn, boards_action, hrn_action_to_authz, scoped_hrn, BoardsAuthorizationSchema,
    BundleDiagnostic, BundleState, EffectiveBundle, HostedAuthorizer, HostedError,
    PolicyBundleDraft, TrustedScope, ACTION_READ_DECISION, ACTION_READ_DOCUMENT,
    ACTION_WRITE_DECISION, ACTION_WRITE_DOCUMENT, BOARDS_SCHEMA, BOARDS_SERVICE, ENTITY_DECISION,
    ENTITY_DOCUMENT, ENTITY_PROJECT, ENTITY_SOURCE, ENTITY_TASK, SCHEMA_VERSION,
};
pub use corpus::{
    filter_owned, scrub_task_references, visible_decisions, visible_documents, visible_tasks,
    FilesystemCorpusLoader, FilteredOwned, HostedCorpus, InMemoryCorpusLoader, TrustedCorpusLoader,
    WithheldCounts,
};
pub use events::{
    generate_cursor_secret, issue_cursor, replay_events, validate_cursor, EventLog, HostedEvent,
    HostedSubscription, EVENT_LOG_MAX_RETAINED,
};
pub use export::{hosted_export, ExportCoverage, HostedExport};
pub use query::{
    hosted_counts, hosted_mode_requested, hosted_readiness, hosted_search, query_fingerprint,
    HostedCounts, HostedQueryCache, HostedReadiness, HostedSearchHit,
    HOSTED_QUERY_CACHE_MAX_BYTES, HOSTED_QUERY_CACHE_MAX_ENTRIES,
};

use std::sync::Arc;

use hodei_authz::VerifiedContext;
use hodei_boards_backlog::decisions::Decision;
use hodei_boards_backlog::documents::Document;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::search::{SearchTypes, TaskFilterOptions};
use hodei_boards_backlog::task::{self, Task};
use hodei_hrn::Hrn;

use crate::registry::RegistryService;

/// Shared hosted query use cases. Every hosted interface (HTTP, MCP
/// entry, remote CLI entry, jobs and the compat API gate) funnels
/// through this service so one evaluator and one filter order apply.
pub struct HostedQueryService {
    authorizer: Arc<HostedAuthorizer>,
    registry: Arc<RegistryService>,
    loader: Arc<dyn TrustedCorpusLoader>,
    cache: Arc<HostedQueryCache>,
    events: Arc<EventLog>,
    cursor_secret: String,
    claims: Option<Arc<crate::hosted_claims::HostedClaimService>>,
    /// Optional isolated Code Mode executor (HDB-91). `None` makes
    /// recipe runs report explicit unavailability.
    code_mode_executor: Option<Arc<dyn crate::code_mode::SandboxExecutor>>,
    /// Optional audit sink for Code Mode runs (HDB-289): when
    /// attached (the team composition), every run attempt records
    /// actor, source, outcome and the recipe digest here.
    code_mode_audit: Option<Arc<dyn crate::audit::AuditSink>>,
    /// Service-level Code Mode concurrency bound (HDB-307 AC5):
    /// runs beyond the limit fail with a typed quota error before
    /// any corpus load or executor spawn.
    code_mode_limiter: Arc<crate::code_mode::CodeModeRunLimiter>,
}

impl HostedQueryService {
    /// Builds the service over an evaluator, the registry (trusted
    /// scope resolution) and a trusted corpus loader.
    #[must_use]
    pub fn new(
        authorizer: Arc<HostedAuthorizer>,
        registry: Arc<RegistryService>,
        loader: Arc<dyn TrustedCorpusLoader>,
    ) -> Self {
        Self {
            authorizer,
            registry,
            loader,
            cache: Arc::new(HostedQueryCache::new()),
            events: Arc::new(EventLog::new()),
            cursor_secret: generate_cursor_secret(),
            claims: None,
            code_mode_executor: None,
            code_mode_audit: None,
            code_mode_limiter: Arc::new(crate::code_mode::CodeModeRunLimiter::new(
                crate::code_mode::MAX_CONCURRENT_CODE_MODE_RUNS,
            )),
        }
    }

    /// Attaches the hosted claim service (HDB-29). Without one,
    /// eligibility reports keep the claim dimension `unknown` and
    /// refuse eligibility instead of guessing a free scope.
    #[must_use]
    pub fn with_claims(mut self, claims: Arc<crate::hosted_claims::HostedClaimService>) -> Self {
        self.claims = Some(claims);
        self
    }

    /// Attached hosted claim service, when composed.
    #[must_use]
    pub fn claims(&self) -> Option<Arc<crate::hosted_claims::HostedClaimService>> {
        self.claims.clone()
    }

    /// Attaches an isolated Code Mode executor (HDB-91). Without
    /// one, recipe runs fail with explicit unavailability; recipe
    /// code is never executed in this process.
    #[must_use]
    pub fn with_code_mode_executor(
        mut self,
        executor: Arc<dyn crate::code_mode::SandboxExecutor>,
    ) -> Self {
        self.code_mode_executor = Some(executor);
        self
    }

    /// Attaches the audit sink for Code Mode runs (HDB-289). With
    /// a sink attached, every run attempt — success, typed failure
    /// and unavailable alike — records exactly one audit entry
    /// with the verified actor, the trusted source, a fixed
    /// outcome token and the recipe SHA-256. Recipe text, record
    /// content, recipe output and credentials never enter the
    /// record.
    #[must_use]
    pub fn with_code_mode_audit(
        mut self,
        sink: Arc<dyn crate::audit::AuditSink>,
    ) -> Self {
        self.code_mode_audit = Some(sink);
        self
    }

    /// Overrides the service-level Code Mode concurrency bound
    /// (HDB-307 AC5; clamped to at least one run).
    #[must_use]
    pub fn with_code_mode_concurrency_limit(mut self, max_concurrent: usize) -> Self {
        self.code_mode_limiter = Arc::new(crate::code_mode::CodeModeRunLimiter::new(
            max_concurrent,
        ));
        self
    }

    /// Code Mode runs currently admitted by this service
    /// (HDB-307 diagnostics/tests).
    #[must_use]
    pub fn code_mode_in_flight(&self) -> usize {
        self.code_mode_limiter.in_flight()
    }

    /// Runs one Code Mode recipe over the authorized snapshot of
    /// the trusted scope (HDB-91). Authorization, readiness and
    /// projection reuse the hosted query path above; only the
    /// already-authorized records cross into the sandbox. Writes
    /// stay on the separate proposal path.
    pub fn run_code_mode_recipe(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        recipe: &str,
        limits: &crate::code_mode::SandboxLimits,
        cancel: &crate::hosted_isolation::CancellationFlag,
    ) -> Result<crate::code_mode::CodeModeRun, crate::code_mode::CodeModeError> {
        let result = self.run_code_mode_recipe_inner(context, scope, recipe, limits, cancel);
        if let Some(sink) = &self.code_mode_audit {
            let outcome = match &result {
                Ok(_) => "succeeded",
                Err(crate::code_mode::CodeModeError::ExecutorUnavailable) => {
                    "executor_unavailable"
                }
                Err(crate::code_mode::CodeModeError::InvalidRecipe) => "invalid_recipe",
                Err(crate::code_mode::CodeModeError::OutputNotJson) => "output_not_json",
                Err(crate::code_mode::CodeModeError::Hosted(_)) => "hosted_error",
                Err(crate::code_mode::CodeModeError::Sandbox(error)) => {
                    match error {
                        crate::code_mode::SandboxError::ExecutorUnavailable => {
                            "executor_unavailable"
                        }
                        crate::code_mode::SandboxError::InvalidRecipe => "invalid_recipe",
                        crate::code_mode::SandboxError::InputTooLarge => "input_too_large",
                        crate::code_mode::SandboxError::OutputTooLarge => "output_too_large",
                        crate::code_mode::SandboxError::WallTimeExceeded => {
                            "wall_time_exceeded"
                        }
                        crate::code_mode::SandboxError::Cancelled => "cancelled",
                        crate::code_mode::SandboxError::SpawnFailed => "spawn_failed",
                        crate::code_mode::SandboxError::ExecutionFailed => {
                            "execution_failed"
                        }
                        crate::code_mode::SandboxError::QuotaExceeded => "quota_exceeded",
                    }
                }
            };
            let source = hodei_boards_core::SourceId::new(scope.source_hrn().resource_path()).ok();
            let mut record = crate::audit::AuditRecord::new(
                "code_mode.run",
                context,
                source,
                outcome,
            );
            record.operation_key = Some(format!(
                "recipe-sha256:{}",
                hodei_boards_core::evidence::sha256_hex(recipe.as_bytes())
            ));
            sink.record(record);
        }
        result
    }

    fn run_code_mode_recipe_inner(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        recipe: &str,
        limits: &crate::code_mode::SandboxLimits,
        cancel: &crate::hosted_isolation::CancellationFlag,
    ) -> Result<crate::code_mode::CodeModeRun, crate::code_mode::CodeModeError> {
        // HDB-307 AC5: the bound is enforced here, at the service
        // seam, before any corpus load or executor spawn. Excess
        // is a typed quota rejection, never an unbounded queue.
        let _permit = self
            .code_mode_limiter
            .try_acquire()
            .ok_or(crate::code_mode::CodeModeError::Sandbox(
                crate::code_mode::SandboxError::QuotaExceeded,
            ))?;
        let Some(executor) = self.code_mode_executor.as_deref() else {
            return Err(crate::code_mode::CodeModeError::ExecutorUnavailable);
        };
        if !executor.available() {
            return Err(crate::code_mode::CodeModeError::ExecutorUnavailable);
        }
        let corpus = self.load(scope)?;
        crate::code_mode::run_recipe(
            &self.authorizer,
            context,
            scope,
            &corpus,
            Some(executor),
            recipe,
            limits,
            cancel,
        )
    }

    /// Configured project root for a trusted scope, when the
    /// composed loader is bound to a filesystem checkout.
    #[must_use]
    pub fn project_root(&self, scope: &TrustedScope) -> Option<std::path::PathBuf> {
        self.loader.project_root(scope)
    }

    /// Shared evaluator handle (for gates built on the same revision).
    #[must_use]
    pub fn authorizer(&self) -> Arc<HostedAuthorizer> {
        Arc::clone(&self.authorizer)
    }

    /// Shared event log handle.
    #[must_use]
    pub fn events(&self) -> Arc<EventLog> {
        Arc::clone(&self.events)
    }

    /// Shared query cache handle.
    #[must_use]
    pub fn cache(&self) -> Arc<HostedQueryCache> {
        Arc::clone(&self.cache)
    }

    /// Effective-bundle diagnostic (no policy content).
    #[must_use]
    pub fn diagnostic(&self) -> BundleDiagnostic {
        self.authorizer.diagnostic()
    }

    /// Publishes a new effective bundle: swaps the evaluator revision
    /// and purges every cache entry bound to an older revision.
    /// Subscriptions and cursors bound to the old revision stop
    /// validating on their next use.
    pub fn publish(&self, next: EffectiveBundle) -> BundleDiagnostic {
        let diagnostic = self.authorizer.publish(next);
        self.cache
            .purge_except_revision(&diagnostic.revision.clone());
        diagnostic
    }

    /// Resolves the trusted scope of a source HRN for this principal.
    /// The registry compares accounts before any lookup; a project
    /// binding, when registered, comes from the same trusted store.
    pub fn scope_for_source(
        &self,
        context: &VerifiedContext,
        source_hrn: &Hrn,
    ) -> Result<TrustedScope, HostedError> {
        let source = self.registry.select_source_hrn(context, source_hrn)?;
        let project_hrn = self
            .registry
            .find_project_hrn_for_source(context, source.source_id())
            .ok()
            .flatten();
        TrustedScope::new(
            context.account().as_str(),
            project_hrn,
            source.hrn().clone(),
        )
    }

    /// Trusted scopes of every source registered in this account.
    /// Used by single-task views, whose route names no source.
    pub fn scope_for_source_list(
        &self,
        context: &VerifiedContext,
    ) -> Result<Vec<TrustedScope>, HostedError> {
        let sources = self.registry.list_sources(context)?;
        let mut scopes = Vec::with_capacity(sources.len());
        for source in sources {
            let project_hrn = self
                .registry
                .find_project_hrn_for_source(context, source.source_id())
                .ok()
                .flatten();
            scopes.push(TrustedScope::new(
                context.account().as_str(),
                project_hrn,
                source.hrn().clone(),
            )?);
        }
        Ok(scopes)
    }

    /// Resolves the trusted scope of a project selection.
    pub fn scope_for_project(
        &self,
        context: &VerifiedContext,
        project_hrn: &Hrn,
    ) -> Result<TrustedScope, HostedError> {
        let selection = self.registry.select_project(context, project_hrn)?;
        Ok(TrustedScope::from_selection(&selection))
    }

    fn load(&self, scope: &TrustedScope) -> Result<HostedCorpus, HostedError> {
        self.loader.load_corpus(scope)
    }

    /// Configuration of the scoped corpus (HDB-362): the parity
    /// queries rank statuses and detect the terminal status from
    /// the same config the corpus was loaded with.
    pub fn corpus_config(
        &self,
        scope: &TrustedScope,
    ) -> Result<hodei_boards_backlog::config::BacklogConfig, HostedError> {
        Ok(self.load(scope)?.config)
    }

    /// Visible tasks with hosted readiness, or `NotFound` when the
    /// source itself does not belong to the principal's account.
    pub fn list_tasks(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
    ) -> Result<Vec<(Task, HostedReadiness)>, HostedError> {
        let corpus = self.load(scope)?;
        let filtered = filter_owned(&self.authorizer, context, scope, &corpus);
        Ok(filtered
            .tasks
            .iter()
            .map(|task| {
                let readiness = hosted_readiness(task, &filtered.tasks, &corpus.config);
                (task.clone(), readiness)
            })
            .collect())
    }

    /// One visible task by identifier. Withheld-before-absent: an
    /// invisible task returns the same `NotFound` as a missing one.
    pub fn get_task(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
    ) -> Result<Task, HostedError> {
        if !self.authorizer.can_read_task(context, scope, task_id) {
            return Err(HostedError::NotFound);
        }
        let corpus = self.load(scope)?;
        corpus
            .tasks
            .into_iter()
            .find(|task| task::task_ids_equal(&task.id, task_id, "task"))
            .ok_or(HostedError::NotFound)
    }

    /// Shared eligibility explanation (HDB-29) over the filtered
    /// visible corpus. An invisible task is `NotFound`, exactly like
    /// `get_task`; hidden dependencies are counted, never named.
    pub async fn explain_task_eligibility(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        now_unix: i64,
        current_revision: Option<String>,
    ) -> Result<
        hodei_boards_backlog::claims::EligibilityReport,
        crate::hosted_claims::HostedClaimError,
    > {
        use crate::hosted_claims::{HostedClaimError, HostedClaimService};
        if !self.authorizer.can_read_task(context, scope, task_id) {
            return Err(HostedClaimError::NotFound);
        }
        let corpus = self.load(scope).map_err(HostedClaimError::Hosted)?;
        let filtered = filter_owned(&self.authorizer, context, scope, &corpus);
        let prefix = corpus
            .config
            .task_prefix
            .clone()
            .unwrap_or_else(|| "task".to_string());
        let Some(task) = filtered
            .tasks
            .iter()
            .find(|candidate| task::task_ids_equal(task_id, &candidate.id, &prefix))
        else {
            return Err(HostedClaimError::NotFound);
        };
        match &self.claims {
            Some(claims) => {
                claims
                    .explain_eligibility(
                        context,
                        scope,
                        task,
                        &filtered.tasks,
                        &corpus.config,
                        now_unix,
                        current_revision,
                    )
                    .await
            }
            None => {
                let authorization = if self.authorizer.can_write_task(context, scope, &task.id) {
                    hodei_boards_backlog::claims::AuthorizationVerdict::Allowed
                } else {
                    hodei_boards_backlog::claims::AuthorizationVerdict::Denied
                };
                HostedClaimService::explain_without_service(
                    context,
                    task,
                    &filtered.tasks,
                    &corpus.config,
                    authorization,
                    now_unix,
                    current_revision,
                )
            }
        }
    }

    /// Bounded semantic explanation (HDB-37 / SEM-01) over the
    /// filtered visible corpus: composes the shared eligibility
    /// report above and the same confined evidence store the
    /// hosted evidence list reads. An invisible task is
    /// `NotFound`, exactly like `get_task`; hidden dependencies
    /// are counted, never named; a missing claim service or an
    /// unreadable evidence store becomes an explicit `unknown`
    /// section in the DTO instead of an invented absence.
    pub async fn explain_task_semantic(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        budget: crate::semantic_query::SemanticBudgetRequest,
        now_unix: i64,
        current_revision: Option<String>,
    ) -> Result<crate::semantic_query::SemanticExplanation, crate::hosted_claims::HostedClaimError>
    {
        use crate::hosted_claims::HostedClaimError;
        if !self.authorizer.can_read_task(context, scope, task_id) {
            return Err(HostedClaimError::NotFound);
        }
        let corpus = self.load(scope).map_err(HostedClaimError::Hosted)?;
        let filtered = filter_owned(&self.authorizer, context, scope, &corpus);
        let prefix = corpus
            .config
            .task_prefix
            .clone()
            .unwrap_or_else(|| "task".to_string());
        let Some(task) = filtered
            .tasks
            .iter()
            .find(|candidate| task::task_ids_equal(task_id, &candidate.id, &prefix))
        else {
            return Err(HostedClaimError::NotFound);
        };
        let task = task.clone();
        let revision =
            current_revision.or_else(|| hodei_boards_backlog::claims::task_revision(&task));
        let eligibility = match self
            .explain_task_eligibility(context, scope, &task.id, now_unix, revision.clone())
            .await
        {
            Ok(report) => Ok(report),
            Err(HostedClaimError::Storage) => Err("claim-store-unavailable".to_string()),
            Err(error) => return Err(error),
        };
        let evidence = match crate::semantic_query::backlog_path_for_task(&task) {
            Some(backlog_path) => {
                let store =
                    hodei_boards_backlog::evidence::FileEvidenceStore::new(backlog_path.clone());
                match store.load(&task.id) {
                    Ok(records) => {
                        let artifact_root = backlog_path
                            .parent()
                            .map_or_else(|| backlog_path.clone(), std::path::Path::to_path_buf);
                        Ok(crate::semantic_query::EvidenceBundle {
                            report: hodei_boards_backlog::evidence::report_with(
                                &task,
                                &records,
                                &artifact_root,
                            ),
                            artifact_root,
                        })
                    }
                    Err(_error) => Err("evidence-store-unavailable".to_string()),
                }
            }
            None => Err("evidence-store-unavailable".to_string()),
        };
        Ok(crate::semantic_query::build_semantic_explanation(
            crate::semantic_query::SemanticParts {
                task: &task,
                visible_tasks: &filtered.tasks,
                config: &corpus.config,
                task_revision: revision,
                eligibility,
                evidence,
                eligibility_source: "hosted-claims".to_string(),
                evidence_source: "hosted-evidence-store".to_string(),
                budget,
            },
        ))
    }

    /// Hosted claim passthrough (HDB-29). Without a composed claim
    /// service this fails closed with `Storage`.
    pub async fn claim_task(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        lease_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<hodei_boards_core::ClaimRecord, crate::hosted_claims::HostedClaimError> {
        let claims = self
            .claims
            .clone()
            .ok_or(crate::hosted_claims::HostedClaimError::Storage)?;
        claims
            .claim(
                context,
                scope,
                task_id,
                lease_ttl_secs,
                now_unix,
                None,
                None,
            )
            .await
    }

    /// Hosted renew passthrough (HDB-29); fails closed uncomposed.
    pub async fn renew_task(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        token: &hodei_boards_core::ClaimToken,
        lease_ttl_secs: i64,
        now_unix: i64,
    ) -> Result<hodei_boards_core::ClaimRecord, crate::hosted_claims::HostedClaimError> {
        let claims = self
            .claims
            .clone()
            .ok_or(crate::hosted_claims::HostedClaimError::Storage)?;
        claims
            .renew(context, scope, task_id, token, lease_ttl_secs, now_unix)
            .await
    }

    /// Hosted batch-renew passthrough; fails closed uncomposed.
    /// Per-reservation refusals ride inside the report, never as
    /// a whole-operation error.
    pub async fn renew_batch_task(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        requests: &[crate::hosted_claims::BatchRenewalRequest],
        lease_ttl_secs: i64,
        server_now_unix: i64,
    ) -> Result<crate::hosted_claims::BatchRenewalReport, crate::hosted_claims::HostedClaimError>
    {
        let claims = self
            .claims
            .clone()
            .ok_or(crate::hosted_claims::HostedClaimError::Storage)?;
        Ok(claims
            .renew_batch(context, scope, requests, lease_ttl_secs, server_now_unix)
            .await)
    }

    /// Hosted release passthrough (HDB-29); fails closed uncomposed.
    pub async fn release_task(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
        token: &hodei_boards_core::ClaimToken,
    ) -> Result<hodei_boards_core::ClaimRecord, crate::hosted_claims::HostedClaimError> {
        let claims = self
            .claims
            .clone()
            .ok_or(crate::hosted_claims::HostedClaimError::Storage)?;
        claims.release(context, scope, task_id, token).await
    }

    /// Visible documents of the trusted corpus, filtered before
    /// any serialization (used to scrub `documentation` entries).
    pub fn list_documents(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
    ) -> Result<Vec<Document>, HostedError> {
        let corpus = self.load(scope)?;
        let filtered = filter_owned(&self.authorizer, context, scope, &corpus);
        Ok(filtered.documents)
    }

    /// Authorized search over the trusted corpus.
    pub fn search(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        query: &str,
        types: SearchTypes,
        filters: &TaskFilterOptions,
        limit: Option<usize>,
    ) -> Result<Vec<HostedSearchHit>, HostedError> {
        let corpus = self.load(scope)?;
        Ok(hosted_search(
            &self.authorizer,
            context,
            scope,
            &corpus,
            query,
            types,
            filters,
            limit,
        ))
    }

    /// Counts/facets over the filtered corpus.
    pub fn counts(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
    ) -> Result<HostedCounts, HostedError> {
        let corpus = self.load(scope)?;
        Ok(hosted_counts(&self.authorizer, context, scope, &corpus))
    }

    /// Export requires a project context for config/milestones; the
    /// project is bound by the caller from the trusted scope root.
    pub fn export(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        project: &ProjectContext,
        corpus: &HostedCorpus,
    ) -> HostedExport {
        hosted_export(&self.authorizer, context, scope, project, corpus)
    }

    /// Loads the corpus for export callers that hold no loader result.
    pub fn load_for_export(&self, scope: &TrustedScope) -> Result<HostedCorpus, HostedError> {
        self.load(scope)
    }

    /// Replays events after an opaque cursor under the current
    /// effective revision.
    pub fn replay(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        cursor: Option<&str>,
    ) -> Result<(Vec<HostedEvent>, String), HostedError> {
        replay_events(
            &self.authorizer,
            context,
            scope,
            &self.events,
            &self.cursor_secret,
            cursor,
        )
    }

    /// Issues a cursor at the current log tail for this principal.
    #[must_use]
    pub fn issue_cursor_at_tail(&self, context: &VerifiedContext) -> String {
        issue_cursor(
            &self.cursor_secret,
            context,
            &self.authorizer.revision(),
            self.events.len(),
        )
    }

    /// Opens a subscription bound to the current effective revision.
    #[must_use]
    pub fn subscribe(&self, context: &VerifiedContext, scope: &TrustedScope) -> HostedSubscription {
        HostedSubscription::new(&self.authorizer, context, scope)
    }
}

/// Gate for the local compat API (`interfaces::local_api`) when it is
/// served under the hosted profile. It carries the same evaluator and
/// trusted scope as [`HostedQueryService`]; the compat router stays
/// byte-identical in the local profile because the gate is `None`.
pub struct HostedGate {
    authenticator: Arc<dyn hodei_authz::PrincipalAuthenticator>,
    authorizer: Arc<HostedAuthorizer>,
    scope: TrustedScope,
    claims: Option<Arc<crate::hosted_claims::HostedClaimService>>,
    /// HDB-33 (HST-05) per-tenant quotas. Defaults are generous, so
    /// existing compositions keep their behaviour until a caller
    /// overrides them with [`HostedGate::with_limits`].
    quotas: Arc<crate::hosted_isolation::TenantQuota>,
    /// Optional audit sink for hosted denials (quota, traversal,
    /// callback and cancellation outcomes). `None` keeps the
    /// previous silent-denial composition.
    audit_sink: Option<Arc<dyn crate::audit::AuditSink>>,
}

impl HostedGate {
    /// Builds a gate over an authenticator, the shared evaluator and
    /// a trusted scope captured at composition time.
    #[must_use]
    pub fn new(
        authenticator: Arc<dyn hodei_authz::PrincipalAuthenticator>,
        authorizer: Arc<HostedAuthorizer>,
        scope: TrustedScope,
    ) -> Self {
        Self {
            authenticator,
            authorizer,
            scope,
            claims: None,
            quotas: Arc::new(crate::hosted_isolation::TenantQuota::new(
                crate::hosted_isolation::HostedLimits::default(),
            )),
            audit_sink: None,
        }
    }

    /// Overrides the per-tenant hosted limits (HDB-33). Counts
    /// already charged under previous limits are discarded.
    #[must_use]
    pub fn with_limits(mut self, limits: crate::hosted_isolation::HostedLimits) -> Self {
        self.quotas = Arc::new(crate::hosted_isolation::TenantQuota::new(limits));
        self
    }

    /// Attaches the audit sink that receives hosted denial records
    /// (actor, operation, source, policy revision and outcome; no
    /// credentials or payloads).
    #[must_use]
    pub fn with_audit_sink(mut self, sink: Arc<dyn crate::audit::AuditSink>) -> Self {
        self.audit_sink = Some(sink);
        self
    }

    /// Per-tenant quota accounting of this gate.
    #[must_use]
    pub fn quotas(&self) -> &Arc<crate::hosted_isolation::TenantQuota> {
        &self.quotas
    }

    /// Limits currently enforced by this gate.
    #[must_use]
    pub fn limits(&self) -> &crate::hosted_isolation::HostedLimits {
        self.quotas.limits()
    }

    /// Admits one hosted request for the verified tenant, holding
    /// its concurrency slot until the permit drops (completion or
    /// cancellation). Tenant is the verified account, never a
    /// client-supplied value.
    pub fn try_acquire_request(
        &self,
        context: &VerifiedContext,
        payload_len: Option<u64>,
    ) -> Result<crate::hosted_isolation::RequestPermit, crate::hosted_isolation::QuotaError> {
        self.quotas
            .try_acquire(context.account().as_str(), payload_len)
    }

    /// Charges one indexing operation to the verified tenant.
    pub fn charge_indexing(
        &self,
        context: &VerifiedContext,
        files: usize,
        bytes: u64,
    ) -> Result<(), crate::hosted_isolation::QuotaError> {
        self.quotas
            .charge_indexing(context.account().as_str(), files, bytes)
    }

    /// Records one hosted outcome (denial, quota, traversal,
    /// callback refusal or cancellation) when an audit sink is
    /// composed. Actor/tenant come from the verified context;
    /// action and outcome are sanitized tokens; the source and
    /// current policy revision link the event. No-op without a
    /// sink, so local and default hosted compositions are intact.
    pub fn audit_event(&self, context: Option<&VerifiedContext>, action: &str, outcome: &str) {
        let Some(sink) = &self.audit_sink else {
            return;
        };
        let source = hodei_boards_core::SourceId::new(self.scope.source_hrn().resource_path()).ok();
        sink.record(crate::audit::denial_record(
            action,
            context,
            self.scope.account(),
            source,
            outcome,
            Some(self.revision()),
        ));
    }

    /// Attaches the hosted claim service (HDB-29). Without one the
    /// gated compat API reports claim state `unknown` and refuses
    /// hosted claims instead of falling back to the file provider.
    #[must_use]
    pub fn with_claims(mut self, claims: Arc<crate::hosted_claims::HostedClaimService>) -> Self {
        self.claims = Some(claims);
        self
    }

    /// Attached hosted claim service, when composed.
    #[must_use]
    pub fn claims(&self) -> Option<Arc<crate::hosted_claims::HostedClaimService>> {
        self.claims.clone()
    }

    /// Trusted scope this gate protects.
    #[must_use]
    pub fn scope(&self) -> &TrustedScope {
        &self.scope
    }

    /// Shared evaluator.
    #[must_use]
    pub fn authorizer(&self) -> Arc<HostedAuthorizer> {
        Arc::clone(&self.authorizer)
    }

    /// Effective revision currently enforced.
    #[must_use]
    pub fn revision(&self) -> String {
        self.authorizer.revision()
    }

    /// Authenticates a bearer token into a verified context.
    pub async fn authenticate(
        &self,
        token: &str,
    ) -> Result<VerifiedContext, hodei_authz::AuthenticationError> {
        let principal = hodei_authz::verify_principal(
            self.authenticator.as_ref(),
            &hodei_authz::Credentials::bearer(token),
        )
        .await?;
        Ok(VerifiedContext::from_principal(principal))
    }

    /// Whether the context belongs to the gated account.
    #[must_use]
    pub fn account_matches(&self, context: &VerifiedContext) -> bool {
        context.account().as_str() == self.scope.account()
    }

    /// Decides one action over an HRN inside the gated scope.
    #[must_use]
    pub fn can(&self, context: &VerifiedContext, action: &str, hrn: &Hrn) -> bool {
        self.authorizer.can(context, action, &self.scope, hrn)
    }

    /// Whether the principal may read one task inside the gate.
    #[must_use]
    pub fn can_read_task(&self, context: &VerifiedContext, task_id: &str) -> bool {
        self.authorizer.can_read_task(context, &self.scope, task_id)
    }

    /// Whether the principal may write one task inside the gate.
    /// Batch compat writes decide per record through the same
    /// evaluator (HDB-27 reopening criterion 3); a source-level
    /// write permit alone never mutates a withheld record.
    #[must_use]
    pub fn can_write_task(&self, context: &VerifiedContext, task_id: &str) -> bool {
        self.authorizer
            .can_write_task(context, &self.scope, task_id)
    }

    /// Whether the principal may read one document inside the gate.
    #[must_use]
    pub fn can_read_document(&self, context: &VerifiedContext, document: &Document) -> bool {
        self.authorizer
            .can_read_document(context, &self.scope, document)
    }

    /// Whether the principal may write one document inside the gate.
    #[must_use]
    pub fn can_write_document(&self, context: &VerifiedContext, document: &Document) -> bool {
        self.authorizer
            .can_write_document(context, &self.scope, document)
    }

    /// Whether the principal may write one decision inside the gate.
    #[must_use]
    pub fn can_write_decision(
        &self,
        context: &VerifiedContext,
        decision: &hodei_boards_backlog::decisions::Decision,
    ) -> bool {
        self.authorizer
            .can_write_decision(context, &self.scope, decision)
    }

    /// Whether the principal may read the gated source.
    #[must_use]
    pub fn can_read_source(&self, context: &VerifiedContext) -> bool {
        self.authorizer.can_read_source(context, &self.scope)
    }

    /// Whether the principal may write through the gated source.
    #[must_use]
    pub fn can_write_source(&self, context: &VerifiedContext) -> bool {
        self.authorizer.can_write_source(context, &self.scope)
    }

    /// Filters tasks to the visible subset (cloned).
    #[must_use]
    pub fn visible_tasks(&self, context: &VerifiedContext, tasks: &[Task]) -> Vec<Task> {
        visible_tasks(&self.authorizer, context, &self.scope, tasks)
    }

    /// Filters documents to the visible subset (cloned).
    #[must_use]
    pub fn visible_documents(
        &self,
        context: &VerifiedContext,
        documents: &[Document],
    ) -> Vec<Document> {
        visible_documents(&self.authorizer, context, &self.scope, documents)
    }

    /// Filters decisions to the visible subset (cloned).
    #[must_use]
    pub fn visible_decisions(
        &self,
        context: &VerifiedContext,
        decisions: &[Decision],
    ) -> Vec<Decision> {
        visible_decisions(&self.authorizer, context, &self.scope, decisions)
    }

    /// Opens a subscription bound to the gate's current revision.
    #[must_use]
    pub fn subscribe(&self, context: &VerifiedContext) -> HostedSubscription {
        HostedSubscription::new(&self.authorizer, context, &self.scope)
    }

    /// Revalidates a subscription against the live revision.
    #[must_use]
    pub fn subscription_allows(
        &self,
        subscription: &HostedSubscription,
        context: &VerifiedContext,
    ) -> bool {
        subscription.allows(&self.authorizer, context, &self.scope)
    }
}
