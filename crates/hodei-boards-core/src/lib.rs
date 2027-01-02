//! Pure domain model and rules for Hodei Boards.
//!
//! This crate owns work-item concepts and their invariants. It must not
//! depend on SQL, HTTP, Git, or authorization evaluators: adapters in the
//! sibling crates translate external formats into these types.

#![forbid(unsafe_code)]

pub mod claims;
pub mod compat;
pub mod context;
pub mod dossier;
pub mod evidence;
pub mod execution;
pub mod experience;
pub mod extension;
pub mod fabric;
pub mod federation;
/// GitHub Issues interop mapping, planning and link state (HDB-377).
pub mod interop_github;
pub mod merge;
pub mod planning;
pub mod portfolio;
pub mod proposal;
pub mod registry;
pub mod review;
pub mod sync_policy;
pub mod work_item;

pub use claims::{
    authorize_operation, bind_claim_to_session, check_confirmation,
    check_confirmation_with_session, check_quota, decide_claim, decide_release, decide_renew,
    decide_renew_with_session, is_claim_provider, is_principal_kind, order_waiting_candidates,
    provider_supports_verified_delegation, quota_admission, replace_executor_session,
    replace_executor_session_authorized, verify_delegation, verify_delegation_current,
    with_unresolved, Assignment, ClaimError, ClaimQuotaPolicy, ClaimRecord, ClaimRequest,
    ClaimToken, DelegationAuditRecord, DelegationGrant, OperationAuthorization, QuotaAdmission,
    QuotaBucket, VerifiedPrincipal, WaitingCandidate, WorkSession, MAX_CLAIM_QUOTA,
    PRINCIPAL_LOCAL, PRINCIPAL_SERVICE_ACCOUNT, PRINCIPAL_USER, PROVIDER_COMPATIBLE_FILE,
    PROVIDER_HOSTED_SQL,
};
pub use context::{
    approx_tokens_for_bytes, build_bootstrap, build_capsule, context_hrn, AgentBootstrap,
    BootstrapBuildError, BootstrapCatalogVersion, BootstrapCheckout, BootstrapConfiguration,
    BootstrapErrorDocument, BootstrapInput, BootstrapPermission, BootstrapProvenance,
    BootstrapScope, BootstrapTaskReference, BudgetInsufficient, CheckpointRejection,
    ContextAuthority, ContextBlocker, ContextBlockers, ContextBudgetReport, ContextBuildError,
    ContextBuildOptions, ContextCapsule, ContextCheckpoint, ContextCitation, ContextCriterion,
    ContextDelta, ContextDependency, ContextErrorDocument, ContextEvidence, ContextEvidenceRef,
    ContextHandoff, ContextIdentity, ContextManifest, ContextOmission, ContextProvenance,
    ContextResource, ContextResources, ContextRevisionEntry, ContextScope, ContextSizeComparison,
    ContextSnapshot, ContextSource, ContextSourceRevisions, ContextTaskData, CriteriaDelta,
    CriterionModification, CriterionMove, DependencyChange, DependencyDelta, EvidenceDelta,
    SkillCandidate, SkillReference, SkillStatus, TrustClass, APPROX_BYTES_PER_TOKEN,
    AUTHORIZATION_BOUNDARY, BOOTSTRAP_ERROR_SCHEMA_VERSION, BOOTSTRAP_SCHEMA_VERSION,
    BUDGET_COUNTER, BUDGET_UNIT, CONTEXT_CHECKPOINT_SCHEMA_VERSION, CONTEXT_ERROR_SCHEMA_VERSION,
    CONTEXT_SCHEMA_VERSION, DEFAULT_BUDGET_BYTES, DEFAULT_CHECKPOINT_MAX_AGE_SECS,
    EMBEDDED_INSTRUCTION_POLICY,
};
pub use dossier::{
    apply_operation_batch_plan, assess_adoption, build_dossier, build_field_history,
    build_transfer_briefing, build_transfer_resume, classify_resume_mode, dossier_intervention_id,
    external_finding_reference_id, parse_pre_push_refs, plan_operation_batch, push_attempt_id,
    recoverable_draft_digest, requested_push_publication, restore_recoverable_draft,
    save_recoverable_draft, transition_push_ref, AdoptionAssessment, CostAccessInput, CostMetric,
    CostSourceAccess, CostSum, DossierCandidate, DossierCapsuleRef, DossierChronologyEntry,
    DossierClaimRef, DossierControl, DossierCoverage, DossierCriterion, DossierCriterionInput,
    DossierDecisionInput, DossierDecisionRef, DossierExecutionInput, DossierExternalFinding,
    DossierGap, DossierHandoff, DossierInput, DossierIntervention, DossierNativeCriterion,
    DossierNativePlane, DossierObservedExecution, DossierObservedPlane, DossierObservedReceipt,
    DossierQuestionInput, DossierQuestionRef, DossierReceiptInput, DossierReviewDecision,
    DossierSourceRef, DossierTaskInput, DossierView, DraftRestore, EvidenceCost, ExecutionCost,
    ExecutionCostEntry, ExternalFindingInput, FieldHistory, FieldProvenanceEntry, HistoryError,
    HistoryOperationInput, MissingDependency, OperationBatchPlan, OperationJournalCost,
    OperationalCost, PendingOperationInput, PushEvidence, PushPublication, PushRefPublication,
    PushRefRequest, PushRefState, PushRefsParse, RecoverableDraft, TransferBriefing,
    TransferCheckpointRef, TransferFailedTest, TransferObjective, TransferOpenQuestion,
    TransferReservation, TransferResume, TransferUnfulfilledCriterion, WorkExperienceCost,
    ADOPTION_HOLDER_CONFIRMED, ADOPTION_NOT_REQUESTED, ADOPTION_REFUSED,
    BATCH_BLOCKED_DEPENDENCY_CYCLE, BATCH_BLOCKED_MISSING_DEPENDENCY, BATCH_READY,
    CONTROL_AVAILABLE, CONTROL_BLOCKED_UNKNOWN, CONTROL_UNAVAILABLE, COST_ABSENT, COST_KNOWN,
    COST_NOT_VISIBLE, COST_UNKNOWN, DOSSIER_SCHEMA_VERSION, DRAFT_RESTORE_CLEAN,
    DRAFT_RESTORE_CONFLICTS, DRAFT_RESTORE_REBASED, FINDING_RESOLUTION_EXTERNAL,
    FINDING_RESOLUTION_INTERNAL, HISTORY_ABSENT, HISTORY_NOT_VISIBLE, HISTORY_PRESENT,
    HISTORY_SCHEMA_VERSION, INTERVENTION_CONFLICT, INTERVENTION_EVIDENCE_PENDING,
    INTERVENTION_EVIDENCE_STALE, INTERVENTION_QUESTION_OPEN, INTERVENTION_UNKNOWN_RESULT,
    NATIVE_COMPLETED, NATIVE_PENDING, NATIVE_UNCONFIGURED, OPERATION_BATCH_SCHEMA_VERSION,
    PHASE_ACKNOWLEDGED, PHASE_OBSERVED_RESULT, PHASE_REGISTERED, PHASE_REJECTED,
    PHASE_UNKNOWN_RESULT, PUSH_CONFIRMED_BY_MERGE, PUSH_CONFIRMED_BY_PROVIDER_EVENT,
    PUSH_CONFIRMED_BY_REMOTE_REFERENCE, PUSH_PUBLICATION_SCHEMA_VERSION,
    RECOVERABLE_DRAFT_SCHEMA_VERSION, RESUME_MODE_DELTA, RESUME_MODE_FULL, RESUME_MODE_RESYNC_FULL,
    RESUME_MODE_UNKNOWN, TRANSFER_SCHEMA_VERSION,
};
pub use evidence::{
    acceptance_confirmation, build_report, build_report_with_freshness,
    build_report_with_freshness_and_rewrites, criterion_identity, derive_support_state,
    derive_support_state_with_freshness, derive_support_state_with_freshness_and_rewrites,
    evidence_rewrite_status, is_sha256_hex, normalize_criterion_text, parse_post_rewrite_pairs,
    rewrite_terminal, sha256_hex, superseded_by, support_freshness, validate_references,
    AcceptanceConfirmation, AcceptanceView, ArtifactState, CriterionGroup, CurrentCriterion,
    EvaluationVerdict, EvidenceError, EvidenceExport, EvidenceRecord, EvidenceReport,
    EvidenceRewriteStatus, ExecutionResult, FreshnessRequirement, KnowledgeClass, RecordKind,
    RecordOrigin, RewritePair, RewritePairsParse, RunTermination, SupportDerivedState,
    SupportFreshness, SupportView, EVIDENCE_SCHEMA_VERSION,
};
pub use execution::{
    derive_delivery_state, evaluate_receipt, latest_result_receipt, ConsumedRequest,
    CriterionBinding, CurrentBinding, DeliveryState, ExecutionError, ExecutionLimits,
    ExecutionReceipt, ExecutionRequest, ExecutionRoute, ReceiptKind, ReceiptRejectionCode,
    ReceiptVerdict, ReferenceExecutor, RunRef, WorkOrderRef, EXECUTION_ACTION,
    EXECUTION_RECEIPT_SCHEMA_VERSION, EXECUTION_SCHEMA_VERSION, MAX_DELIVERIES_CAP,
    MAX_RECEIPT_SEQUENCE, REFERENCE_RUNTIME, WORK_ORDER_AUTHORITY, WORK_ORDER_SPEC_EXCHANGE_NAME,
};
pub use experience::{
    build_my_work, build_parallel_work, claim_role_view, execute_saved_query,
    lane_accessible_label, normalize_principal, open_parallel_detail, parallel_lane_by_id,
    parallel_stable_key, parse_parallel_stable_key, project_work_item, refresh_parallel_lane,
    AgentExecutionRef, BoardsDeliveryView, ClaimRoleView, DeepLink, DeepLinkError, ExperienceScope,
    FocusList, GitDeliveryView, GitRefView, NavState, PanelMeta, ParallelTaskView,
    ParallelWorkView, ProjectLaneInput, ProjectLaneView, SavedQuery, ShellState,
    TaskWorkContextView, WorkFilter, WorkItemView, WorkTaskInput, BOARDS_CONFLICT,
    BOARDS_NOT_RECORDED, BOARDS_PENDING, BOARDS_SYNCED, BOARDS_UNKNOWN, DEEP_LINK_SCHEME,
    EXPERIENCE_SCHEMA_VERSION, GIT_CONFIRMED, GIT_INTEGRATED, GIT_NOT_RECORDED, GIT_REJECTED,
    GIT_REQUESTED, GIT_UNKNOWN, PLANNING_STATE_ABSENT, PLANNING_STATE_KNOWN,
    PLANNING_STATE_UNKNOWN_VERSION, PLANNING_STATE_UNPARSEABLE, SHELL_STATE_MAX_BYTES,
    SHELL_STATE_MAX_ENTRIES,
};
pub use extension::{
    ExtensionDocument, ExtensionError, ImportExportReport, LinkRelation, PlanningFields,
    TaskIdentity, TypedLink, BASELINE_FORMAT, EXTENSION_KEY, EXTENSION_NAMESPACE,
    EXTENSION_VERSION,
};
pub use fabric::{
    assess_publication, build_start_run_request, sequence_gaps, FabricAvailability,
    FabricCommandReply, FabricCoverageReport, FabricCursorLedger, FabricCustodyObject,
    FabricCustodySnapshot, FabricError, FabricExternalRef, FabricFactCausation, FabricFactEnvelope,
    FabricFactIdentity, FabricFactOrigin, FabricFactPage, FabricFactReadRefusal, FabricIdentity,
    FabricIdentityKind, FabricMapping, FabricMemberRef, FabricObserveReply, FabricPageIngestReport,
    FabricParameterValue, FabricProjectionFact, FabricPublicationRef, FabricReexecution,
    FabricRejection, FabricReportBundle, FabricReportMember, FabricReportOutcome,
    FabricReportPublished, FabricRunParameter, FabricRunStatusReply, FabricRunStatusSnapshot,
    FabricStartAuthorization, FabricStartRunRequest, FabricStartSpec, FabricStatusCoverage,
    FABRIC_MAPPING_SCHEMA_VERSION, FABRIC_PROTO_PATH, FABRIC_PROTO_REVISION, FABRIC_RUNTIME,
};
pub use federation::{
    build_status_view, check_blob_on_open, check_owner_revision, decide_fetch, index_decision,
    plan_index_refresh, plan_selective_clone, project_navigation, BlobOpenDecision, CoverageStatus,
    DeferredBlobRef, ExternalReference, FederationModelError, FetchDecision, FetchPage,
    GlobalWorkItemId, IndexDecision, IndexRefreshPlan, LocalIndexEntry, LocalTaskIndex,
    NavigationEntry, NavigationKind, ObservedBlob, ObservedIndexTask, ProviderFailure,
    ProviderStatus, RefCheck, RemoteEvent, RemoteEventKind, RevisionKind, SelectiveClonePlan,
    SelectiveTaskNode, SourceFreshness, SourceRevision, SyncCursor, SyncCursorKey, SyncState,
    SyncStatusView, LARGE_BLOB_THRESHOLD_BYTES, MAX_FETCH_CONTENT_LEN, MAX_SELECTIVE_DEPTH,
    MAX_SYNC_REF_LEN, REVISION_KIND_GIT_SHA, REVISION_KIND_PROVIDER_GENERATION,
};
pub use merge::{
    comment_identity, cyclic_dependencies, diff_fields, merge_tasks, merge_tasks_with_resolutions,
    DiffStatus, FieldConflict, FieldDiff, MergeChecklistItem, MergeComment, MergeConflictKind,
    MergeOutcome, MergeSide, MergeTask, FIELD_ACCEPTANCE_CRITERIA, FIELD_COMMENTS,
    FIELD_DEFINITION_OF_DONE, FIELD_TASK, MERGE_FIELDS, MERGE_SCHEMA_VERSION,
};
pub use planning::{
    add_dependency_link, build_dependency_flow_view, build_hierarchy_view, build_planning_view,
    complete_dependency_prerequisite, cyclic_task_ids, find_dependency_cycle, find_link_cycles,
    find_parent_cycle, flow_node_key, preview_bulk_iteration_change, BulkPreview,
    BulkPreviewEntry, DependencyEligibility, DependencyFlowNodeRef, DependencyFlowUpdate,
    DependencyFlowView, DependencyRef, FlowSourcePolicy, HierarchyView, LinkCycle, PlanningError,
    PlanningGroup, PlanningItem, PlanningView, ABSENT_PLANNING_DATA, FLOW_DEP_NOT_IN_SLICE,
    FLOW_DEP_RESOLVED_COMPLETED, FLOW_DEP_RESOLVED_NOT_COMPLETED, PLANNING_SCHEMA_VERSION,
};
pub use portfolio::{
    build_portfolio_view, open_portable_link, simulate_portfolio_assignment,
    AssignmentSimulationError, CollisionTask, FileCollisionWarning, GlobalReference,
    PortfolioAssignmentSimulation, PortfolioDependencyRef, PortfolioEntry, PortfolioError,
    PortfolioKey, PortfolioRevisionRef, PortfolioSourceCoverage, PortfolioSourceInput,
    PortfolioSourceState, PortfolioTaskInput, PortfolioUnlock, PortfolioView, SimulatedAssignment,
    TaskFileHint, UnassignedTask, WorkerAssignment, ABSENT_DURATION_DATA,
    ASSIGNMENT_SIMULATION_SCHEMA_VERSION, DEFAULT_MAX_SOURCE_AGE_SECS, DEP_NOT_IN_SLICE,
    DEP_RESOLVED_COMPLETED, DEP_RESOLVED_NOT_COMPLETED, DEP_UNKNOWN_SOURCE, DURATION_STATUS_KNOWN,
    DURATION_STATUS_UNKNOWN, ENTRY_BLOCKED, ENTRY_BLOCKED_UNKNOWN, ENTRY_COMPLETED, ENTRY_OPEN,
    ENTRY_UNKNOWN, FILE_ORIGIN_OBSERVED, FILE_ORIGIN_PREDICTED, PORTFOLIO_SCHEMA_VERSION,
    UNASSIGNED_BLOCKED, UNASSIGNED_COMPLETED, UNASSIGNED_UNKNOWN,
};
pub use proposal::{
    item_operation_id, mint_preview_token, observe_effect, preview_fingerprint, receipt_id,
    reconcile_pending, reuse_confirmed, validate_preview_token, validate_preview_token_for_review,
    BatchReceipt, ClaimSnapshot,
    ConflictView, EffectState, ItemReceipt, ObservedEffect, PreviewTargetBinding, ProposalBinding,
    ProposalError, Reconciliation, BASELINE_BATCH_CONTRACT, CHANGE_CAPABILITY, CODE_CLAIM_CHANGED,
    CODE_RECEIPT_MISSING_EVIDENCE, CODE_TASK_CHANGED, CODE_TOKEN_INVALID,
    CODE_TOKEN_NOT_TRANSFERABLE, PREVIEW_TOKEN_PREFIX,
};
pub use registry::{
    attach_to_bindings, binding_matches_remotes, canonical_repository_identity, clone_url,
    detach_from_bindings, plan_clone, preview_discoveries, projects_in_groups,
    repository_identity_matches, resolve_project_code_roots, same_repository_identity,
    AttachOutcome, AuthorityMode, AuthorityState, BacklogSource, BoardView, CanonicalLocation,
    CheckoutBinding, CloneAction, DiscoveryPreview, ObservedCheckout, PreviewClassification,
    PreviewEntry, Project, ProjectCodeResolution, ProjectGroup, RegistryError, RemoteAlias,
    Replica, RepositoryBinding, RepositorySubdirectory, ResolvedRepositoryRoot,
    SourceCapabilities, SourceId, TargetState, Workspace, HRN_BACKLOG_SOURCE_TYPE,
    HRN_BOARD_VIEW_TYPE, HRN_PROJECT_GROUP_TYPE, HRN_PROJECT_TYPE, HRN_REPOSITORY_TYPE,
    HRN_WORKSPACE_TYPE, REDACTED_USERINFO, REDACTED_USERINFO_TOKEN,
};
pub use review::{
    assess_freshness, build_package, build_show, check_open_allowed, check_verdict_allowed,
    render_package_markdown, valid_review_actor, verify_package, CriterionAnchor,
    FreshnessAssessment, FreshnessState, PackageChange, PackageConflict, PackageCriterion,
    PackageEvidence, PackageGap, PackageLimit, PackageQuestion, PackageReceipt, ReviewAnchor,
    ReviewError, ReviewPackage, ReviewPackageInput, ReviewSessionRecord, ReviewSessionState,
    ReviewSessionView, ReviewShow, ReviewVerdict, ReviewVerdictRecord, ReviewVerdictView,
    REVIEW_REASON_MAX_CHARS, REVIEW_SCHEMA_VERSION,
};
pub use sync_policy::{
    classify_sensitive, plan_sync_item, DecisionAuthority, SensitiveDecision, SourceSyncPolicy,
    SyncInvocation, SyncItemDisposition, SyncItemOutcome, SyncItemPlan, SyncMode, SyncPolicy,
    SyncPolicyError, SYNC_POLICY_SCHEMA_VERSION,
};
pub use work_item::{
    rewrite_structured_refs, AliasAssignment, AliasError, AliasState, HumanAlias,
    PendingAssignment, PublicationMap, RewriteReport, StableWorkItemId, TaskStructuredRefs,
    WorkItemRef, HRN_RESOURCE_TYPE, HRN_SERVICE, MAX_OPERATION_KEY_LEN,
};

/// Product name reported by the composed binary.
pub const PRODUCT_NAME: &str = "hodei-boards";

/// Returns the product name reported by the composed binary.
#[must_use]
pub const fn product_name() -> &'static str {
    PRODUCT_NAME
}
