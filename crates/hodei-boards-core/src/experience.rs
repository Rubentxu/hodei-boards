//! Work-experience rules (HDB-39 / UX-01): scope, work roles, saved
//! queries, deep links and shell navigation state.
//!
//! This module is the single pure rules engine behind every work
//! experience surface (CLI, local API and TUI): the composition
//! crate only adapts already-authorized data into these inputs, so
//! people and agents can never diverge into two rule engines.
//! Authorization itself stays with the caller: every function here
//! receives only the tasks the principal may already see, and a
//! saved query or a deep link never widens that slice.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::claims::{ClaimRecord, PRINCIPAL_SERVICE_ACCOUNT};
use crate::extension::TaskIdentity;

/// DTO schema version emitted by the experience rules.
pub const EXPERIENCE_SCHEMA_VERSION: u32 = 1;

/// Scheme of the stable task deep link (`boards://account/source/TASK-1`).
pub const DEEP_LINK_SCHEME: &str = "boards://";

/// The trusted scope of the shell: tenant account, project and source.
///
/// Every derived view (lists, caches, saved-query results, panels)
/// is bound to one scope. Switching scope purges derived state so
/// nothing from the previous scope survives in the new view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExperienceScope {
    /// Verified account / tenant boundary.
    pub account: String,
    /// Project identifier inside the account, when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Stable source identifier inside the account.
    pub source_id: String,
}

fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| !c.is_whitespace() && !c.is_control() && c != '/' && c != '@')
}

impl ExperienceScope {
    /// Builds a scope, refusing empty or malformed identity tokens.
    #[must_use]
    pub fn new(
        account: impl Into<String>,
        project_id: Option<String>,
        source_id: impl Into<String>,
    ) -> Option<Self> {
        let account = account.into();
        let source_id = source_id.into();
        if !valid_token(&account) || !valid_token(&source_id) {
            return None;
        }
        if let Some(project) = &project_id {
            if !valid_token(project) {
                return None;
            }
        }
        Some(Self {
            account,
            project_id,
            source_id,
        })
    }
}

/// Planning extension state of a task whose portable block was read:
/// `absent` (no block), `known` (version 1 interpreted),
/// `unknown-version` or `unparseable` (declared, never interpreted
/// as empty planning).
pub const PLANNING_STATE_ABSENT: &str = "absent";

/// Planning state for a version-1 block that was interpreted.
pub const PLANNING_STATE_KNOWN: &str = "known";

/// Planning state for a block declaring an unsupported version.
pub const PLANNING_STATE_UNKNOWN_VERSION: &str = "unknown-version";

/// Planning state for a block that could not be parsed.
pub const PLANNING_STATE_UNPARSEABLE: &str = "unparseable";

fn default_planning_state() -> String {
    PLANNING_STATE_ABSENT.to_string()
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// One task adapted from an already-authorized corpus.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkTaskInput {
    /// Visible task identifier.
    pub id: String,
    /// Task title.
    pub title: String,
    /// Task status as written.
    pub status: String,
    /// Human assignees (without a leading `@`).
    pub assignees: Vec<String>,
    /// Labels as written.
    pub labels: Vec<String>,
    /// Milestone identifier or title, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<String>,
    /// Scope that owns the task.
    pub scope: ExperienceScope,
    /// Optional team from the portable planning extension (UX-02).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Optional work type from the portable planning extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_type: Option<String>,
    /// Optional iteration identifier from the portable extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<String>,
    /// Whether the planning extension was absent, known, an unknown
    /// version or unparseable. Only `known` fields may be grouped;
    /// any other state declares the dimension not interpreted.
    #[serde(default = "default_planning_state")]
    pub planning_state: String,
    /// Native parent task identifier (hierarchy), when any. This is
    /// the baseline `parent_task_id`, never a dependency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    /// Direct native dependency identifiers, as written.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
}

/// Filter of a work listing or a saved query. An empty filter
/// matches every authorized task in scope.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkFilter {
    /// Accepted statuses (empty accepts any).
    #[serde(default)]
    pub statuses: Vec<String>,
    /// Required assignee, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    /// Required label, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Required milestone, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub milestone: Option<String>,
    /// Case-insensitive text matched against id and title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Required planning team (UX-02), when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Required planning work type (UX-02), when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_type: Option<String>,
    /// Required planning iteration (UX-02), when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<String>,
    /// Only tasks without a planning iteration (UX-02), when true.
    #[serde(default, skip_serializing_if = "is_false")]
    pub unassigned_iteration_only: bool,
}

/// Normalizes a principal or assignee spelling for comparison:
/// trims whitespace, drops one leading `@` and lowercases.
#[must_use]
pub fn normalize_principal(value: &str) -> String {
    value.trim().trim_start_matches('@').to_lowercase()
}

pub(crate) fn eq_ci(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

impl WorkFilter {
    /// Whether the (already authorized) task passes every clause.
    #[must_use]
    pub fn matches(&self, task: &WorkTaskInput) -> bool {
        if !self.statuses.is_empty()
            && !self
                .statuses
                .iter()
                .any(|status| eq_ci(status, &task.status))
        {
            return false;
        }
        if let Some(assignee) = &self.assignee {
            let wanted = normalize_principal(assignee);
            if !task
                .assignees
                .iter()
                .any(|candidate| normalize_principal(candidate) == wanted)
            {
                return false;
            }
        }
        if let Some(label) = &self.label {
            if !task.labels.iter().any(|candidate| eq_ci(candidate, label)) {
                return false;
            }
        }
        if let Some(milestone) = &self.milestone {
            match &task.milestone {
                Some(candidate) if eq_ci(candidate, milestone) => {}
                _ => return false,
            }
        }
        if let Some(text) = &self.text {
            let needle = text.trim().to_lowercase();
            if !needle.is_empty()
                && !task.id.to_lowercase().contains(&needle)
                && !task.title.to_lowercase().contains(&needle)
            {
                return false;
            }
        }
        if let Some(team) = &self.team {
            match &task.team {
                Some(candidate) if eq_ci(candidate, team) => {}
                _ => return false,
            }
        }
        if let Some(work_type) = &self.work_type {
            match &task.work_type {
                Some(candidate) if eq_ci(candidate, work_type) => {}
                _ => return false,
            }
        }
        if let Some(iteration) = &self.iteration {
            match &task.iteration {
                Some(candidate) if eq_ci(candidate, iteration) => {}
                _ => return false,
            }
        }
        if self.unassigned_iteration_only && task.iteration.is_some() {
            return false;
        }
        true
    }
}

/// Claim dimension of one work item, projected from the shared
/// claim record. The holder is a claim holder, never an assignee:
/// the two roles are serialized in separate fields on purpose.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimRoleView {
    /// `none`, `unknown`, `released`, `expired`,
    /// `held-by-principal` or `held-by-other`.
    pub state: String,
    /// Recorded holder subject, when the caller may expose it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_subject: Option<String>,
    /// Recorded holder principal kind, when exposed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder_kind: Option<String>,
    /// Fencing generation, when a record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation: Option<u64>,
    /// Lease expiry (Unix seconds), when a record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_expires_at_unix: Option<i64>,
    /// Effective claim provider, when a record exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

impl ClaimRoleView {
    fn blank(state: &str) -> Self {
        Self {
            state: state.to_string(),
            holder_subject: None,
            holder_kind: None,
            generation: None,
            lease_expires_at_unix: None,
            provider: None,
        }
    }

    /// Whether the principal currently holds the claim.
    #[must_use]
    pub fn held_by_principal(&self) -> bool {
        self.state == "held-by-principal"
    }
}

/// Reference to an agent execution holding the claim: a
/// service-account holder different from the asking principal.
/// It is a reference for inspection, never a role of the principal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentExecutionRef {
    /// Stable reference to the executing agent (`agent:<subject>`).
    pub reference: String,
    /// Agent holder subject.
    pub holder_subject: String,
    /// Agent holder principal kind.
    pub holder_kind: String,
    /// Fencing generation of the agent-held claim.
    pub generation: u64,
}

/// One work item with its three roles kept apart: human assignee,
/// claim holder and agent execution are distinct fields and
/// distinct `roles` entries, never merged into one another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkItemView {
    /// Visible task identifier.
    pub task_id: String,
    /// Task title.
    pub title: String,
    /// Task status as written.
    pub status: String,
    /// Owning scope.
    pub scope: ExperienceScope,
    /// Whether the asking principal is a human assignee.
    pub is_assignee: bool,
    /// Claim-holder dimension from the shared claim record.
    pub claim_role: ClaimRoleView,
    /// Agent-execution reference, when a service account holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_execution: Option<AgentExecutionRef>,
    /// Distinct role entries: `assignee`, `claim-holder`,
    /// `agent-execution`.
    pub roles: Vec<String>,
    /// Optional planning team (UX-02), when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Optional planning work type (UX-02), when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_type: Option<String>,
    /// Optional planning iteration (UX-02), when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<String>,
    /// Planning extension state (`absent`, `known`,
    /// `unknown-version`, `unparseable`).
    #[serde(default = "default_planning_state")]
    pub planning_state: String,
    /// Native parent task identifier (hierarchy), when any. Kept
    /// apart from dependencies: a parent is not a blocker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_task_id: Option<String>,
    /// Direct native dependency identifiers, as written. Kept
    /// apart from the parent link.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<String>,
}

/// Projects the claim dimension for `principal` at `now_unix`.
/// `claims_known == false` declares the dimension unknown (for
/// example a hosted profile without a composed claim service)
/// instead of inventing a free or held state.
#[must_use]
pub fn claim_role_view(
    claim: Option<&ClaimRecord>,
    claims_known: bool,
    principal: &str,
    now_unix: i64,
) -> ClaimRoleView {
    if !claims_known {
        return ClaimRoleView::blank("unknown");
    }
    let Some(record) = claim else {
        return ClaimRoleView::blank("none");
    };
    let mut view = ClaimRoleView {
        state: String::new(),
        holder_subject: record.holder_subject.clone(),
        holder_kind: record.holder_kind.clone(),
        generation: Some(record.generation),
        lease_expires_at_unix: Some(record.lease_expires_at_unix),
        provider: Some(record.provider.clone()),
    };
    if record.status != "active" {
        view.state = "released".to_string();
    } else if !record.blocks_succession_at(now_unix) {
        view.state = "expired".to_string();
    } else {
        let mine = record
            .holder_subject
            .as_deref()
            .is_some_and(|holder| normalize_principal(holder) == normalize_principal(principal));
        view.state = if mine {
            "held-by-principal"
        } else {
            "held-by-other"
        }
        .to_string();
    }
    view
}

/// Projects one authorized task into its work view for `principal`.
#[must_use]
pub fn project_work_item(
    task: &WorkTaskInput,
    claim: Option<&ClaimRecord>,
    claims_known: bool,
    principal: &str,
    now_unix: i64,
) -> WorkItemView {
    let wanted = normalize_principal(principal);
    let is_assignee = task
        .assignees
        .iter()
        .any(|candidate| normalize_principal(candidate) == wanted);
    let claim_role = claim_role_view(claim, claims_known, principal, now_unix);
    let agent_execution = match (&claim_role.holder_subject, &claim_role.holder_kind) {
        (Some(holder), Some(kind))
            if claim_role.state == "held-by-other"
                && kind == PRINCIPAL_SERVICE_ACCOUNT
                && normalize_principal(holder) != wanted =>
        {
            Some(AgentExecutionRef {
                reference: format!("agent:{holder}"),
                holder_subject: holder.clone(),
                holder_kind: kind.clone(),
                generation: claim_role.generation.unwrap_or(0),
            })
        }
        _ => None,
    };
    let mut roles = Vec::new();
    if is_assignee {
        roles.push("assignee".to_string());
    }
    if claim_role.held_by_principal() {
        roles.push("claim-holder".to_string());
    }
    if agent_execution.is_some() {
        roles.push("agent-execution".to_string());
    }
    WorkItemView {
        task_id: task.id.clone(),
        title: task.title.clone(),
        status: task.status.clone(),
        scope: task.scope.clone(),
        is_assignee,
        claim_role,
        agent_execution,
        roles,
        team: task.team.clone(),
        work_type: task.work_type.clone(),
        iteration: task.iteration.clone(),
        planning_state: task.planning_state.clone(),
        parent_task_id: task.parent_task_id.clone(),
        dependencies: task.dependencies.clone(),
    }
}

/// Builds My Work: authorized tasks where the principal is a human
/// assignee or currently holds the claim, narrowed by `filter`.
/// An agent execution by somebody else never includes the task by
/// itself; it stays visible only as its own reference field.
#[must_use]
pub fn build_my_work(
    authorized: &[WorkTaskInput],
    claims: &BTreeMap<String, Option<ClaimRecord>>,
    claims_known: bool,
    principal: &str,
    filter: &WorkFilter,
    now_unix: i64,
) -> Vec<WorkItemView> {
    let mut items: Vec<WorkItemView> = authorized
        .iter()
        .filter(|task| filter.matches(task))
        .map(|task| {
            let claim = claims.get(&task.id).and_then(|record| record.as_ref());
            project_work_item(task, claim, claims_known, principal, now_unix)
        })
        .filter(|item| item.is_assignee || item.claim_role.held_by_principal())
        .collect();
    items.sort_by(|left, right| left.task_id.cmp(&right.task_id));
    items
}

/// Errors of deep-link parsing and authorization at open time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeepLinkError {
    /// The link text is malformed (the caller's own input).
    Invalid,
    /// Scope mismatch or task not visible: one uniform absence,
    /// never an oracle about existence in another scope.
    NotFound,
}

impl fmt::Display for DeepLinkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("deep link is malformed"),
            Self::NotFound => f.write_str("task not found"),
        }
    }
}

impl std::error::Error for DeepLinkError {}

/// Stable deep link by task identity: account, source, visible
/// task id and optional incarnation — the fields of the shared
/// `TaskIdentity`, so a saved link keeps meaning across surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeepLink {
    /// Verified account / tenant boundary.
    pub account: String,
    /// Stable source identifier inside the account.
    pub source_id: String,
    /// Visible task identifier.
    pub task_id: String,
    /// Persistent incarnation token, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<String>,
}

impl DeepLink {
    /// Builds a deep link from a task identity.
    #[must_use]
    pub fn from_identity(identity: &TaskIdentity) -> Option<Self> {
        identity.validate().ok()?;
        Some(Self {
            account: identity.account.clone(),
            source_id: identity.source_id.clone(),
            task_id: identity.task_id.clone(),
            incarnation: identity.incarnation.clone(),
        })
    }

    /// The shared task identity carried by this link.
    #[must_use]
    pub fn task_identity(&self) -> TaskIdentity {
        TaskIdentity {
            account: self.account.clone(),
            source_id: self.source_id.clone(),
            task_id: self.task_id.clone(),
            incarnation: self.incarnation.clone(),
        }
    }

    /// Canonical wire form `boards://account/source/TASK-1[@incarnation]`.
    #[must_use]
    pub fn format(&self) -> String {
        match &self.incarnation {
            Some(incarnation) => format!(
                "{DEEP_LINK_SCHEME}{}/{}/{}@{incarnation}",
                self.account, self.source_id, self.task_id
            ),
            None => format!(
                "{DEEP_LINK_SCHEME}{}/{}/{}",
                self.account, self.source_id, self.task_id
            ),
        }
    }

    /// Parses the canonical wire form.
    pub fn parse(value: &str) -> Result<Self, DeepLinkError> {
        let rest = value
            .trim()
            .strip_prefix(DEEP_LINK_SCHEME)
            .ok_or(DeepLinkError::Invalid)?;
        let mut parts = rest.split('/');
        let account = parts.next().ok_or(DeepLinkError::Invalid)?.to_string();
        let source_id = parts.next().ok_or(DeepLinkError::Invalid)?.to_string();
        let task_part = parts.next().ok_or(DeepLinkError::Invalid)?.to_string();
        if parts.next().is_some() {
            return Err(DeepLinkError::Invalid);
        }
        let (task_id, incarnation) = match task_part.split_once('@') {
            Some((task, incarnation)) => (task.to_string(), Some(incarnation.to_string())),
            None => (task_part, None),
        };
        let link = Self {
            account,
            source_id,
            task_id,
            incarnation,
        };
        link.task_identity()
            .validate()
            .map_err(|_| DeepLinkError::Invalid)?;
        Ok(link)
    }

    /// Authorizes the link at open time against the current scope
    /// and the caller's authorized task ids. Scope mismatch and
    /// invisibility answer the same `NotFound`: the link never
    /// becomes an existence oracle across scopes.
    pub fn authorize(
        &self,
        current_scope: &ExperienceScope,
        authorized_task_ids: &[String],
    ) -> Result<String, DeepLinkError> {
        if self.account != current_scope.account || self.source_id != current_scope.source_id {
            return Err(DeepLinkError::NotFound);
        }
        if !authorized_task_ids
            .iter()
            .any(|candidate| candidate == &self.task_id)
        {
            return Err(DeepLinkError::NotFound);
        }
        Ok(self.task_id.clone())
    }
}

/// A saved query: filter plus the scope it was saved against.
/// Visibility of this definition grants nothing by itself;
/// execution always runs over the caller's authorized slice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedQuery {
    /// Stable query identifier chosen by its owner.
    pub id: String,
    /// Human title.
    pub title: String,
    /// Owner principal that saved the query.
    pub owner: String,
    /// Scope the query conserves and executes against.
    pub scope: ExperienceScope,
    /// Conserved filter.
    #[serde(default)]
    pub filter: WorkFilter,
}

impl SavedQuery {
    /// Builds a saved query, refusing malformed identifiers.
    #[must_use]
    pub fn new(
        id: impl Into<String>,
        title: impl Into<String>,
        owner: impl Into<String>,
        scope: ExperienceScope,
        filter: WorkFilter,
    ) -> Option<Self> {
        let id = id.into();
        if !valid_token(&id) {
            return None;
        }
        Some(Self {
            id,
            title: title.into(),
            owner: owner.into(),
            scope,
            filter,
        })
    }
}

/// Executes a saved query for `principal` over `authorized` tasks.
///
/// Only tasks that are both inside the query scope and present in
/// the caller's authorized slice can appear: knowing or seeing the
/// query definition never grants access to its data. The executor
/// (not the query owner) is `principal`, so role fields describe
/// the person asking now.
#[must_use]
pub fn execute_saved_query(
    query: &SavedQuery,
    authorized: &[WorkTaskInput],
    claims: &BTreeMap<String, Option<ClaimRecord>>,
    claims_known: bool,
    principal: &str,
    now_unix: i64,
) -> Vec<WorkItemView> {
    let mut items: Vec<WorkItemView> = authorized
        .iter()
        .filter(|task| task.scope == query.scope && query.filter.matches(task))
        .map(|task| {
            let claim = claims.get(&task.id).and_then(|record| record.as_ref());
            project_work_item(task, claim, claims_known, principal, now_unix)
        })
        .collect();
    items.sort_by(|left, right| left.task_id.cmp(&right.task_id));
    items
}

/// Provenance of one panel section shown by the shell: which
/// shared service produced it, its coverage status, the observed
/// revision when known and a plain coverage statement. Panels
/// embed the services' own DTOs; this metadata never summarizes
/// them editorially on a second path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelMeta {
    /// Source service identifier (for example `context-capsule`).
    pub source: String,
    /// `complete`, `partial` or `unknown`.
    pub status: String,
    /// Observed revision of the source, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    /// Plain coverage statement (never a server path).
    pub coverage: String,
}

/// Loading/empty/error/ready state of a shell list, shared by
/// every surface so the states mean the same everywhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavState {
    /// Data is being loaded; no stale items are shown.
    Loading,
    /// Items are present and navigable.
    Ready,
    /// Loaded successfully with no items.
    Empty,
    /// Loading failed; the error is shown instead of stale data.
    Error,
}

impl NavState {
    /// Stable label of the state.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::Empty => "empty",
            Self::Error => "error",
        }
    }
}

/// Keyboard focus list: the pure navigation state behind the
/// shell lists (visible focus, clamped movement, bulk marks).
/// Renderers only draw `focused_index`; all movement rules live
/// here so keyboard journeys are testable without a terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FocusList {
    state: NavState,
    items: Vec<String>,
    focused: Option<usize>,
    marked: BTreeSet<String>,
    error: Option<String>,
}

impl Default for FocusList {
    fn default() -> Self {
        Self::new_loading()
    }
}

impl FocusList {
    /// A fresh list in the loading state, showing nothing stale.
    #[must_use]
    pub fn new_loading() -> Self {
        Self {
            state: NavState::Loading,
            items: Vec::new(),
            focused: None,
            marked: BTreeSet::new(),
            error: None,
        }
    }

    /// Current list state.
    #[must_use]
    pub const fn state(&self) -> NavState {
        self.state
    }

    /// Failure message while in the error state.
    #[must_use]
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Visible item ids in display order.
    #[must_use]
    pub fn items(&self) -> &[String] {
        &self.items
    }

    /// Index a renderer must draw as the visible focus.
    #[must_use]
    pub const fn focused_index(&self) -> Option<usize> {
        self.focused
    }

    /// Focused item id, when the list is ready.
    #[must_use]
    pub fn focused_id(&self) -> Option<&str> {
        self.focused
            .and_then(|index| self.items.get(index))
            .map(String::as_str)
    }

    /// Marks kept for bulk operations, sorted.
    #[must_use]
    pub fn marked_ids(&self) -> Vec<String> {
        self.marked.iter().cloned().collect()
    }

    /// Whether `id` is marked for a bulk operation.
    #[must_use]
    pub fn is_marked(&self, id: &str) -> bool {
        self.marked.contains(id)
    }

    /// Enters the loading state and drops every item and mark.
    pub fn set_loading(&mut self) {
        self.state = NavState::Loading;
        self.items.clear();
        self.focused = None;
        self.marked.clear();
        self.error = None;
    }

    /// Enters the error state; stale items and marks never survive
    /// into it.
    pub fn set_error(&mut self, message: impl Into<String>) {
        self.state = NavState::Error;
        self.items.clear();
        self.focused = None;
        self.marked.clear();
        self.error = Some(message.into());
    }

    /// Loads a fresh item set. Focus stays on the same id when it
    /// is still present, otherwise it clamps into range; marks for
    /// vanished ids are dropped. An empty set is the empty state.
    pub fn set_ready(&mut self, items: Vec<String>) {
        let previous = self.focused_id().map(str::to_string);
        let previous_index = self.focused.unwrap_or(0);
        self.marked.retain(|id| items.contains(id));
        self.items = items;
        self.error = None;
        if self.items.is_empty() {
            self.state = NavState::Empty;
            self.focused = None;
            return;
        }
        self.state = NavState::Ready;
        self.focused = Some(match previous {
            Some(id) => self
                .items
                .iter()
                .position(|candidate| *candidate == id)
                .unwrap_or_else(|| previous_index.min(self.items.len() - 1)),
            None => 0,
        });
    }

    fn move_by(&mut self, delta: i64) {
        if self.state != NavState::Ready {
            return;
        }
        let len = self.items.len() as i64;
        if len == 0 {
            return;
        }
        let current = self.focused.unwrap_or(0) as i64;
        self.focused = Some((current + delta).clamp(0, len - 1) as usize);
    }

    /// Moves focus one item down (clamped at the end).
    pub fn move_next(&mut self) {
        self.move_by(1);
    }

    /// Moves focus one item up (clamped at the start).
    pub fn move_prev(&mut self) {
        self.move_by(-1);
    }

    /// Moves focus by a page of `delta` items (clamped).
    pub fn move_page(&mut self, delta: i64) {
        self.move_by(delta);
    }

    /// Focuses the first item.
    pub fn move_home(&mut self) {
        if self.state == NavState::Ready && !self.items.is_empty() {
            self.focused = Some(0);
        }
    }

    /// Focuses the last item.
    pub fn move_end(&mut self) {
        if self.state == NavState::Ready && !self.items.is_empty() {
            self.focused = Some(self.items.len() - 1);
        }
    }

    /// Toggles the bulk mark of the focused item; returns the new
    /// mark state (`false` when nothing is focused).
    pub fn toggle_mark_focused(&mut self) -> bool {
        let Some(id) = self.focused_id().map(str::to_string) else {
            return false;
        };
        if self.marked.contains(&id) {
            self.marked.remove(&id);
            false
        } else {
            self.marked.insert(id);
            true
        }
    }

    /// Toggles the bulk mark of `id` when it is in the list.
    pub fn toggle_mark(&mut self, id: &str) -> bool {
        if !self.items.iter().any(|candidate| candidate == id) {
            return false;
        }
        if self.marked.contains(id) {
            self.marked.remove(id);
            false
        } else {
            self.marked.insert(id.to_string());
            true
        }
    }
}

/// One cached derived view, tagged with the scope and principal
/// that produced it so a stale entry can never be served across
/// a scope or principal change, even before any purge runs.
#[derive(Debug, Clone, PartialEq, Eq)]
struct CachedView {
    scope: ExperienceScope,
    principal: String,
    payload: String,
}

/// Long-lived shell state: current scope and principal, derived
/// view caches and the focus list. Changing tenant, project,
/// source or principal purges every derived entry and resets the
/// focus list, so no data from the previous scope survives in
/// the new view (AC1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellState {
    scope: ExperienceScope,
    principal: String,
    cache: BTreeMap<String, CachedView>,
    focus: FocusList,
}

impl ShellState {
    /// A fresh shell for one scope and principal, empty and loading.
    #[must_use]
    pub fn new(scope: ExperienceScope, principal: impl Into<String>) -> Self {
        Self {
            scope,
            principal: principal.into(),
            cache: BTreeMap::new(),
            focus: FocusList::new_loading(),
        }
    }

    /// Current scope.
    #[must_use]
    pub fn scope(&self) -> &ExperienceScope {
        &self.scope
    }

    /// Current principal.
    #[must_use]
    pub fn principal(&self) -> &str {
        &self.principal
    }

    /// Focus list of the shell.
    #[must_use]
    pub fn focus(&self) -> &FocusList {
        &self.focus
    }

    /// Mutable focus list (renderers drive it from key events).
    pub fn focus_mut(&mut self) -> &mut FocusList {
        &mut self.focus
    }

    /// Number of derived views currently cached.
    #[must_use]
    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    /// Caches one derived view under the current scope/principal.
    pub fn put(&mut self, key: impl Into<String>, payload: impl Into<String>) {
        let entry = CachedView {
            scope: self.scope.clone(),
            principal: self.principal.clone(),
            payload: payload.into(),
        };
        self.cache.insert(key.into(), entry);
    }

    /// Reads a cached view only when it was produced under the
    /// current scope and principal.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        let entry = self.cache.get(key)?;
        if entry.scope != self.scope || entry.principal != self.principal {
            return None;
        }
        Some(entry.payload.as_str())
    }

    fn purge_derived(&mut self) -> usize {
        let purged = self.cache.len();
        self.cache.clear();
        self.focus.set_loading();
        purged
    }

    /// Switches tenant/project/source: every derived cache entry
    /// and the focus list are purged before the new scope is
    /// shown, so the previous scope cannot leak into the view.
    /// Returns how many cache entries were purged.
    pub fn switch_scope(&mut self, scope: ExperienceScope) -> usize {
        let purged = self.purge_derived();
        self.scope = scope;
        purged
    }

    /// Switches the acting principal with the same purge rule:
    /// views derived for the previous principal are never served
    /// to the next one. Returns the purged entry count.
    pub fn switch_principal(&mut self, principal: impl Into<String>) -> usize {
        let purged = self.purge_derived();
        self.principal = principal.into();
        purged
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PRINCIPAL_LOCAL, PRINCIPAL_SERVICE_ACCOUNT, PROVIDER_COMPATIBLE_FILE};

    fn scope(account: &str, project: Option<&str>, source: &str) -> ExperienceScope {
        ExperienceScope::new(account, project.map(str::to_string), source).expect("scope")
    }

    fn task(id: &str, assignees: &[&str], scope: &ExperienceScope) -> WorkTaskInput {
        WorkTaskInput {
            id: id.to_string(),
            title: format!("Title {id}"),
            status: "To Do".to_string(),
            assignees: assignees.iter().map(|value| value.to_string()).collect(),
            labels: Vec::new(),
            milestone: None,
            scope: scope.clone(),
            team: None,
            work_type: None,
            iteration: None,
            planning_state: PLANNING_STATE_ABSENT.to_string(),
            parent_task_id: None,
            dependencies: Vec::new(),
        }
    }

    fn claim(task_id: &str, holder: &str, kind: &str, status: &str, expires: i64) -> ClaimRecord {
        ClaimRecord {
            scope: task_id.to_string(),
            provider: PROVIDER_COMPATIBLE_FILE.to_string(),
            status: status.to_string(),
            holder_subject: Some(holder.to_string()),
            holder_kind: Some(kind.to_string()),
            holder_account: None,
            generation: 3,
            lease_expires_at_unix: expires,
            observed_revision: None,
            quarantined: false,
            unresolved_operations: 0,
        }
    }

    #[test]
    fn my_work_distinguishes_assignee_claim_holder_and_agent_execution() {
        let here = scope("local", Some("proj-a"), "src-a");
        let tasks = vec![
            task("TASK-1", &["alice"], &here),
            task("TASK-2", &["bob"], &here),
            task("TASK-3", &["bob"], &here),
            task("TASK-4", &["carol"], &here),
        ];
        let mut claims = BTreeMap::new();
        claims.insert(
            "TASK-1".to_string(),
            Some(claim("TASK-1", "bob", PRINCIPAL_LOCAL, "active", 9_999)),
        );
        claims.insert(
            "TASK-2".to_string(),
            Some(claim("TASK-2", "alice", PRINCIPAL_LOCAL, "active", 9_999)),
        );
        claims.insert(
            "TASK-3".to_string(),
            Some(claim(
                "TASK-3",
                "agent-1",
                PRINCIPAL_SERVICE_ACCOUNT,
                "active",
                9_999,
            )),
        );
        claims.insert("TASK-4".to_string(), None);

        let mine = build_my_work(&tasks, &claims, true, "alice", &WorkFilter::default(), 100);
        let ids: Vec<&str> = mine.iter().map(|item| item.task_id.as_str()).collect();
        assert_eq!(ids, ["TASK-1", "TASK-2"]);
        assert_eq!(mine[0].roles, ["assignee"]);
        assert_eq!(mine[0].claim_role.state, "held-by-other");
        assert_eq!(mine[0].claim_role.holder_subject.as_deref(), Some("bob"));
        assert!(mine[0].agent_execution.is_none());
        assert_eq!(mine[1].roles, ["claim-holder"]);
        assert!(!mine[1].is_assignee);
        assert_eq!(mine[1].claim_role.state, "held-by-principal");

        // The agent-held task is not Alice's work, and the agent is
        // a separate reference, never her claim or assignment.
        let agent_view = project_work_item(
            &tasks[2],
            claims.get("TASK-3").and_then(|record| record.as_ref()),
            true,
            "alice",
            100,
        );
        assert_eq!(agent_view.roles, ["agent-execution"]);
        assert!(!agent_view.is_assignee);
        assert_eq!(agent_view.claim_role.state, "held-by-other");
        let agent = agent_view.agent_execution.expect("agent reference");
        assert_eq!(agent.reference, "agent:agent-1");
        assert_eq!(agent.generation, 3);
    }

    #[test]
    fn unknown_claims_declare_unknown_and_still_include_assignee() {
        let here = scope("local", Some("proj-a"), "src-a");
        let tasks = vec![task("TASK-1", &["alice"], &here)];
        let mine = build_my_work(
            &tasks,
            &BTreeMap::new(),
            false,
            "alice",
            &WorkFilter::default(),
            100,
        );
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].claim_role.state, "unknown");
        assert_eq!(mine[0].roles, ["assignee"]);
    }

    #[test]
    fn saved_query_execution_needs_scope_and_authorized_slice() {
        let here = scope("local", Some("proj-a"), "src-a");
        let other = scope("local", Some("proj-b"), "src-b");
        let authorized = vec![
            task("TASK-1", &["alice"], &here),
            task("TASK-2", &["alice"], &other),
        ];
        let query = SavedQuery::new(
            "open-mine",
            "Open mine",
            "alice",
            here.clone(),
            WorkFilter::default(),
        )
        .expect("query");
        // Bob executes Alice's visible query: only the authorized,
        // in-scope slice comes back, projected for Bob now.
        let hits = execute_saved_query(&query, &authorized, &BTreeMap::new(), true, "bob", 100);
        let ids: Vec<&str> = hits.iter().map(|item| item.task_id.as_str()).collect();
        assert_eq!(ids, ["TASK-1"]);
        assert!(!hits[0].is_assignee);
        // With an empty authorized slice the same query leaks nothing.
        let none = execute_saved_query(&query, &[], &BTreeMap::new(), true, "bob", 100);
        assert!(none.is_empty());
    }

    #[test]
    fn deep_link_authorizes_at_open_without_oracle() {
        let here = scope("local", Some("proj-a"), "src-a");
        let identity = TaskIdentity {
            account: "local".to_string(),
            source_id: "src-a".to_string(),
            task_id: "TASK-1".to_string(),
            incarnation: Some("inc-1".to_string()),
        };
        let link = DeepLink::from_identity(&identity).expect("link");
        assert_eq!(link.format(), "boards://local/src-a/TASK-1@inc-1");
        let parsed = DeepLink::parse(&link.format()).expect("parse");
        assert_eq!(parsed, link);
        let visible = vec!["TASK-1".to_string()];
        assert_eq!(parsed.authorize(&here, &visible).expect("open"), "TASK-1");
        // Another scope and a withheld task answer identically.
        let other = scope("tenant-b", Some("proj-a"), "src-a");
        assert_eq!(
            parsed.authorize(&other, &visible),
            Err(DeepLinkError::NotFound)
        );
        assert_eq!(parsed.authorize(&here, &[]), Err(DeepLinkError::NotFound));
        assert_eq!(DeepLink::parse("nope"), Err(DeepLinkError::Invalid));
    }

    #[test]
    fn shell_scope_switch_purges_caches_and_focus() {
        let first = scope("local", Some("proj-a"), "src-a");
        let second = scope("local", Some("proj-b"), "src-b");
        let mut shell = ShellState::new(first, "alice");
        shell.put("my-work", "TASK-1 secret of A");
        shell.put("panels:TASK-1", "context of A");
        shell.focus_mut().set_ready(vec!["TASK-1".to_string()]);
        assert!(shell.focus_mut().toggle_mark_focused());
        assert_eq!(shell.get("my-work"), Some("TASK-1 secret of A"));

        let purged = shell.switch_scope(second);
        assert_eq!(purged, 2);
        assert_eq!(shell.cache_len(), 0);
        assert_eq!(shell.get("my-work"), None);
        assert_eq!(shell.get("panels:TASK-1"), None);
        assert!(shell.focus().items().is_empty());
        assert!(shell.focus().marked_ids().is_empty());
        assert_eq!(shell.focus().state(), NavState::Loading);

        shell.put("my-work", "TASK-9 of B");
        let purged = shell.switch_principal("bob");
        assert_eq!(purged, 1);
        assert_eq!(shell.get("my-work"), None);
    }

    #[test]
    fn focus_list_keyboard_journey_and_bulk_marks() {
        let mut list = FocusList::new_loading();
        assert_eq!(list.state(), NavState::Loading);
        list.move_next();
        assert_eq!(list.focused_index(), None);

        list.set_ready(vec![
            "TASK-1".to_string(),
            "TASK-2".to_string(),
            "TASK-3".to_string(),
        ]);
        assert_eq!(list.focused_id(), Some("TASK-1"));
        list.move_next();
        list.move_next();
        list.move_next();
        assert_eq!(list.focused_id(), Some("TASK-3"));
        list.move_prev();
        assert_eq!(list.focused_id(), Some("TASK-2"));
        list.move_home();
        assert_eq!(list.focused_id(), Some("TASK-1"));
        list.move_end();
        assert_eq!(list.focused_id(), Some("TASK-3"));
        list.move_page(-10);
        assert_eq!(list.focused_id(), Some("TASK-1"));

        assert!(list.toggle_mark_focused());
        list.move_next();
        assert!(list.toggle_mark_focused());
        assert_eq!(list.marked_ids(), ["TASK-1", "TASK-2"]);
        assert!(!list.toggle_mark("TASK-9"));

        // Refresh keeps focus by id and drops vanished marks.
        list.set_ready(vec!["TASK-2".to_string(), "TASK-4".to_string()]);
        assert_eq!(list.focused_id(), Some("TASK-2"));
        assert_eq!(list.marked_ids(), ["TASK-2"]);

        // Error state never shows stale items or marks.
        list.set_error("load failed");
        assert_eq!(list.state(), NavState::Error);
        assert!(list.items().is_empty());
        assert!(list.marked_ids().is_empty());

        list.set_ready(Vec::new());
        assert_eq!(list.state(), NavState::Empty);
        assert_eq!(list.focused_index(), None);
    }
}
