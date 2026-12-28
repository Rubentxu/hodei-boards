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
///
/// `lane` is an optional parallel-view discriminator (HDB-95): two
/// homonym destinations can share account, source and visible task
/// id, so the lane token distinguishes their generated links. It
/// is absent from links generated outside homonym groups, and
/// older three-segment links parse with `lane: None` unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeepLink {
    /// Verified account / tenant boundary.
    pub account: String,
    /// Stable source identifier inside the account.
    pub source_id: String,
    /// Parallel lane discriminator, when the destination needs it
    /// to stay distinct from a homonym.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lane: Option<String>,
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
            lane: None,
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

    /// Canonical wire form `boards://account/source/TASK-1[@incarnation]`,
    /// or `boards://account/source/LANE/TASK-1[@incarnation]` when a
    /// lane discriminator is present (homonym destinations).
    #[must_use]
    pub fn format(&self) -> String {
        let task = match &self.incarnation {
            Some(incarnation) => format!("{}@{incarnation}", self.task_id),
            None => self.task_id.clone(),
        };
        match &self.lane {
            Some(lane) => format!(
                "{DEEP_LINK_SCHEME}{}/{}/{lane}/{task}",
                self.account, self.source_id
            ),
            None => format!(
                "{DEEP_LINK_SCHEME}{}/{}/{task}",
                self.account, self.source_id
            ),
        }
    }

    /// Parses the canonical wire form, with or without the lane
    /// segment: links generated before lanes existed keep parsing
    /// with `lane: None`.
    pub fn parse(value: &str) -> Result<Self, DeepLinkError> {
        let rest = value
            .trim()
            .strip_prefix(DEEP_LINK_SCHEME)
            .ok_or(DeepLinkError::Invalid)?;
        let segments: Vec<&str> = rest.split('/').collect();
        let (account, source_id, lane, task_part) = match segments.as_slice() {
            [account, source_id, task] => (
                (*account).to_string(),
                (*source_id).to_string(),
                None,
                (*task).to_string(),
            ),
            [account, source_id, lane, task] => (
                (*account).to_string(),
                (*source_id).to_string(),
                Some((*lane).to_string()),
                (*task).to_string(),
            ),
            _ => return Err(DeepLinkError::Invalid),
        };
        if lane.as_deref().is_some_and(|lane| !valid_token(lane)) {
            return Err(DeepLinkError::Invalid);
        }
        let (task_id, incarnation) = match task_part.split_once('@') {
            Some((task, incarnation)) => (task.to_string(), Some(incarnation.to_string())),
            None => (task_part, None),
        };
        let link = Self {
            account,
            source_id,
            lane,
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
    /// becomes an existence oracle across scopes. This primitive
    /// checks account/source/task only: it does not verify the
    /// optional lane discriminator. Callers opening lane-carrying
    /// links must pin the lane first (parallel composition, see
    /// [`open_parallel_detail`] for the stable-key pin) — opening
    /// on scope alone would silently jump between homonyms.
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

// ---------------------------------------------------------------------------
// Parallel projects over My Work (HDB-95 / DIST-UX1): one lane per
// project, homonym-safe destinations and independent Git / Boards
// delivery states. The lane builder reuses the My Work rules above
// per project; it never widens the authorized slice it receives.
// ---------------------------------------------------------------------------

/// Git delivery headline when no push was ever recorded here.
pub const GIT_NOT_RECORDED: &str = "not-recorded";
/// Git delivery: a push was requested but nothing verified it.
pub const GIT_REQUESTED: &str = "requested";
/// Git delivery: the remote ref was observed at the expected commit.
pub const GIT_CONFIRMED: &str = "confirmed";
/// Git delivery: a merge of the published commit stands integrated.
pub const GIT_INTEGRATED: &str = "integrated";
/// Git delivery: the remote proved the ref was not published.
pub const GIT_REJECTED: &str = "rejected";
/// Git delivery: the outcome could not be observed. Never a success.
pub const GIT_UNKNOWN: &str = "unknown";

/// Boards delivery when the local surface observed no pending
/// proposal, draft or prepared operation for the project.
pub const BOARDS_SYNCED: &str = "synced";
/// Boards delivery: work waits to be applied or published in Boards.
pub const BOARDS_PENDING: &str = "pending";
/// Boards delivery: a candidate conflicts with the current state.
pub const BOARDS_CONFLICT: &str = "conflict";
/// Boards delivery: the pending state could not be observed.
pub const BOARDS_UNKNOWN: &str = "unknown";
/// Boards delivery when no Boards surface was composed here.
pub const BOARDS_NOT_RECORDED: &str = "not-recorded";

/// Publication state of one remote ref inside a Git delivery view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitRefView {
    /// Remote ref name (`refs/heads/...`).
    pub remote_ref: String,
    /// Ref publication state (`requested`, `confirmed`,
    /// `integrated`, `rejected` or `unknown`).
    pub state: String,
    /// Commit expected on the remote ref, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_commit: Option<String>,
}

/// Git-side delivery state of one project lane (DIST-GIT3). It is
/// copied verbatim into the view: published in Git never implies
/// synced in Boards, and the reverse never holds either.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitDeliveryView {
    /// Headline state: `not-recorded`, `requested`, `confirmed`,
    /// `integrated`, `rejected` or `unknown`.
    pub state: String,
    /// Per-ref states when the registry recorded them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<GitRefView>,
    /// Plain coverage statement (never a credential-bearing locator).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl GitDeliveryView {
    /// A lane whose Git surface recorded no push attempt.
    #[must_use]
    pub fn not_recorded(detail: impl Into<String>) -> Self {
        Self {
            state: GIT_NOT_RECORDED.to_string(),
            refs: Vec::new(),
            detail: Some(detail.into()),
        }
    }
}

/// Boards-side delivery state of one project lane (DIST-SYN5
/// pending work). Independent from the Git state by construction:
/// both are inputs, neither is derived from the other.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoardsDeliveryView {
    /// `synced`, `pending`, `conflict`, `unknown` or `not-recorded`.
    pub state: String,
    /// Items waiting to be applied or published in Boards.
    #[serde(default, skip_serializing_if = "is_zero_usize")]
    pub pending_items: usize,
    /// Plain coverage statement.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

fn is_zero_usize(value: &usize) -> bool {
    *value == 0
}

impl BoardsDeliveryView {
    /// A lane with no pending Boards work observed.
    #[must_use]
    pub fn synced(detail: impl Into<String>) -> Self {
        Self {
            state: BOARDS_SYNCED.to_string(),
            pending_items: 0,
            detail: Some(detail.into()),
        }
    }

    /// A lane whose Boards pending state was not composed here.
    #[must_use]
    pub fn not_recorded(detail: impl Into<String>) -> Self {
        Self {
            state: BOARDS_NOT_RECORDED.to_string(),
            pending_items: 0,
            detail: Some(detail.into()),
        }
    }
}

/// Session and worktree context of one task, adapted by the caller
/// (claim holder session, DIST-WT1 task-worktree manifest). Labels
/// only: they name where the work happens, never grant access.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskWorkContextView {
    /// Session reference holding or serving the task, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Worktree label (branch and path), when one is bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
}

/// Already-authorized input of one project lane. `lane_id` is the
/// stable discriminator the caller assigns per destination (a
/// tenant/project/source token, or a repository token in the local
/// profile where homonym projects share one scope): display names
/// may collide, lane identities never do within one view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectLaneInput {
    /// Stable lane discriminator token (no `/`, `@` or whitespace).
    pub lane_id: String,
    /// Human project name; may collide with another lane.
    pub display_name: String,
    /// Owning authorized scope of every task in this lane.
    pub scope: ExperienceScope,
    /// Repository label (path or source HRN), when known.
    pub repository: Option<String>,
    /// Git delivery state of the project, kept independent.
    pub git: GitDeliveryView,
    /// Boards delivery state of the project, kept independent.
    pub boards: BoardsDeliveryView,
    /// Authorized tasks of this project only.
    pub tasks: Vec<WorkTaskInput>,
    /// Claim records of this lane's tasks, keyed by task id.
    pub claims: BTreeMap<String, Option<ClaimRecord>>,
    /// Whether this lane's claim dimension was actually read.
    pub claims_known: bool,
    /// Session/worktree context per task id, when adapted.
    pub task_contexts: BTreeMap<String, TaskWorkContextView>,
}

/// One My Work task inside a project lane, with its stable parallel
/// key and the accessible label a screen reader speaks. The label
/// always carries the lane disambiguator, so two homonym projects
/// (same name, same task id) never announce identically.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParallelTaskView {
    /// Shared work view with the three roles kept apart.
    #[serde(flatten)]
    pub item: WorkItemView,
    /// Stable key `account/source/project/lane/task`.
    pub stable_key: String,
    /// Spoken label distinguishing the destination without a mouse.
    pub accessible_label: String,
    /// Stable deep link by task identity within the lane scope.
    pub deep_link: String,
    /// Session reference, when adapted for this task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Worktree label, when bound to this task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Repository label of the owning lane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
}

/// One project lane of the parallel view: project, repository and
/// its tasks, with Git and Boards delivery states side by side.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectLaneView {
    /// Stable lane discriminator token.
    pub lane_id: String,
    /// Human project name (may collide across lanes).
    pub display_name: String,
    /// Authorized scope owning the lane.
    pub scope: ExperienceScope,
    /// Repository label, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Git publication state, independent from Boards.
    pub git: GitDeliveryView,
    /// Boards pending state, independent from Git.
    pub boards: BoardsDeliveryView,
    /// Spoken label distinguishing this destination.
    pub accessible_label: String,
    /// Whether another lane shares this display name (homonym).
    pub is_homonym: bool,
    /// The principal's tasks in this lane, in My Work order.
    pub tasks: Vec<ParallelTaskView>,
}

/// Parallel My Work: the principal's work across several projects
/// at once, one lane per project, input order preserved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParallelWorkView {
    /// DTO schema version.
    pub schema_version: u32,
    /// Asking principal the roles are projected for.
    pub principal: String,
    /// Project lanes in caller order.
    pub lanes: Vec<ProjectLaneView>,
}

/// Spoken, keyboard-equivalent label of one destination: display
/// name plus the full disambiguator. Two lanes with the same
/// display name still announce differently whenever their tenant,
/// source, project or lane token differs.
#[must_use]
pub fn lane_accessible_label(display_name: &str, scope: &ExperienceScope, lane_id: &str) -> String {
    format!(
        "{display_name}, account {}, source {}, project {}, lane {}",
        scope.account,
        scope.source_id,
        scope.project_id.as_deref().unwrap_or("-"),
        lane_id
    )
}

/// Stable parallel key of one task: `account/source/project/lane/task`.
#[must_use]
pub fn parallel_stable_key(scope: &ExperienceScope, lane_id: &str, task_id: &str) -> String {
    format!(
        "{}/{}/{}/{lane_id}/{task_id}",
        scope.account,
        scope.source_id,
        scope.project_id.as_deref().unwrap_or("-")
    )
}

/// Parses a parallel stable key into its scope, lane and task id.
/// Returns `None` for malformed text (the caller's own input).
#[must_use]
pub fn parse_parallel_stable_key(value: &str) -> Option<(ExperienceScope, String, String)> {
    let mut parts = value.trim().split('/');
    let account = parts.next()?;
    let source_id = parts.next()?;
    let project = parts.next()?;
    let lane_id = parts.next()?;
    let task_id = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let project_id = if project == "-" {
        None
    } else {
        Some(project.to_string())
    };
    let scope = ExperienceScope::new(account, project_id, source_id)?;
    if !valid_token(lane_id) || !valid_token(task_id) {
        return None;
    }
    Some((scope, lane_id.to_string(), task_id.to_string()))
}

/// Builds the parallel My Work view from already-authorized lane
/// inputs. Each lane reuses [`build_my_work`], so assignee, claim
/// holder and agent execution stay apart exactly as in the single
/// project view. Tasks whose own scope differs from their lane
/// scope are dropped: a lane can never smuggle another project's
/// task under its label. Git and Boards states are copied
/// verbatim, side by side, never derived from each other.
#[must_use]
pub fn build_parallel_work(
    lanes: &[ProjectLaneInput],
    principal: &str,
    filter: &WorkFilter,
    now_unix: i64,
) -> ParallelWorkView {
    let mut name_counts: BTreeMap<String, usize> = BTreeMap::new();
    for lane in lanes {
        *name_counts
            .entry(lane.display_name.trim().to_lowercase())
            .or_default() += 1;
    }
    let lane_views = lanes
        .iter()
        .map(|lane| {
            let owned: Vec<WorkTaskInput> = lane
                .tasks
                .iter()
                .filter(|task| task.scope == lane.scope)
                .cloned()
                .collect();
            let items = build_my_work(
                &owned,
                &lane.claims,
                lane.claims_known,
                principal,
                filter,
                now_unix,
            );
            let accessible_label =
                lane_accessible_label(&lane.display_name, &lane.scope, &lane.lane_id);
            let is_homonym = name_counts
                .get(lane.display_name.trim().to_lowercase().as_str())
                .is_some_and(|count| *count > 1);
            let tasks = items
                .into_iter()
                .map(|item| {
                    let stable_key = parallel_stable_key(&lane.scope, &lane.lane_id, &item.task_id);
                    // Homonym destinations share account/source/task,
                    // so their generated links carry the lane token;
                    // lone lanes keep the classic three-segment form.
                    let deep_link = DeepLink {
                        account: lane.scope.account.clone(),
                        source_id: lane.scope.source_id.clone(),
                        lane: is_homonym.then(|| lane.lane_id.clone()),
                        task_id: item.task_id.clone(),
                        incarnation: None,
                    }
                    .format();
                    let context = lane.task_contexts.get(&item.task_id);
                    ParallelTaskView {
                        accessible_label: format!(
                            "{}, task {}: {}",
                            accessible_label, item.task_id, item.title
                        ),
                        session: context.and_then(|value| value.session.clone()),
                        worktree: context.and_then(|value| value.worktree.clone()),
                        repository: lane.repository.clone(),
                        item,
                        stable_key,
                        deep_link,
                    }
                })
                .collect();
            ProjectLaneView {
                lane_id: lane.lane_id.clone(),
                display_name: lane.display_name.clone(),
                scope: lane.scope.clone(),
                repository: lane.repository.clone(),
                git: lane.git.clone(),
                boards: lane.boards.clone(),
                accessible_label,
                is_homonym,
                tasks,
            }
        })
        .collect();
    ParallelWorkView {
        schema_version: EXPERIENCE_SCHEMA_VERSION,
        principal: principal.to_string(),
        lanes: lane_views,
    }
}

/// Opens one task detail pinned to its authorized destination: the
/// stable key must name the task and the pinned scope must own it.
/// A homonym task in another lane — same display name, same task
/// id — never satisfies the pin, and every failure beyond a
/// malformed key answers the same `NotFound` (no oracle).
pub fn open_parallel_detail<'a>(
    view: &'a ParallelWorkView,
    stable_key: &str,
    pinned_scope: &ExperienceScope,
) -> Result<&'a ParallelTaskView, DeepLinkError> {
    let (key_scope, _lane_id, _task_id) =
        parse_parallel_stable_key(stable_key).ok_or(DeepLinkError::Invalid)?;
    if key_scope != *pinned_scope {
        return Err(DeepLinkError::NotFound);
    }
    view.lanes
        .iter()
        .flat_map(|lane| lane.tasks.iter())
        .find(|task| task.stable_key == stable_key && task.item.scope == *pinned_scope)
        .ok_or(DeepLinkError::NotFound)
}

/// Replaces exactly the lane identified by `refreshed.lane_id` and
/// scope, leaving every other lane untouched. Returns 1 when a
/// lane was replaced, 0 when no lane matched (view unchanged), so
/// resolving one project's conflict never refreshes the rest.
pub fn refresh_parallel_lane(view: &mut ParallelWorkView, refreshed: ProjectLaneView) -> usize {
    let Some(slot) = view
        .lanes
        .iter_mut()
        .find(|lane| lane.lane_id == refreshed.lane_id && lane.scope == refreshed.scope)
    else {
        return 0;
    };
    *slot = refreshed;
    // A lane rebuilt on its own cannot see its homonym siblings, so
    // its flag arrives as a lone lane's `false`. Homonym status is a
    // property of the whole view: recompute it after replacement
    // instead of trusting the refreshed lane's stale flag.
    recompute_homonym_flags(&mut view.lanes);
    1
}

/// Recomputes every lane's `is_homonym` from the display names
/// present in `lanes` (case-insensitive, trimmed).
fn recompute_homonym_flags(lanes: &mut [ProjectLaneView]) {
    let mut name_counts: BTreeMap<String, usize> = BTreeMap::new();
    for lane in lanes.iter() {
        *name_counts
            .entry(lane.display_name.trim().to_lowercase())
            .or_default() += 1;
    }
    for lane in lanes.iter_mut() {
        lane.is_homonym = name_counts
            .get(lane.display_name.trim().to_lowercase().as_str())
            .is_some_and(|count| *count > 1);
    }
}

/// Finds one lane by its stable discriminator token.
#[must_use]
pub fn parallel_lane_by_id<'a>(
    view: &'a ParallelWorkView,
    lane_id: &str,
) -> Option<&'a ProjectLaneView> {
    view.lanes.iter().find(|lane| lane.lane_id == lane_id)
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

    fn lane_input(
        lane_id: &str,
        account: &str,
        title: &str,
        git_state: &str,
        boards: BoardsDeliveryView,
    ) -> ProjectLaneInput {
        let here = scope(account, Some("acme"), "src-acme");
        let mut only = task("TASK-1", &["alice"], &here);
        only.title = title.to_string();
        ProjectLaneInput {
            lane_id: lane_id.to_string(),
            display_name: "Acme".to_string(),
            scope: here,
            repository: Some(format!("/repos/{lane_id}")),
            git: GitDeliveryView {
                state: git_state.to_string(),
                refs: Vec::new(),
                detail: None,
            },
            boards,
            tasks: vec![only],
            claims: BTreeMap::new(),
            claims_known: true,
            task_contexts: BTreeMap::new(),
        }
    }

    fn homonym_view() -> (ParallelWorkView, ExperienceScope, ExperienceScope) {
        let scope_a = scope("tenant-a", Some("acme"), "src-acme");
        let scope_b = scope("tenant-b", Some("acme"), "src-acme");
        let view = build_parallel_work(
            &[
                lane_input(
                    "lane-a",
                    "tenant-a",
                    "Work of A",
                    GIT_CONFIRMED,
                    BoardsDeliveryView {
                        state: BOARDS_PENDING.to_string(),
                        pending_items: 2,
                        detail: None,
                    },
                ),
                lane_input(
                    "lane-b",
                    "tenant-b",
                    "Work of B",
                    GIT_REQUESTED,
                    BoardsDeliveryView::synced("nothing pending"),
                ),
            ],
            "alice",
            &WorkFilter::default(),
            100,
        );
        (view, scope_a, scope_b)
    }

    #[test]
    fn parallel_homonym_tenants_announce_distinct_destinations() {
        let (view, scope_a, scope_b) = homonym_view();
        assert_eq!(view.lanes.len(), 2);
        assert!(view.lanes.iter().all(|lane| lane.is_homonym));
        assert_ne!(
            view.lanes[0].accessible_label, view.lanes[1].accessible_label,
            "homonym lanes must not announce identically"
        );
        assert!(view.lanes[0].accessible_label.contains("tenant-a"));
        assert!(view.lanes[1].accessible_label.contains("tenant-b"));
        let task_a = &view.lanes[0].tasks[0];
        let task_b = &view.lanes[1].tasks[0];
        assert_eq!(task_a.item.task_id, task_b.item.task_id);
        assert_ne!(task_a.stable_key, task_b.stable_key);
        assert_ne!(task_a.accessible_label, task_b.accessible_label);
        assert!(task_a.accessible_label.contains("tenant-a"));
        assert!(task_b.accessible_label.contains("tenant-b"));
        assert_eq!(task_a.item.scope, scope_a);
        assert_eq!(task_b.item.scope, scope_b);
    }

    #[test]
    fn parallel_detail_stays_pinned_to_the_authorized_destination() {
        let (view, scope_a, scope_b) = homonym_view();
        let key_b = view.lanes[1].tasks[0].stable_key.clone();
        let opened = open_parallel_detail(&view, &key_b, &scope_b).expect("pinned open");
        assert_eq!(opened.item.title, "Work of B");
        assert_eq!(opened.item.scope, scope_b);
        // The homonym pin never resolves across destinations.
        assert_eq!(
            open_parallel_detail(&view, &key_b, &scope_a),
            Err(DeepLinkError::NotFound)
        );
        let key_a = view.lanes[0].tasks[0].stable_key.clone();
        assert_eq!(
            open_parallel_detail(&view, &key_a, &scope_b),
            Err(DeepLinkError::NotFound)
        );
        assert_eq!(
            open_parallel_detail(&view, "not-a-key", &scope_a),
            Err(DeepLinkError::Invalid)
        );
        assert_eq!(
            open_parallel_detail(&view, "tenant-a/src-acme/acme/lane-a/TASK-9", &scope_a),
            Err(DeepLinkError::NotFound)
        );
    }

    #[test]
    fn parallel_git_and_boards_states_are_independent() {
        let (view, _, _) = homonym_view();
        // Published in Git and pending in Boards at the same time.
        assert_eq!(view.lanes[0].git.state, GIT_CONFIRMED);
        assert_eq!(view.lanes[0].boards.state, BOARDS_PENDING);
        assert_eq!(view.lanes[0].boards.pending_items, 2);
        // Requested in Git while Boards is synced: neither state
        // leaks into the other in either direction.
        assert_eq!(view.lanes[1].git.state, GIT_REQUESTED);
        assert_eq!(view.lanes[1].boards.state, BOARDS_SYNCED);
    }

    #[test]
    fn parallel_refresh_replaces_only_the_affected_lane() {
        let (mut view, scope_a, _) = homonym_view();
        let untouched_b = view.lanes[1].clone();
        let refreshed = build_parallel_work(
            &[lane_input(
                "lane-a",
                "tenant-a",
                "Work of A revised",
                GIT_CONFIRMED,
                BoardsDeliveryView::synced("resolved"),
            )],
            "alice",
            &WorkFilter::default(),
            200,
        )
        .lanes
        .into_iter()
        .next()
        .expect("refreshed lane");
        // The refreshed lane was built alone, so its own flag says
        // `false`; the view-level recompute must restore it.
        assert!(!refreshed.is_homonym, "lone-built lane starts flagless");
        assert_eq!(refresh_parallel_lane(&mut view, refreshed), 1);
        assert!(
            view.lanes[0].is_homonym,
            "refreshed lane keeps homonym flag"
        );
        assert!(view.lanes[1].is_homonym, "sibling lane keeps homonym flag");
        assert_eq!(view.lanes[0].tasks[0].item.title, "Work of A revised");
        assert_eq!(view.lanes[0].scope, scope_a);
        assert_eq!(
            view.lanes[1], untouched_b,
            "the other project must not refresh"
        );

        let before = view.clone();
        let mut unknown = before.lanes[0].clone();
        unknown.lane_id = "lane-z".to_string();
        assert_eq!(refresh_parallel_lane(&mut view, unknown), 0);
        assert_eq!(view, before);
    }

    #[test]
    fn parallel_homonym_deep_links_carry_lane_and_old_links_still_parse() {
        let (view, _, _) = homonym_view();
        let task_a = &view.lanes[0].tasks[0];
        let task_b = &view.lanes[1].tasks[0];
        // Homonym links differ by their lane segment.
        assert_eq!(task_a.deep_link, "boards://tenant-a/src-acme/lane-a/TASK-1");
        assert_eq!(task_b.deep_link, "boards://tenant-b/src-acme/lane-b/TASK-1");
        assert_ne!(task_a.deep_link, task_b.deep_link);
        let parsed_a = DeepLink::parse(&task_a.deep_link).expect("parse lane link");
        assert_eq!(parsed_a.lane.as_deref(), Some("lane-a"));
        assert_eq!(parsed_a.task_id, "TASK-1");
        assert_eq!(parsed_a.format(), task_a.deep_link);

        // Links generated before lanes existed parse unchanged.
        let legacy = DeepLink::parse("boards://local/src-a/TASK-1@inc-1").expect("parse legacy");
        assert_eq!(legacy.lane, None);
        assert_eq!(legacy.format(), "boards://local/src-a/TASK-1@inc-1");
        let legacy_lane =
            DeepLink::parse("boards://local/src-a/lane-x/TASK-2@inc-9").expect("parse lane+inc");
        assert_eq!(legacy_lane.lane.as_deref(), Some("lane-x"));
        assert_eq!(legacy_lane.incarnation.as_deref(), Some("inc-9"));
        assert_eq!(
            DeepLink::parse("boards://local/src-a/bad lane/TASK-1"),
            Err(DeepLinkError::Invalid)
        );

        // A lone (non-homonym) lane keeps the classic form.
        let solo = build_parallel_work(
            &[lane_input(
                "lane-a",
                "tenant-a",
                "Solo work",
                GIT_CONFIRMED,
                BoardsDeliveryView::synced("ok"),
            )],
            "alice",
            &WorkFilter::default(),
            100,
        );
        assert!(!solo.lanes[0].is_homonym);
        assert_eq!(
            solo.lanes[0].tasks[0].deep_link,
            "boards://tenant-a/src-acme/TASK-1"
        );
    }

    #[test]
    fn parallel_lane_drops_tasks_from_a_foreign_scope() {
        let mut lane = lane_input(
            "lane-a",
            "tenant-a",
            "Work of A",
            GIT_CONFIRMED,
            BoardsDeliveryView::synced("ok"),
        );
        let foreign = scope("tenant-b", Some("acme"), "src-acme");
        let mut smuggled = task("TASK-2", &["alice"], &foreign);
        smuggled.title = "Smuggled".to_string();
        lane.tasks.push(smuggled);
        let view = build_parallel_work(&[lane], "alice", &WorkFilter::default(), 100);
        let ids: Vec<&str> = view.lanes[0]
            .tasks
            .iter()
            .map(|task| task.item.task_id.as_str())
            .collect();
        assert_eq!(ids, ["TASK-1"]);
    }

    #[test]
    fn tenant_switch_purges_derived_state_but_focus_survives_refresh_within_scope() {
        let tenant_a = scope("tenant-a", Some("acme"), "src-acme");
        let tenant_b = scope("tenant-b", Some("acme"), "src-acme");
        let mut shell = ShellState::new(tenant_a.clone(), "alice");
        shell.put("my-work", "TASK-1 of tenant-a");
        shell.put("query:open-mine", "saved view of tenant-a");
        shell.focus_mut().set_ready(vec![
            "TASK-1".to_string(),
            "TASK-2".to_string(),
            "TASK-3".to_string(),
        ]);
        shell.focus_mut().move_next();
        assert!(shell.focus_mut().toggle_mark_focused());
        assert_eq!(shell.focus().focused_id(), Some("TASK-2"));
        assert_eq!(shell.get("my-work"), Some("TASK-1 of tenant-a"));

        // Refresh inside the same scope keeps the selection by id
        // (not by index), keeps marks still present and drops the
        // vanished ones, and leaves the cached views served.
        shell
            .focus_mut()
            .set_ready(vec!["TASK-3".to_string(), "TASK-2".to_string()]);
        assert_eq!(shell.focus().state(), NavState::Ready);
        assert_eq!(shell.focus().focused_id(), Some("TASK-2"));
        assert_eq!(shell.focus().focused_index(), Some(1));
        assert_eq!(shell.focus().marked_ids(), ["TASK-2"]);
        assert_eq!(shell.get("my-work"), Some("TASK-1 of tenant-a"));
        assert_eq!(shell.get("query:open-mine"), Some("saved view of tenant-a"));

        // The saved query of tenant-a never widens into tenant-b:
        // executed over a mixed authorized slice it only returns
        // its own scope.
        let query = SavedQuery::new(
            "open-mine",
            "Open mine",
            "alice",
            tenant_a.clone(),
            WorkFilter::default(),
        )
        .expect("query");
        let authorized = vec![
            task("TASK-1", &["alice"], &tenant_a),
            task("TASK-9", &["alice"], &tenant_b),
        ];
        let hits = execute_saved_query(&query, &authorized, &BTreeMap::new(), true, "alice", 100);
        let hit_ids: Vec<&str> = hits.iter().map(|item| item.task_id.as_str()).collect();
        assert_eq!(hit_ids, ["TASK-1"]);
        assert_eq!(hits[0].scope, tenant_a);

        // Changing tenant purges every derived view and resets the
        // focus list before the new scope is shown: nothing from
        // tenant-a survives, and the principal is unchanged.
        let purged = shell.switch_scope(tenant_b.clone());
        assert_eq!(purged, 2);
        assert_eq!(shell.scope(), &tenant_b);
        assert_eq!(shell.principal(), "alice");
        assert_eq!(shell.cache_len(), 0);
        assert_eq!(shell.get("my-work"), None);
        assert_eq!(shell.get("query:open-mine"), None);
        assert_eq!(shell.focus().state(), NavState::Loading);
        assert!(shell.focus().items().is_empty());
        assert_eq!(shell.focus().focused_id(), None);
        assert!(shell.focus().marked_ids().is_empty());

        // The new tenant loads its own selection and cache from
        // scratch, and a principal switch purges them again.
        shell.focus_mut().set_ready(vec!["TASK-9".to_string()]);
        assert_eq!(shell.focus().focused_id(), Some("TASK-9"));
        shell.put("my-work", "TASK-9 of tenant-b");
        assert_eq!(shell.get("my-work"), Some("TASK-9 of tenant-b"));
        let purged = shell.switch_principal("bob");
        assert_eq!(purged, 1);
        assert_eq!(shell.principal(), "bob");
        assert_eq!(shell.get("my-work"), None);
        assert_eq!(shell.focus().state(), NavState::Loading);
    }
}
