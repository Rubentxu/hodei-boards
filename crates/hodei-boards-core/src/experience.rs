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
//!
//! # Layering (HDB-167)
//!
//! - `scope` — the trusted tenant/project/source identity every
//!   derived view is bound to.
//! - `focus` — shell navigation state and the pure keyboard
//!   focus list renderers draw from.
//! - `saved_queries` — conserved filters executed only over the
//!   caller's authorized slice in their own scope.
//! - `parallel_lanes` — one lane per project over the My Work
//!   rules, with homonym-safe destinations and independent
//!   Git / Boards delivery states.
//!
//! This facade keeps the work projection (tasks, filters, claim
//! roles, My Work), deep links, panel metadata and `ShellState`
//! coordination — scope/principal switches purge the cache and
//! reset the focus here — and re-exports every public item at
//! its original `experience::` path; the submodules are private.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::claims::{ClaimRecord, PRINCIPAL_SERVICE_ACCOUNT};
use crate::extension::TaskIdentity;

mod focus;
mod parallel_lanes;
mod saved_queries;
mod scope;

pub use focus::{FocusList, NavState};
pub use parallel_lanes::{
    build_parallel_work, lane_accessible_label, open_parallel_detail, parallel_lane_by_id,
    parallel_stable_key, parse_parallel_stable_key, refresh_parallel_lane, BoardsDeliveryView,
    GitDeliveryView, GitRefView, ParallelTaskView, ParallelWorkView, ProjectLaneInput,
    ProjectLaneView, TaskWorkContextView, BOARDS_CONFLICT, BOARDS_NOT_RECORDED, BOARDS_PENDING,
    BOARDS_SYNCED, BOARDS_UNKNOWN, GIT_CONFIRMED, GIT_INTEGRATED, GIT_NOT_RECORDED, GIT_REJECTED,
    GIT_REQUESTED, GIT_UNKNOWN,
};
pub use saved_queries::{execute_saved_query, SavedQuery};
pub use scope::ExperienceScope;

use scope::valid_token;

/// DTO schema version emitted by the experience rules.
pub const EXPERIENCE_SCHEMA_VERSION: u32 = 1;

/// Scheme of the stable task deep link (`boards://account/source/TASK-1`).
pub const DEEP_LINK_SCHEME: &str = "boards://";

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
    /// Only tasks without any assignee (HDB-312), when true. Distinct
    /// from `unassigned_iteration_only`: board «Sin asignar» matches
    /// tasks with no assignee, whatever their iteration.
    #[serde(default, skip_serializing_if = "is_false")]
    pub without_assignee_only: bool,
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
        if self.without_assignee_only
            && task
                .assignees
                .iter()
                .any(|candidate| !candidate.trim().is_empty())
        {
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

/// Maximum derived views one shell caches (HDB-307). Beyond this
/// bound the least recently used entry is evicted on `put`.
pub const SHELL_STATE_MAX_ENTRIES: usize = 256;

/// Maximum estimated cache bytes one shell retains (HDB-307).
/// The estimate charges key, scope/principal tags and payload
/// bytes; a single entry estimated above the bound is not stored.
pub const SHELL_STATE_MAX_BYTES: usize = 4 * 1024 * 1024;

/// One cached derived view, tagged with the scope and principal
/// that produced it so a stale entry can never be served across
/// a scope or principal change, even before any purge runs.
#[derive(Debug, Clone, Eq)]
struct CachedView {
    scope: ExperienceScope,
    principal: String,
    payload: String,
    /// Write/read recency tick (LRU). Interior cell so `get`
    /// refreshes recency through its immutable borrow.
    last_used: std::cell::Cell<u64>,
}

impl PartialEq for CachedView {
    fn eq(&self, other: &Self) -> bool {
        // Recency is bookkeeping, not identity (HDB-307).
        self.scope == other.scope
            && self.principal == other.principal
            && self.payload == other.payload
    }
}

impl CachedView {
    fn estimated_bytes(&self, key: &str) -> usize {
        key.len() + self.principal.len() + self.payload.len() + self.scope.estimated_bytes()
    }
}

impl ExperienceScope {
    fn estimated_bytes(&self) -> usize {
        // Declared estimate (HDB-307): account + project + source
        // identifier lengths; no field is retained twice.
        self.account.len()
            + self.project_id.as_ref().map_or(0, String::len)
            + self.source_id.len()
    }
}

/// Long-lived shell state: current scope and principal, derived
/// view caches and the focus list. Changing tenant, project,
/// source or principal purges every derived entry and resets the
/// focus list, so no data from the previous scope survives in
/// the new view (AC1).
#[derive(Debug, Clone)]
pub struct ShellState {
    scope: ExperienceScope,
    principal: String,
    cache: BTreeMap<String, CachedView>,
    /// Running estimated cache bytes (HDB-307), kept in sync by
    /// `put`/`purge_derived`; excluded from equality.
    cache_bytes: usize,
    /// Recency tick source (HDB-307); excluded from equality.
    tick: std::cell::Cell<u64>,
    focus: FocusList,
}

impl PartialEq for ShellState {
    fn eq(&self, other: &Self) -> bool {
        self.scope == other.scope
            && self.principal == other.principal
            && self.cache == other.cache
            && self.focus == other.focus
    }
}

impl Eq for ShellState {}

impl ShellState {
    /// A fresh shell for one scope and principal, empty and loading.
    #[must_use]
    pub fn new(scope: ExperienceScope, principal: impl Into<String>) -> Self {
        Self {
            scope,
            principal: principal.into(),
            cache: BTreeMap::new(),
            cache_bytes: 0,
            tick: std::cell::Cell::new(0),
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

    /// Estimated derived-view bytes currently retained (HDB-307).
    #[must_use]
    pub fn cache_bytes(&self) -> usize {
        self.cache_bytes
    }

    fn next_tick(&self) -> u64 {
        let tick = self.tick.get() + 1;
        self.tick.set(tick);
        tick
    }

    /// Caches one derived view under the current scope/principal.
    ///
    /// Bounded (HDB-307): at most [`SHELL_STATE_MAX_ENTRIES`]
    /// entries and [`SHELL_STATE_MAX_BYTES`] estimated bytes are
    /// retained; overflow evicts the least recently used entry.
    /// An entry estimated above the byte bound alone is dropped
    /// (any previous value under the key is removed).
    pub fn put(&mut self, key: impl Into<String>, payload: impl Into<String>) {
        let key = key.into();
        let entry = CachedView {
            scope: self.scope.clone(),
            principal: self.principal.clone(),
            payload: payload.into(),
            last_used: std::cell::Cell::new(self.next_tick()),
        };
        let estimated = entry.estimated_bytes(&key);
        if let Some(previous) = self.cache.insert(key.clone(), entry) {
            self.cache_bytes = self
                .cache_bytes
                .saturating_sub(previous.estimated_bytes(&key));
        }
        if estimated > SHELL_STATE_MAX_BYTES {
            if let Some(removed) = self.cache.remove(&key) {
                self.cache_bytes = self
                    .cache_bytes
                    .saturating_sub(removed.estimated_bytes(&key));
            }
            return;
        }
        self.cache_bytes += estimated;
        self.evict_overflow();
    }

    fn evict_overflow(&mut self) {
        while self.cache.len() > SHELL_STATE_MAX_ENTRIES
            || self.cache_bytes > SHELL_STATE_MAX_BYTES
        {
            let Some((oldest_key, _)) = self
                .cache
                .iter()
                .min_by_key(|(_, entry)| entry.last_used.get())
                .map(|(key, entry)| (key.clone(), entry.last_used.get()))
            else {
                break;
            };
            if let Some(removed) = self.cache.remove(&oldest_key) {
                self.cache_bytes = self
                    .cache_bytes
                    .saturating_sub(removed.estimated_bytes(&oldest_key));
            }
        }
    }

    /// Reads a cached view only when it was produced under the
    /// current scope and principal. A hit refreshes recency.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        let entry = self.cache.get(key)?;
        if entry.scope != self.scope || entry.principal != self.principal {
            return None;
        }
        entry.last_used.set(self.next_tick());
        Some(entry.payload.as_str())
    }

    fn purge_derived(&mut self) -> usize {
        let purged = self.cache.len();
        self.cache.clear();
        self.cache_bytes = 0;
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
mod tests;
