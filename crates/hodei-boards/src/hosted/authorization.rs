//! Declared schema, policy bundles, trusted scope and the single
//! hosted evaluator. Split verbatim from `hosted.rs` (HDB-157);
//! the public facade re-exports every item at `hosted::`.

use std::sync::{Arc, RwLock};

use cedar_policy::Entities;
use hodei_authz::cedar::CedarAuthorizer;
use hodei_authz::hrn_mapper::HrnCedarMapper;
use hodei_authz::{
    ActionId as AuthzActionId, AttributeValue, Attributes, AuthorizationOutcome,
    AuthorizationRequest, Authorizer, ResourceRef, VerifiedContext,
};
use hodei_boards_backlog::decisions::Decision;
use hodei_boards_backlog::documents::Document;
use hodei_boards_backlog::search::document_key;
use hodei_boards_core::{HRN_BACKLOG_SOURCE_TYPE, HRN_PROJECT_TYPE, HRN_SERVICE};
use hodei_hrn::{ActionId as HrnActionId, Hrn};
use serde_json::{json, Value};

use crate::authz::{
    ACTION_READ, ACTION_READ_PROJECT, ACTION_READ_SOURCE, ACTION_WRITE, ACTION_WRITE_PROJECT,
    ACTION_WRITE_SOURCE, DEFAULT_PARTITION, DEFAULT_REGION,
};
use crate::registry::ScopeSelection;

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
    /// A cursor points behind the retained event window: events the
    /// client has not seen were pruned (HDB-307). The client must
    /// resync without a cursor instead of replaying.
    CursorExpired,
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
            Self::CursorExpired => f.write_str("cursor expired; resync required"),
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
    /// in response; [`crate::hosted::HostedQueryService::publish`] does both.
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
