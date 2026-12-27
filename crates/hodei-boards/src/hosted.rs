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

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::registry::ScopeSelection;
use cedar_policy::Entities;
use hodei_authz::cedar::CedarAuthorizer;
use hodei_authz::hrn_mapper::HrnCedarMapper;
use hodei_authz::{
    ActionId as AuthzActionId, AttributeValue, Attributes, AuthorizationOutcome,
    AuthorizationRequest, Authorizer, ResourceRef, VerifiedContext,
};
use hodei_boards_backlog::config::BacklogConfig;
use hodei_boards_backlog::decisions::Decision;
use hodei_boards_backlog::documents::Document;
use hodei_boards_backlog::locks::sha256_hex;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::search::document_key;
use hodei_boards_backlog::search::{
    search as fuse_search, SearchCorpus, SearchEntity, SearchMatch, SearchTypes, TaskFilterOptions,
};
use hodei_boards_backlog::task::{self, Task};
use hodei_boards_core::{HRN_BACKLOG_SOURCE_TYPE, HRN_PROJECT_TYPE, HRN_SERVICE};
use hodei_hrn::{ActionId as HrnActionId, Hrn};
use serde_json::{json, Map, Value};

use crate::authz::{
    ACTION_READ, ACTION_READ_PROJECT, ACTION_READ_SOURCE, ACTION_WRITE, ACTION_WRITE_PROJECT,
    ACTION_WRITE_SOURCE, DEFAULT_PARTITION, DEFAULT_REGION,
};
use crate::registry::RegistryService;

/// Cedar namespace of the Boards service.
pub const BOARDS_SERVICE: &str = "boards";

/// Version of the declared Boards authorization schema.
pub const SCHEMA_VERSION: &str = "boards-authz-1";

/// HRN resource type of a project (declared entity `Boards::Project`).
pub const ENTITY_PROJECT: &str = HRN_PROJECT_TYPE;
/// HRN resource type of a task source (declared entity `Boards::BacklogSource`).
pub const ENTITY_SOURCE: &str = HRN_BACKLOG_SOURCE_TYPE;
/// HRN resource type of a task; the declared "Task" entity is
/// `Boards::WorkItem` over the work-item HRN contract.
pub const ENTITY_TASK: &str = hodei_boards_core::HRN_RESOURCE_TYPE;
/// HRN resource type of a document record.
pub const ENTITY_DOCUMENT: &str = "Document";
/// HRN resource type of a decision record.
pub const ENTITY_DECISION: &str = "Decision";

/// Read action over documents.
pub const ACTION_READ_DOCUMENT: &str = "ReadDocument";
/// Write action over documents.
pub const ACTION_WRITE_DOCUMENT: &str = "WriteDocument";
/// Read action over decisions.
pub const ACTION_READ_DECISION: &str = "ReadDecision";
/// Write action over decisions.
pub const ACTION_WRITE_DECISION: &str = "WriteDecision";

/// Declared Boards authorization schema (AC6).
///
/// Entity types are the Cedar types the HRN mapper produces for Boards
/// HRNs; actions are every action the hosted use cases evaluate;
/// principal types are the IAM principals the mapper admits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoardsAuthorizationSchema {
    /// Schema version identifier.
    pub version: &'static str,
    /// Declared Cedar entity types.
    pub entity_types: &'static [&'static str],
    /// Declared Boards actions.
    pub actions: &'static [&'static str],
    /// Admitted principal types.
    pub principal_types: &'static [&'static str],
}

/// The schema declared by this build.
pub const BOARDS_SCHEMA: BoardsAuthorizationSchema = BoardsAuthorizationSchema {
    version: SCHEMA_VERSION,
    entity_types: &[
        "Boards::Project",
        "Boards::BacklogSource",
        "Boards::WorkItem",
        "Boards::Document",
        "Boards::Decision",
    ],
    actions: &[
        ACTION_READ_PROJECT,
        ACTION_WRITE_PROJECT,
        ACTION_READ_SOURCE,
        ACTION_WRITE_SOURCE,
        ACTION_READ,
        ACTION_WRITE,
        ACTION_READ_DOCUMENT,
        ACTION_WRITE_DOCUMENT,
        ACTION_READ_DECISION,
        ACTION_WRITE_DECISION,
    ],
    principal_types: &["Iam::User", "Iam::ServiceAccount"],
};

/// Converts an `hodei_hrn::ActionId` into the `hodei_authz::ActionId`
/// the evaluator consumes. The conversion is explicit (HDB-27 revision
/// 3): both types carry the same validated service/name pair, and no
/// other crate or alias is introduced.
pub fn hrn_action_to_authz(action: &HrnActionId) -> Result<AuthzActionId, hodei_authz::ModelError> {
    AuthzActionId::new(action.service(), action.name())
}

/// Converts an `hodei_authz::ActionId` back into the canonical
/// `hodei_hrn::ActionId`.
pub fn authz_action_to_hrn(
    action: &AuthzActionId,
) -> Result<HrnActionId, hodei_hrn::ActionIdError> {
    HrnActionId::new(action.service(), action.name())
}

/// Builds the evaluator action for a Boards action name through the
/// HRN contract first, then the explicit conversion above.
pub fn boards_action(name: &str) -> Result<AuthzActionId, HostedError> {
    if !BOARDS_SCHEMA.actions.contains(&name) {
        return Err(HostedError::InvalidAction);
    }
    let hrn_action =
        HrnActionId::new(BOARDS_SERVICE, name).map_err(|_| HostedError::InvalidAction)?;
    hrn_action_to_authz(&hrn_action).map_err(|_| HostedError::InvalidAction)
}

/// Failure of a hosted use case. Variants deliberately carry no policy
/// content, no record identifiers and no existence hints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostedError {
    /// The resource is absent, belongs to another account, or is not
    /// visible to the principal. One variant for all three.
    NotFound,
    /// The action is not declared by the Boards schema.
    InvalidAction,
    /// The bundle is malformed or its schema version is unsupported.
    InvalidBundle,
    /// A cursor is malformed, forged, or bound to another principal.
    InvalidCursor,
    /// A cursor or subscription predates the effective bundle revision.
    StaleRevision,
    /// The trusted loader or registry could not supply the corpus.
    Storage,
}

impl std::fmt::Display for HostedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => f.write_str("resource not found"),
            Self::InvalidAction => f.write_str("undeclared action"),
            Self::InvalidBundle => f.write_str("invalid policy bundle"),
            Self::InvalidCursor => f.write_str("invalid cursor"),
            Self::StaleRevision => f.write_str("stale policy revision"),
            Self::Storage => f.write_str("hosted storage unavailable"),
        }
    }
}

impl std::error::Error for HostedError {}

impl From<crate::registry::ScopeError> for HostedError {
    fn from(error: crate::registry::ScopeError) -> Self {
        match error {
            crate::registry::ScopeError::NotFound => Self::NotFound,
            crate::registry::ScopeError::Storage(_) => Self::Storage,
            _ => Self::NotFound,
        }
    }
}

/// Lifecycle state of a policy bundle. Only `Effective` bundles are
/// evaluated; editing a draft never changes live decisions (AC3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleState {
    /// Editable administrator draft, not yet published.
    Draft,
    /// Published and evaluated by the hosted authorizer.
    Effective,
}

impl BundleState {
    /// Lowercase diagnostic label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Draft => "draft",
            Self::Effective => "effective",
        }
    }
}

/// Observable bundle metadata. It never contains policy text, so it is
/// safe to expose through diagnostics endpoints (AC7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundleDiagnostic {
    /// Bundle revision identifier.
    pub revision: String,
    /// Schema version the bundle was validated against.
    pub schema_version: String,
    /// Account scope the bundle is published for, when bound to one.
    pub account_scope: Option<String>,
    /// Draft or effective state.
    pub state: BundleState,
    /// Number of policies in the parsed snapshot.
    pub policy_count: usize,
}

impl BundleDiagnostic {
    /// Serializes the diagnostic without any policy content.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "revision": self.revision,
            "schemaVersion": self.schema_version,
            "accountScope": self.account_scope,
            "state": self.state.label(),
            "policyCount": self.policy_count,
            "schema": {
                "entityTypes": BOARDS_SCHEMA.entity_types,
                "actions": BOARDS_SCHEMA.actions,
                "principalTypes": BOARDS_SCHEMA.principal_types,
            },
        })
    }
}

/// An administrator-edited policy draft. It cannot decide anything
/// until [`PolicyBundleDraft::publish`] produces an effective bundle.
#[derive(Debug, Clone)]
pub struct PolicyBundleDraft {
    revision: String,
    schema_version: String,
    account_scope: Option<String>,
    policies: String,
}

impl PolicyBundleDraft {
    /// Creates a draft bound to the declared schema version.
    #[must_use]
    pub fn new(
        revision: impl Into<String>,
        account_scope: Option<String>,
        policies: impl Into<String>,
    ) -> Self {
        Self {
            revision: revision.into(),
            schema_version: SCHEMA_VERSION.to_string(),
            account_scope,
            policies: policies.into(),
        }
    }

    /// Creates a draft for an explicit schema version, so publication
    /// can reject unsupported versions instead of evaluating them.
    #[must_use]
    pub fn with_schema_version(
        revision: impl Into<String>,
        schema_version: impl Into<String>,
        account_scope: Option<String>,
        policies: impl Into<String>,
    ) -> Self {
        Self {
            revision: revision.into(),
            schema_version: schema_version.into(),
            account_scope,
            policies: policies.into(),
        }
    }

    /// Metadata of this draft (`state: "draft"`, never effective).
    #[must_use]
    pub fn diagnostic(&self) -> BundleDiagnostic {
        BundleDiagnostic {
            revision: self.revision.clone(),
            schema_version: self.schema_version.clone(),
            account_scope: self.account_scope.clone(),
            state: BundleState::Draft,
            policy_count: count_policies(&self.policies),
        }
    }

    /// Validates and publishes the draft: revision and schema version
    /// are checked and the policy text must parse into an evaluator.
    /// The resulting bundle is the only thing that can decide.
    pub fn publish(self) -> Result<EffectiveBundle, HostedError> {
        if self.revision.trim().is_empty() || self.schema_version != SCHEMA_VERSION {
            return Err(HostedError::InvalidBundle);
        }
        let authorizer = CedarAuthorizer::from_policies_unchecked(
            &self.policies,
            Entities::empty(),
            Arc::new(HrnCedarMapper),
        )
        .map_err(|_| HostedError::InvalidBundle)?;
        let policy_count = authorizer.policy_count();
        Ok(EffectiveBundle {
            diagnostic: BundleDiagnostic {
                revision: self.revision,
                schema_version: self.schema_version,
                account_scope: self.account_scope,
                state: BundleState::Effective,
                policy_count,
            },
            authorizer: Arc::new(authorizer),
        })
    }
}

/// Best-effort policy count for a draft diagnostic. Drafts are not
/// parsed for decisions, so this only counts statement keywords.
fn count_policies(policies: &str) -> usize {
    policies
        .lines()
        .map(str::trim_start)
        .filter(|line| line.starts_with("permit") || line.starts_with("forbid"))
        .count()
}

/// A validated, published bundle: the effective revision every hosted
/// decision, cache entry and subscription is bound to.
pub struct EffectiveBundle {
    diagnostic: BundleDiagnostic,
    authorizer: Arc<CedarAuthorizer>,
}

impl EffectiveBundle {
    /// Observable metadata of this effective bundle.
    #[must_use]
    pub fn diagnostic(&self) -> BundleDiagnostic {
        self.diagnostic.clone()
    }

    /// Synchronous, IO-free decision over the published snapshot.
    #[must_use]
    pub fn decide(&self, request: &AuthorizationRequest) -> AuthorizationOutcome {
        self.authorizer.decide(request)
    }
}

/// Trusted authorization scope loaded by the use case from the registry.
///
/// Account, project and source come from the verified principal and the
/// registry records. Record text (project fields, assignees, claims,
/// relations) is never consulted to build this scope, so a task HRN
/// does not inherit a project because its text names one (AC6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedScope {
    account: String,
    project_hrn: Option<Hrn>,
    source_hrn: Hrn,
}

impl TrustedScope {
    /// Builds a scope from already-trusted parts. All HRNs must belong
    /// to `account`; the source must be a Boards backlog source.
    pub fn new(
        account: impl Into<String>,
        project_hrn: Option<Hrn>,
        source_hrn: Hrn,
    ) -> Result<Self, HostedError> {
        let account = account.into();
        if source_hrn.account() != account
            || source_hrn.service() != HRN_SERVICE
            || source_hrn.resource_type() != ENTITY_SOURCE
        {
            return Err(HostedError::NotFound);
        }
        if let Some(project) = &project_hrn {
            if project.account() != account
                || project.service() != HRN_SERVICE
                || project.resource_type() != ENTITY_PROJECT
            {
                return Err(HostedError::NotFound);
            }
        }
        Ok(Self {
            account,
            project_hrn,
            source_hrn,
        })
    }

    /// Derives the scope from a registry project selection.
    #[must_use]
    pub fn from_selection(selection: &ScopeSelection) -> Self {
        Self {
            account: selection.account().to_string(),
            project_hrn: Some(selection.project().hrn().clone()),
            source_hrn: selection.source().hrn().clone(),
        }
    }

    /// Verified account owning this scope.
    #[must_use]
    pub fn account(&self) -> &str {
        &self.account
    }

    /// Trusted project HRN, when the registry binds one to the source.
    #[must_use]
    pub fn project_hrn(&self) -> Option<&Hrn> {
        self.project_hrn.as_ref()
    }

    /// Trusted owning source HRN.
    #[must_use]
    pub fn source_hrn(&self) -> &Hrn {
        &self.source_hrn
    }

    /// Resource attributes carried by every per-record decision. They
    /// are built only here, from trusted registry data loaded by the
    /// use case before `decide` runs (AC6/AC7).
    fn resource_attributes(&self) -> Attributes {
        let mut attributes = Attributes::new();
        attributes.insert(
            "account".to_string(),
            AttributeValue::String(self.account.clone()),
        );
        attributes.insert(
            "source".to_string(),
            AttributeValue::Entity(self.source_hrn.canonical()),
        );
        if let Some(project) = &self.project_hrn {
            attributes.insert(
                "project".to_string(),
                AttributeValue::Entity(project.canonical()),
            );
        }
        attributes
    }
}

/// The single hosted evaluator shared by every hosted interface (AC2).
///
/// It wraps the current effective bundle behind a lock so publication
/// swaps the revision atomically; decisions already bound to a revision
/// (cache entries, cursors, subscriptions) never silently follow a
/// draft edit. `decide` stays synchronous and performs no IO: loading
/// scopes and corpora happens in the use cases before this is called.
pub struct HostedAuthorizer {
    current: RwLock<Arc<EffectiveBundle>>,
}

impl HostedAuthorizer {
    /// Builds the authorizer over an already-published bundle.
    #[must_use]
    pub fn new(effective: EffectiveBundle) -> Self {
        Self {
            current: RwLock::new(Arc::new(effective)),
        }
    }

    /// Effective revision decisions are currently bound to.
    #[must_use]
    pub fn revision(&self) -> String {
        self.current
            .read()
            .expect("bundle lock")
            .diagnostic()
            .revision
    }

    /// Diagnostic of the effective bundle (no policy content).
    #[must_use]
    pub fn diagnostic(&self) -> BundleDiagnostic {
        self.current.read().expect("bundle lock").diagnostic()
    }

    /// Publishes a new effective bundle and returns its diagnostic.
    /// Callers must purge revision-keyed state (caches, subscriptions)
    /// in response; [`HostedQueryService::publish`] does both.
    pub fn publish(&self, next: EffectiveBundle) -> BundleDiagnostic {
        let diagnostic = next.diagnostic();
        *self.current.write().expect("bundle lock") = Arc::new(next);
        diagnostic
    }

    fn decide_resource(
        &self,
        context: &VerifiedContext,
        action_name: &str,
        resource: ResourceRef,
    ) -> bool {
        if !BOARDS_SCHEMA.actions.contains(&action_name) {
            return false;
        }
        let Ok(action) = boards_action(action_name) else {
            return false;
        };
        // Cross-account requests are denied by the use case itself,
        // before evaluation, mirroring the transmitted-scope rule.
        if resource.account().as_str() != context.account().as_str() {
            return false;
        }
        let request = AuthorizationRequest::new(context.clone(), action, resource);
        self.current
            .read()
            .expect("bundle lock")
            .decide(&request)
            .allows_access()
    }

    fn resource(&self, scope: &TrustedScope, hrn: Hrn) -> Option<ResourceRef> {
        ResourceRef::new(hrn)
            .ok()
            .map(|resource| resource.with_attributes(scope.resource_attributes()))
    }

    /// Decides one action over a trusted-scope HRN. `false` covers
    /// deny, indeterminate and undeclared actions alike (fail-closed).
    pub fn can(
        &self,
        context: &VerifiedContext,
        action_name: &str,
        scope: &TrustedScope,
        hrn: &Hrn,
    ) -> bool {
        if scope.account != context.account().as_str() {
            return false;
        }
        let Some(resource) = self.resource(scope, hrn.clone()) else {
            return false;
        };
        self.decide_resource(context, action_name, resource)
    }

    fn scoped_hrn(&self, scope: &TrustedScope, resource_type: &str, path: &str) -> Option<Hrn> {
        Hrn::new(
            DEFAULT_PARTITION,
            HRN_SERVICE,
            DEFAULT_REGION,
            &scope.account,
            resource_type,
            path,
        )
        .ok()
    }

    /// Whether the principal may read the trusted source itself.
    #[must_use]
    pub fn can_read_source(&self, context: &VerifiedContext, scope: &TrustedScope) -> bool {
        self.can(context, ACTION_READ_SOURCE, scope, &scope.source_hrn)
    }

    /// Whether the principal may write through the trusted source.
    #[must_use]
    pub fn can_write_source(&self, context: &VerifiedContext, scope: &TrustedScope) -> bool {
        self.can(context, ACTION_WRITE_SOURCE, scope, &scope.source_hrn)
    }

    /// Whether the principal may read the trusted project.
    #[must_use]
    pub fn can_read_project(&self, context: &VerifiedContext, scope: &TrustedScope) -> bool {
        scope
            .project_hrn
            .as_ref()
            .is_some_and(|hrn| self.can(context, ACTION_READ_PROJECT, scope, hrn))
    }

    /// Whether the principal may read one task of the trusted source.
    /// The HRN account is the trusted scope account, never text data.
    #[must_use]
    pub fn can_read_task(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
    ) -> bool {
        self.scoped_hrn(scope, ENTITY_TASK, task_id)
            .is_some_and(|hrn| self.can(context, ACTION_READ, scope, &hrn))
    }

    /// Whether the principal may write one task of the trusted source.
    #[must_use]
    pub fn can_write_task(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        task_id: &str,
    ) -> bool {
        self.scoped_hrn(scope, ENTITY_TASK, task_id)
            .is_some_and(|hrn| self.can(context, ACTION_WRITE, scope, &hrn))
    }

    /// Whether the principal may read one document of the trusted source.
    #[must_use]
    pub fn can_read_document(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        document: &Document,
    ) -> bool {
        let key = document_key(document);
        self.scoped_hrn(scope, ENTITY_DOCUMENT, &key)
            .is_some_and(|hrn| self.can(context, ACTION_READ_DOCUMENT, scope, &hrn))
    }

    /// Whether the principal may read one decision of the trusted source.
    #[must_use]
    pub fn can_read_decision(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        decision: &Decision,
    ) -> bool {
        self.scoped_hrn(scope, ENTITY_DECISION, &decision.id)
            .is_some_and(|hrn| self.can(context, ACTION_READ_DECISION, scope, &hrn))
    }

    /// Whether the principal may write one document of the trusted
    /// source (WriteDocument over the same document key the read
    /// decision uses).
    #[must_use]
    pub fn can_write_document(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        document: &Document,
    ) -> bool {
        let key = document_key(document);
        self.scoped_hrn(scope, ENTITY_DOCUMENT, &key)
            .is_some_and(|hrn| self.can(context, ACTION_WRITE_DOCUMENT, scope, &hrn))
    }

    /// Whether the principal may write one decision of the trusted source.
    #[must_use]
    pub fn can_write_decision(
        &self,
        context: &VerifiedContext,
        scope: &TrustedScope,
        decision: &Decision,
    ) -> bool {
        self.scoped_hrn(scope, ENTITY_DECISION, &decision.id)
            .is_some_and(|hrn| self.can(context, ACTION_WRITE_DECISION, scope, &hrn))
    }
}

impl Authorizer for HostedAuthorizer {
    /// Delegates to the current effective bundle, so the Axum
    /// middleware and the hosted use cases always evaluate the same
    /// published revision; publishing revokes both at once.
    fn decide(&self, request: &AuthorizationRequest) -> AuthorizationOutcome {
        self.current.read().expect("bundle lock").decide(request)
    }
}

/// Corpus loaded by a trusted loader for one scope. Loading happens
/// outside the evaluator; the corpus is never serialized unfiltered
/// in the hosted profile.
#[derive(Debug, Clone, Default)]
pub struct HostedCorpus {
    /// Project configuration captured by the trusted loader.
    pub config: BacklogConfig,
    /// Tasks of the trusted source (active unless a loader adds archived).
    pub tasks: Vec<Task>,
    /// Documents of the trusted source.
    pub documents: Vec<Document>,
    /// Decisions of the trusted source.
    pub decisions: Vec<Decision>,
}

/// Anonymous withheld counts by kind. They never name, title or count
/// in a way that identifies a denied resource beyond its kind (AC4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WithheldCounts {
    /// Tasks withheld from this principal.
    pub tasks: usize,
    /// Documents withheld.
    pub documents: usize,
    /// Decisions withheld.
    pub decisions: usize,
}

impl WithheldCounts {
    /// Total withheld across kinds.
    #[must_use]
    pub fn total(self) -> usize {
        self.tasks + self.documents + self.decisions
    }

    /// Whether anything was withheld.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.total() == 0
    }

    /// Kind-keyed JSON form used by exports and diagnostics.
    #[must_use]
    pub fn to_json(self) -> Value {
        json!({
            "tasks": self.tasks,
            "documents": self.documents,
            "decisions": self.decisions,
        })
    }
}

/// Corpus after per-record authorization, owned by the caller.
#[derive(Debug, Clone, Default)]
pub struct FilteredOwned {
    /// Visible tasks.
    pub tasks: Vec<Task>,
    /// Visible documents.
    pub documents: Vec<Document>,
    /// Visible decisions.
    pub decisions: Vec<Decision>,
    /// Anonymous withheld counts.
    pub withheld: WithheldCounts,
}

/// Filters a loaded corpus to the records this principal may read.
/// Authorization runs before any search, count, facet, readiness or
/// serialization derived from the corpus (AC1/AC2).
#[must_use]
pub fn filter_owned(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    corpus: &HostedCorpus,
) -> FilteredOwned {
    let mut filtered = FilteredOwned::default();
    for task in &corpus.tasks {
        if authorizer.can_read_task(context, scope, &task.id) {
            filtered.tasks.push(task.clone());
        } else {
            filtered.withheld.tasks += 1;
        }
    }
    for document in &corpus.documents {
        if authorizer.can_read_document(context, scope, document) {
            filtered.documents.push(document.clone());
        } else {
            filtered.withheld.documents += 1;
        }
    }
    for decision in &corpus.decisions {
        if authorizer.can_read_decision(context, scope, decision) {
            filtered.decisions.push(decision.clone());
        } else {
            filtered.withheld.decisions += 1;
        }
    }
    filtered
}

/// Clone-filter helper for surfaces that already hold a task slice
/// (the local compat API in hosted mode).
#[must_use]
pub fn visible_tasks(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    tasks: &[Task],
) -> Vec<Task> {
    tasks
        .iter()
        .filter(|task| authorizer.can_read_task(context, scope, &task.id))
        .cloned()
        .collect()
}

/// Percent-decodes one documentation entry for key matching (a
/// literal `+` stays a plus: entries are paths, not query strings).
fn percent_decode_entry(entry: &str) -> String {
    let bytes = entry.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0usize;
    while index < bytes.len() {
        let decoded_byte = if bytes[index] == b'%' && index + 2 < bytes.len() {
            std::str::from_utf8(&bytes[index + 1..index + 3])
                .ok()
                .and_then(|pair| u8::from_str_radix(pair, 16).ok())
        } else {
            None
        };
        match decoded_byte {
            Some(byte) => {
                out.push(byte);
                index += 3;
            }
            None => {
                out.push(bytes[index]);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Normalizes one `documentation` entry to the document key it
/// names, or `None` for an external URL (which names no record and
/// is always kept). Entries may be a managed id (`doc-1`), a
/// docs-relative path (`Plain Note.md`), or `docs/...` prefixed
/// forms (optionally project-relative `backlog/docs/...`).
fn documentation_entry_key(entry: &str) -> Option<String> {
    let trimmed = entry.trim();
    if trimmed.contains("://") {
        return None;
    }
    let without_suffix = trimmed.split(['#', '?']).next().unwrap_or_default().trim();
    let decoded = percent_decode_entry(without_suffix);
    let mut normalized = decoded.trim().replace('\\', "/");
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_string();
    }
    let normalized = normalized.trim_start_matches('/').to_string();
    if let Some(rest) = normalized.strip_prefix("docs/") {
        return Some(rest.to_string());
    }
    if let Some(position) = normalized.rfind("/docs/") {
        return Some(normalized[position + "/docs/".len()..].to_string());
    }
    Some(normalized)
}

/// Whether one `documentation` entry names a visible document (or
/// no record at all). Local entries that match no visible document
/// fail closed: a withheld document may not be named.
fn documentation_entry_visible(entry: &str, visible_keys: &[String]) -> bool {
    let Some(key) = documentation_entry_key(entry) else {
        return true;
    };
    if key.is_empty() {
        return false;
    }
    visible_keys.iter().any(|visible| {
        visible == &key
            || (!key.contains('/')
                && !key.contains('.')
                && !key.contains(' ')
                && visible.to_lowercase() == key.to_lowercase())
    })
}

/// Document keys a visible document may be named by in
/// `documentation` entries: its decision key, its id, and its
/// docs-relative path (with and without the `.md` suffix).
fn visible_document_keys(documents: &[Document]) -> Vec<String> {
    let mut keys: Vec<String> = Vec::new();
    let mut push = |candidate: &str| {
        if !candidate.is_empty() && !keys.iter().any(|existing| existing == candidate) {
            keys.push(candidate.to_string());
        }
    };
    for document in documents {
        push(&document_key(document));
        push(&document.id);
        push(&document.path);
        if let Some(stem) = document.path.strip_suffix(".md") {
            push(stem);
        }
        if let Some(stem) = document.path.strip_suffix(".MD") {
            push(stem);
        }
    }
    keys
}

/// Scrubs references to withheld tasks from one serialized task value.
///
/// Shared by the hosted HTTP surface, the hosted MCP entry, the
/// hosted export and the gated local compat API (HDB-27 reopening
/// criteria 4-5): `dependencies` and `subtasks` keep only visible
/// ids, a withheld `parentTaskId` becomes null, and a detail value's
/// `readiness`/`dependencyGraph` lose every entry that names a
/// withheld id (including `missingDependencies` and the graph's
/// `missing` node). The task itself is never resolved by a hidden
/// dependency: readiness booleans computed over the visible corpus
/// are left untouched. `documentation` entries keep only documents
/// inside `visible_documents` (external URLs always stay). Only
/// call this in the hosted profile; the local profile serializes
/// verbatim.
pub fn scrub_task_references(
    value: &mut Value,
    visible_ids: &[String],
    visible_documents: &[Document],
    prefix: &str,
) {
    let is_visible = |candidate: &str| -> bool {
        visible_ids
            .iter()
            .any(|visible| task::task_ids_equal(candidate, visible, prefix))
    };
    let retain_visible = |entries: &mut Vec<Value>| {
        entries.retain(|entry| entry.as_str().is_some_and(|id| is_visible(id)));
    };
    let Value::Object(map) = value else {
        return;
    };
    if let Some(Value::Array(deps)) = map.get_mut("dependencies") {
        retain_visible(deps);
    }
    if let Some(Value::Array(subtasks)) = map.get_mut("subtasks") {
        retain_visible(subtasks);
    }
    if let Some(Value::Array(documentation)) = map.get_mut("documentation") {
        let visible_keys = visible_document_keys(visible_documents);
        documentation.retain(|entry| {
            entry
                .as_str()
                .is_some_and(|text| documentation_entry_visible(text, &visible_keys))
        });
    }
    if let Some(Value::String(parent)) = map.get("parentTaskId").cloned() {
        if !is_visible(&parent) {
            map.insert("parentTaskId".to_string(), Value::Null);
        }
    }
    if let Some(Value::Object(readiness)) = map.get_mut("readiness") {
        if let Some(Value::Array(missing)) = readiness.get_mut("missingDependencies") {
            retain_visible(missing);
        }
        if let Some(Value::Array(blocking)) = readiness.get_mut("blockingDependencies") {
            retain_visible(blocking);
        }
    }
    if let Some(Value::Object(graph)) = map.get_mut("dependencyGraph") {
        let root_id = graph
            .get("rootId")
            .and_then(Value::as_str)
            .map(str::to_string);
        let keep = |candidate: &str| -> bool {
            is_visible(candidate)
                || root_id
                    .as_deref()
                    .is_some_and(|root| task::task_ids_equal(candidate, root, prefix))
        };
        if let Some(Value::Array(nodes)) = graph.get_mut("nodes") {
            nodes.retain(|node| {
                node.get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| keep(id))
            });
        }
        if let Some(Value::Array(edges)) = graph.get_mut("edges") {
            edges.retain(|edge| {
                let from_ok = edge
                    .get("from")
                    .and_then(Value::as_str)
                    .is_some_and(|id| keep(id));
                let to_ok = edge
                    .get("to")
                    .and_then(Value::as_str)
                    .is_some_and(|id| keep(id));
                from_ok && to_ok
            });
        }
    }
}

/// Clone-filter helper for documents.
#[must_use]
pub fn visible_documents(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    documents: &[Document],
) -> Vec<Document> {
    documents
        .iter()
        .filter(|document| authorizer.can_read_document(context, scope, document))
        .cloned()
        .collect()
}

/// Clone-filter helper for decisions.
#[must_use]
pub fn visible_decisions(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    decisions: &[Decision],
) -> Vec<Decision> {
    decisions
        .iter()
        .filter(|decision| authorizer.can_read_decision(context, scope, decision))
        .cloned()
        .collect()
}

/// One authorized search hit. Snippets (`matches`) only ever come from
/// records that passed the filter before the search ran.
#[derive(Debug, Clone)]
pub struct HostedSearchHit {
    /// Record kind: `task`, `document` or `decision`.
    pub kind: &'static str,
    /// Record identifier or document key.
    pub id: String,
    /// Record title.
    pub title: String,
    /// Relevance score, absent for an empty query.
    pub score: Option<f64>,
    /// Matched-field snippets of the visible record only.
    pub matches: Vec<SearchMatch>,
}

/// Searches only the filtered corpus: withheld records contribute no
/// result, snippet, score or count to the answer (AC1/AC2).
#[must_use]
pub fn hosted_search(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    corpus: &HostedCorpus,
    query: &str,
    types: SearchTypes,
    filters: &TaskFilterOptions,
    limit: Option<usize>,
) -> Vec<HostedSearchHit> {
    let filtered = filter_owned(authorizer, context, scope, corpus);
    let search_corpus = SearchCorpus {
        tasks: &filtered.tasks,
        documents: &filtered.documents,
        decisions: &filtered.decisions,
    };
    fuse_search(&search_corpus, query, types, filters, limit)
        .into_iter()
        .map(|result| {
            let (kind, id, title) = match result.entity {
                SearchEntity::Task(task) => ("task", task.id.clone(), task.title.clone()),
                SearchEntity::Document(document) => {
                    ("document", document_key(document), document.title.clone())
                }
                SearchEntity::Decision(decision) => {
                    ("decision", decision.id.clone(), decision.title.clone())
                }
            };
            HostedSearchHit {
                kind,
                id,
                title,
                score: result.score,
                matches: result.matches.unwrap_or_default(),
            }
        })
        .collect()
}

/// Counts and facets computed only over visible tasks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostedCounts {
    /// Visible task total.
    pub total_tasks: usize,
    /// Visible tasks per status, as written.
    pub by_status: BTreeMap<String, usize>,
    /// Visible tasks per priority label (`none` when unset).
    pub by_priority: BTreeMap<String, usize>,
    /// Anonymous withheld counts for the whole corpus.
    pub withheld: WithheldCounts,
}

/// Computes counts/facets after filtering, so withheld records move
/// no facet (AC1).
#[must_use]
pub fn hosted_counts(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    corpus: &HostedCorpus,
) -> HostedCounts {
    let filtered = filter_owned(authorizer, context, scope, corpus);
    let mut counts = HostedCounts {
        withheld: filtered.withheld,
        ..HostedCounts::default()
    };
    for task in &filtered.tasks {
        counts.total_tasks += 1;
        *counts.by_status.entry(task.status.clone()).or_default() += 1;
        let priority = task
            .priority
            .clone()
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| "none".to_string());
        *counts.by_priority.entry(priority).or_default() += 1;
    }
    counts
}

/// Readiness explanation over the visible corpus only (AC5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedReadiness {
    /// Whether the task can start now.
    pub is_ready: bool,
    /// Whether any dependency blocks it.
    pub is_blocked: bool,
    /// IDs of visible, unfinished dependencies. These are identifiers
    /// inside the visible task itself, already readable by the caller.
    pub visible_blocking: Vec<String>,
    /// Count of dependencies with no visible resolution. Their IDs and
    /// titles are never exposed here.
    pub hidden_or_missing_count: usize,
    /// Human explanation without denied identifiers or titles.
    pub explanation: String,
}

/// Computes readiness for a visible task against visible tasks only.
/// A dependency that exists only in another tenant, or that this
/// principal may not read, never counts as resolved and never leaks
/// its title or ID into the explanation.
#[must_use]
pub fn hosted_readiness(
    task: &Task,
    visible_tasks: &[Task],
    config: &BacklogConfig,
) -> HostedReadiness {
    let empty = HostedReadiness {
        is_ready: false,
        is_blocked: false,
        visible_blocking: Vec::new(),
        hidden_or_missing_count: 0,
        explanation: "terminal or archived".to_string(),
    };
    if task.archived || task::is_terminal_status(&task.status, config) {
        return empty;
    }
    let prefix = config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let mut visible_blocking = Vec::new();
    let mut hidden_or_missing_count = 0usize;
    for dependency in &task.dependencies {
        let matches: Vec<&Task> = visible_tasks
            .iter()
            .filter(|candidate| task::task_ids_equal(dependency, &candidate.id, &prefix))
            .collect();
        if matches.len() != 1 {
            hidden_or_missing_count += 1;
        } else if !task::is_terminal_status(&matches[0].status, config) {
            visible_blocking.push(matches[0].id.clone());
        }
    }
    let is_blocked = !visible_blocking.is_empty() || hidden_or_missing_count > 0;
    let explanation = if !is_blocked {
        "ready".to_string()
    } else {
        let mut parts: Vec<String> = Vec::new();
        if !visible_blocking.is_empty() {
            parts.push(format!(
                "blocked by {} visible unfinished dependencies",
                visible_blocking.len()
            ));
        }
        if hidden_or_missing_count > 0 {
            parts.push(format!(
                "{} dependencies are not visible or missing",
                hidden_or_missing_count
            ));
        }
        parts.join("; ")
    };
    HostedReadiness {
        is_ready: !is_blocked && task::is_initial_status(&task.status, config),
        is_blocked,
        visible_blocking,
        hidden_or_missing_count,
        explanation,
    }
}

/// In-memory hosted query cache. Keys embed account, principal,
/// source, bundle revision and query fingerprint (AC3), so no entry
/// is ever shared across principals and a revision change makes every
/// prior entry unreachable before the explicit purge runs.
#[derive(Debug, Default)]
pub struct HostedQueryCache {
    entries: Mutex<BTreeMap<String, CacheEntry>>,
}

#[derive(Debug, Clone)]
struct CacheEntry {
    principal: String,
    bundle_revision: String,
    value: String,
}

impl HostedQueryCache {
    /// Builds an empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// number of live entries (diagnostics/tests).
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.lock().expect("cache lock").len()
    }

    /// Whether the cache holds no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Derives the cache key for one hosted query.
    #[must_use]
    pub fn key(
        account: &str,
        principal_subject: &str,
        bundle_revision: &str,
        source_hrn: &Hrn,
        query_fingerprint: &str,
    ) -> String {
        sha256_hex(
            format!(
                "{account}|{principal_subject}|{bundle_revision}|{}|{query_fingerprint}",
                source_hrn.canonical()
            )
            .as_bytes(),
        )
    }

    /// Reads an entry only when it was stored under the same revision
    /// and principal the key was derived for.
    #[must_use]
    pub fn get(&self, key: &str, principal_subject: &str, bundle_revision: &str) -> Option<String> {
        let entries = self.entries.lock().expect("cache lock");
        entries.get(key).and_then(|entry| {
            if entry.principal == principal_subject && entry.bundle_revision == bundle_revision {
                Some(entry.value.clone())
            } else {
                None
            }
        })
    }

    /// Stores a serialized hosted answer under its derived key.
    pub fn put(&self, key: &str, principal_subject: &str, bundle_revision: &str, value: String) {
        self.entries.lock().expect("cache lock").insert(
            key.to_string(),
            CacheEntry {
                principal: principal_subject.to_string(),
                bundle_revision: bundle_revision.to_string(),
                value,
            },
        );
    }

    /// Drops every entry bound to another principal (revocation).
    pub fn purge_principal(&self, principal_subject: &str) -> usize {
        let mut entries = self.entries.lock().expect("cache lock");
        let before = entries.len();
        entries.retain(|_, entry| entry.principal != principal_subject);
        before - entries.len()
    }

    /// Drops every entry not bound to `bundle_revision` (publication).
    pub fn purge_except_revision(&self, bundle_revision: &str) -> usize {
        let mut entries = self.entries.lock().expect("cache lock");
        let before = entries.len();
        entries.retain(|_, entry| entry.bundle_revision == bundle_revision);
        before - entries.len()
    }
}

/// Query fingerprint helper: callers hash their normalized query
/// parameters so caches never conflate distinct queries.
#[must_use]
pub fn query_fingerprint(parts: &[&str]) -> String {
    sha256_hex(parts.join("\u{1f}").as_bytes())
}

/// Whether this process is marked as hosted-mode
/// (`HODEI_BOARDS_HOSTED_MODE`). Local-profile surfaces that cannot
/// authenticate principals (stdio MCP, the `browser` command) refuse
/// to serve records in that mode instead of silently bypassing the
/// hosted filter; the on-disk HDB-21 cache is bypassed as well.
#[must_use]
pub fn hosted_mode_requested() -> bool {
    std::env::var_os("HODEI_BOARDS_HOSTED_MODE")
        .is_some_and(|value| !value.is_empty() && value != "0")
}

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
            source_hrn: scope.source_hrn.clone(),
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
            && self.source_hrn == scope.source_hrn
            && self.bundle_revision == authorizer.revision()
            && authorizer.can_read_source(context, scope)
    }
}

/// Coverage declaration of a hosted export (AC4). Counts are anonymous
/// by kind; no withheld identifier, title or path is ever included.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportCoverage {
    /// Whether any corpus record was withheld from this principal.
    pub partial: bool,
    /// Effective bundle revision the export was decided under.
    pub bundle_revision: String,
    /// Included counts by kind (`tasks`, `documents`, `decisions`, `milestones`).
    pub included: BTreeMap<String, usize>,
    /// Withheld counts by kind, anonymous.
    pub withheld: WithheldCounts,
}

impl ExportCoverage {
    /// Serializes the coverage declaration.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "partial": self.partial,
            "bundleRevision": self.bundle_revision,
            "included": self.included,
            "withheld": self.withheld.to_json(),
        })
    }
}

/// Hosted export snapshot plus its coverage declaration.
#[derive(Debug, Clone)]
pub struct HostedExport {
    /// Snapshot object in the browser-export shape, filtered.
    pub snapshot: Value,
    /// Anonymous coverage declaration.
    pub coverage: ExportCoverage,
}

/// Builds a hosted export containing only authorized records. Task
/// references to withheld records (dependencies, parent) are scrubbed
/// from serialized task objects, and archived dependency stubs are
/// emitted only for visible archived tasks a visible task depends on.
/// When the principal cannot read the source at all, every corpus
/// record counts as withheld and no section carries content.
#[must_use]
pub fn hosted_export(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &TrustedScope,
    project: &ProjectContext,
    corpus: &HostedCorpus,
) -> HostedExport {
    use crate::interfaces::local_api::{
        snapshot_config_json, snapshot_decision_json, snapshot_document_json,
        snapshot_milestone_json, snapshot_task_json,
    };
    let revision = authorizer.revision();
    let source_visible = authorizer.can_read_source(context, scope);
    let filtered = if source_visible {
        filter_owned(authorizer, context, scope, corpus)
    } else {
        let mut none = FilteredOwned::default();
        none.withheld = WithheldCounts {
            tasks: corpus.tasks.len(),
            documents: corpus.documents.len(),
            decisions: corpus.decisions.len(),
        };
        none
    };
    let prefix = project
        .config
        .task_prefix
        .clone()
        .unwrap_or_else(|| "task".to_string());
    let active_visible: Vec<&Task> = filtered
        .tasks
        .iter()
        .filter(|task| !task.archived && task.status.trim().to_lowercase() != "draft")
        .collect();
    let visible_ids: Vec<String> = filtered.tasks.iter().map(|task| task.id.clone()).collect();
    let mut task_values: Vec<Value> = Vec::new();
    for task in &active_visible {
        let mut value = snapshot_task_json(task);
        scrub_task_references(&mut value, &visible_ids, &filtered.documents, &prefix);
        task_values.push(value);
    }
    let mut archived_stubs: Vec<Value> = Vec::new();
    if source_visible {
        let wanted: Vec<String> = active_visible
            .iter()
            .flat_map(|task| task.dependencies.iter().cloned())
            .collect();
        for archived_task in &filtered.tasks {
            if archived_task.archived
                && wanted
                    .iter()
                    .any(|dep| task::task_ids_equal(dep, &archived_task.id, &prefix))
            {
                archived_stubs.push(json!({
                    "id": archived_task.id,
                    "status": archived_task.status,
                }));
            }
        }
    }
    let milestones: Vec<Value> = if source_visible {
        // Fourth fix wave (P1-2): milestones are listed here
        // directly from the project, outside the corpus
        // retain, so the same shared canonical criterion
        // filters them at this seam — a symlinked milestone
        // file, or one reached through an escaped container,
        // never enters a hosted export.
        let milestones_dir = project.backlog_path.join("milestones");
        hodei_boards_backlog::milestones::list_active_milestones(project)
            .iter()
            .filter(|milestone| {
                crate::hosted_isolation::file_confined_to_root(
                    &project.root,
                    &milestone.file_path,
                    std::slice::from_ref(&milestones_dir),
                )
            })
            .map(snapshot_milestone_json)
            .collect()
    } else {
        Vec::new()
    };
    let included_tasks = task_values.len();
    let included_documents = filtered.documents.len();
    let included_decisions = filtered.decisions.len();
    let included_milestones = milestones.len();
    let withheld = filtered.withheld;
    let coverage = ExportCoverage {
        partial: !withheld.is_empty(),
        bundle_revision: revision,
        included: BTreeMap::from([
            ("tasks".to_string(), included_tasks),
            ("documents".to_string(), included_documents),
            ("decisions".to_string(), included_decisions),
            ("milestones".to_string(), included_milestones),
        ]),
        withheld,
    };
    let mut snapshot = Map::new();
    snapshot.insert("version".to_string(), json!(env!("CARGO_PKG_VERSION")));
    snapshot.insert(
        "config".to_string(),
        snapshot_config_json(project, !filtered.decisions.is_empty()),
    );
    snapshot.insert("tasks".to_string(), Value::Array(task_values));
    snapshot.insert(
        "archivedDependencyStatuses".to_string(),
        Value::Array(archived_stubs),
    );
    snapshot.insert(
        "docs".to_string(),
        Value::Array(
            filtered
                .documents
                .iter()
                .map(snapshot_document_json)
                .collect(),
        ),
    );
    snapshot.insert(
        "decisions".to_string(),
        Value::Array(
            filtered
                .decisions
                .iter()
                .map(snapshot_decision_json)
                .collect(),
        ),
    );
    snapshot.insert("milestones".to_string(), Value::Array(milestones));
    snapshot.insert("coverage".to_string(), coverage.to_json());
    HostedExport {
        snapshot: Value::Object(snapshot),
        coverage,
    }
}

/// Trusted corpus loader port. Implementations load outside the
/// evaluator, bound to the trusted scope; they must fail closed
/// (error, never a partial corpus for another scope).
pub trait TrustedCorpusLoader: Send + Sync {
    /// Loads the corpus of one trusted scope.
    fn load_corpus(&self, scope: &TrustedScope) -> Result<HostedCorpus, HostedError>;

    /// Configured project root backing a trusted scope, when the
    /// loader reads a filesystem checkout. Surfaces that resolve a
    /// store outside the task corpus (evidence reads) derive its
    /// location from this configured root instead of guessing from
    /// a task file path.
    fn project_root(&self, _scope: &TrustedScope) -> Option<std::path::PathBuf> {
        None
    }
}

/// In-memory loader used by composition tests and seeded deployments.
#[derive(Debug, Default)]
pub struct InMemoryCorpusLoader {
    corpora: Mutex<BTreeMap<String, HostedCorpus>>,
}

impl InMemoryCorpusLoader {
    /// Builds an empty loader.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers the corpus of one source HRN.
    pub fn insert(&self, source_hrn: &Hrn, corpus: HostedCorpus) {
        self.corpora
            .lock()
            .expect("loader lock")
            .insert(source_hrn.canonical(), corpus);
    }
}

impl TrustedCorpusLoader for InMemoryCorpusLoader {
    fn load_corpus(&self, scope: &TrustedScope) -> Result<HostedCorpus, HostedError> {
        self.corpora
            .lock()
            .expect("loader lock")
            .get(&scope.source_hrn.canonical())
            .cloned()
            .ok_or(HostedError::Storage)
    }
}

/// Filesystem loader: opens the project rooted at the trusted source
/// location captured at composition time. In hosted mode the HDB-21
/// disk cache is bypassed by `HODEI_BOARDS_HOSTED_MODE`, so loads read
/// the current files for this scope only.
#[derive(Debug, Default)]
pub struct FilesystemCorpusLoader {
    roots: Mutex<BTreeMap<String, std::path::PathBuf>>,
}

impl FilesystemCorpusLoader {
    /// Builds an empty loader.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds a source HRN to a project root directory.
    pub fn insert(&self, source_hrn: &Hrn, root: impl Into<std::path::PathBuf>) {
        self.roots
            .lock()
            .expect("loader lock")
            .insert(source_hrn.canonical(), root.into());
    }
}

impl TrustedCorpusLoader for FilesystemCorpusLoader {
    fn project_root(&self, scope: &TrustedScope) -> Option<std::path::PathBuf> {
        self.roots
            .lock()
            .expect("loader lock")
            .get(&scope.source_hrn.canonical())
            .cloned()
    }

    fn load_corpus(&self, scope: &TrustedScope) -> Result<HostedCorpus, HostedError> {
        let root = self
            .roots
            .lock()
            .expect("loader lock")
            .get(&scope.source_hrn.canonical())
            .cloned()
            .ok_or(HostedError::Storage)?;
        let project = ProjectContext::open(&root).map_err(|_| HostedError::Storage)?;
        // Store confinement (HDB-33 fix wave): a store directory
        // that canonicalizes outside the trusted project root
        // refuses the whole corpus load instead of letting the
        // hosted queries read through a planted symlink. Missing
        // directories that can be created inside the root pass.
        let document_store = hodei_boards_backlog::documents::DocumentStore::from_project(&project);
        let decision_store = hodei_boards_backlog::decisions::DecisionStore::from_project(&project);
        let store_dirs = [
            project.tasks_dir(),
            project.archived_tasks_dir(),
            project.backlog_path.join("completed"),
            project.drafts_dir(),
            project.archived_drafts_dir(),
            project.backlog_path.join("milestones"),
            project.backlog_path.join("archive").join("milestones"),
            document_store.docs_dir(),
            document_store.archive_docs_dir(),
            decision_store.decisions_dir(),
            decision_store.archive_decisions_dir(),
            project.backlog_path.join(".locks"),
            project.backlog_path.join(".locks").join("create"),
        ];
        if store_dirs
            .iter()
            .any(|dir| !crate::hosted_isolation::dir_confined_or_creatable(&project.root, dir))
        {
            return Err(HostedError::Storage);
        }
        let mut tasks = task::load_tasks(&project).map_err(|_| HostedError::Storage)?;
        tasks.extend(
            hodei_boards_backlog::task::load_archived_tasks(&project)
                .map_err(|_| HostedError::Storage)?,
        );
        // One shared canonical criterion at this loader seam
        // (fourth fix wave, P1-1): every record this loader
        // puts in the corpus must pass the same test the
        // compat-API visible loaders apply — final component
        // not a symlink, canonical file and containing
        // directory inside the canonical project root, and
        // canonical file under the canonical store directory
        // for its kind. The document walker follows symlinked
        // subdirectories of `docs/`, so a final-component-only
        // check let an outside record with an authorized id
        // into the corpus and out through list/search/export
        // and MCP; the canonical test drops it here, once, for
        // every surface over this corpus. Tasks: the active,
        // archived and legacy completed directories this
        // loader reads, plus the draft directories whose
        // records share the task shape. Decisions: the walker
        // is flat today, but the uniform criterion applies
        // regardless. This loader loads no drafts-as-such, no
        // milestones and no evidence records: milestones are
        // filtered in `hosted_export` with the same criterion,
        // and evidence reads go through the gated compat seam.
        let task_dirs = [
            project.tasks_dir(),
            project.archived_tasks_dir(),
            project.backlog_path.join("completed"),
            project.drafts_dir(),
            project.archived_drafts_dir(),
        ];
        tasks.retain(|task| {
            task.file_path.as_ref().is_none_or(|path| {
                crate::hosted_isolation::file_confined_to_root(&project.root, path, &task_dirs)
            })
        });
        let mut documents = document_store
            .list_documents()
            .map_err(|_| HostedError::Storage)?;
        let document_dirs = [document_store.docs_dir(), document_store.archive_docs_dir()];
        documents.retain(|document| {
            crate::hosted_isolation::file_confined_to_root(
                &project.root,
                &document_store.file_path(document),
                &document_dirs,
            )
        });
        let mut decisions = decision_store
            .list_decisions()
            .map_err(|_| HostedError::Storage)?;
        let decision_dirs = [
            decision_store.decisions_dir(),
            decision_store.archive_decisions_dir(),
        ];
        decisions.retain(|decision| {
            crate::hosted_isolation::file_confined_to_root(
                &project.root,
                &decision_store.file_path(decision),
                &decision_dirs,
            )
        });
        Ok(HostedCorpus {
            config: project.config.clone(),
            tasks,
            documents,
            decisions,
        })
    }
}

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

/// Builds an HRN inside a trusted hosted scope.
#[must_use]
pub fn scoped_hrn(scope: &TrustedScope, resource_type: &str, path: &str) -> Option<Hrn> {
    Hrn::new(
        DEFAULT_PARTITION,
        HRN_SERVICE,
        DEFAULT_REGION,
        scope.account(),
        resource_type,
        path,
    )
    .ok()
}
