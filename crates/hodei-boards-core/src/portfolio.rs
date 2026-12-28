//! Multi-project portfolio rules (HDB-41 / UX-03): one global
//! key per task, blockers and unlockable results across authorized
//! sources, and per-source coverage with the served revision.
//!
//! This module is a pure overlay over services that already exist:
//! tasks arrive already authorized per source (the caller applies
//! the shell/hosted scope, exactly like planning does), dependency
//! readiness follows the same direct-dependency semantics as the
//! backlog readiness index, portable identities come from EXT-01
//! (`TaskIdentity` / deep links / global HRN ids), and coverage
//! states mirror the HST-04 federation contract. Nothing here
//! creates a second authority, a graph database, a global
//! scheduler or an editable copy: the view is a read projection
//! and edits are routed back to the owning source by the adapter.
//!
//! A bare task id is never an identity in a portfolio: the key is
//! always account/source/project/task/incarnation, so two sources
//! reusing the same visible id keep distinct tasks everywhere.
//!
//! The multi-worker assignment simulation (HDB-93 / DIST-PLAN2)
//! is a pure what-if over a built view: it compares assignments
//! for several workers using the view's dependency graph and the
//! caller's predicted (planned) or observed (from real events)
//! per-task files. It never assigns a task whose dependencies are
//! not satisfied inside the assignment, explains every tie-break,
//! declares duration uncertainty instead of inventing durations,
//! and acquires no reservation: effective delegation revalidates
//! its claim through the claim contract, and a file-collision
//! warning is advisory only — it neither grants nor denies
//! authority by itself.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::experience::{eq_ci, DeepLink, WorkFilter, WorkTaskInput};
use crate::extension::TaskIdentity;
use crate::federation::{CoverageStatus, GlobalWorkItemId, SourceRevision};

/// DTO schema version emitted by the portfolio rules.
pub const PORTFOLIO_SCHEMA_VERSION: u32 = 1;

/// Default maximum age of a source observation before the source
/// is declared stale (declared, never served as fresh).
pub const DEFAULT_MAX_SOURCE_AGE_SECS: u64 = 300;

/// Dependency state: resolved and completed in its owner source.
pub const DEP_RESOLVED_COMPLETED: &str = "resolved-completed";
/// Dependency state: resolved but not completed in its owner.
pub const DEP_RESOLVED_NOT_COMPLETED: &str = "resolved-not-completed";
/// Dependency state: absent, withheld or ambiguous in the
/// authorized slice (one uniform absence, never an oracle).
pub const DEP_NOT_IN_SLICE: &str = "not-in-authorized-slice";
/// Dependency state: the owning source is known to the portfolio
/// but could not be read fresh (down, denied, limited or stale),
/// so its state cannot be known and never counts as resolved.
pub const DEP_UNKNOWN_SOURCE: &str = "unknown-source";

/// Entry state: configured terminal status reached.
pub const ENTRY_COMPLETED: &str = "completed";
/// Entry state: no visible blockers and no unknowns.
pub const ENTRY_OPEN: &str = "open";
/// Entry state: at least one visible unfinished blocker.
pub const ENTRY_BLOCKED: &str = "blocked";
/// Entry state: visible blockers plus unknown dependency state.
pub const ENTRY_BLOCKED_UNKNOWN: &str = "blocked-unknown";
/// Entry state: no visible blockers, but dependency state unknown.
pub const ENTRY_UNKNOWN: &str = "unknown";

fn valid_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .chars()
            .all(|c| !c.is_whitespace() && !c.is_control() && c != '/' && c != '@')
}

/// Errors of portable-link parsing and authorization at open time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortfolioError {
    /// The link text is malformed (the caller's own input).
    Invalid,
    /// Target not visible in the authorized slice, in a down or
    /// stale source, or in another ownership: one uniform
    /// absence, never an oracle about existence elsewhere.
    NotFound,
}

impl fmt::Display for PortfolioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => f.write_str("portable link is malformed"),
            Self::NotFound => f.write_str("task not found"),
        }
    }
}

impl std::error::Error for PortfolioError {}

/// Complete global key of one portfolio task:
/// account/source/project/task/incarnation. The visible id alone
/// is never used as identity anywhere in a portfolio view.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioKey {
    /// Verified account / tenant boundary.
    pub account: String,
    /// Stable source identifier inside the account.
    pub source_id: String,
    /// Project identifier inside the source, when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Visible task identifier inside the project.
    pub task_id: String,
    /// Persistent incarnation token, when the origin carries one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incarnation: Option<String>,
}

impl PortfolioKey {
    /// Builds a key, refusing empty or malformed identity tokens.
    #[must_use]
    pub fn new(
        account: impl Into<String>,
        source_id: impl Into<String>,
        project_id: Option<String>,
        task_id: impl Into<String>,
        incarnation: Option<String>,
    ) -> Option<Self> {
        let key = Self {
            account: account.into(),
            source_id: source_id.into(),
            project_id,
            task_id: task_id.into(),
            incarnation,
        };
        if !valid_token(&key.account)
            || !valid_token(&key.source_id)
            || !valid_token(&key.task_id)
            || key.project_id.as_deref().is_some_and(|p| !valid_token(p))
            || key.incarnation.as_deref().is_some_and(|i| !valid_token(i))
        {
            return None;
        }
        Some(key)
    }

    /// Builds the key of a portable task identity (EXT-01) inside
    /// a project. An invalid identity yields `None`.
    #[must_use]
    pub fn from_identity(identity: &TaskIdentity, project_id: Option<String>) -> Option<Self> {
        identity.validate().ok()?;
        Self::new(
            identity.account.clone(),
            identity.source_id.clone(),
            project_id,
            identity.task_id.clone(),
            identity.incarnation.clone(),
        )
    }

    /// The portable task identity carried by this key (project is
    /// a portfolio dimension; the identity itself has no project).
    #[must_use]
    pub fn task_identity(&self) -> TaskIdentity {
        TaskIdentity {
            account: self.account.clone(),
            source_id: self.source_id.clone(),
            task_id: self.task_id.clone(),
            incarnation: self.incarnation.clone(),
        }
    }

    /// Stable deep link of the task (`boards://account/source/TASK[@inc]`).
    #[must_use]
    pub fn deep_link(&self) -> String {
        DeepLink {
            account: self.account.clone(),
            source_id: self.source_id.clone(),
            lane: None,
            task_id: self.task_id.clone(),
            incarnation: self.incarnation.clone(),
        }
        .format()
    }

    /// Canonical wire form
    /// `account/source/project-or-dash/task[@incarnation]`.
    #[must_use]
    pub fn canonical(&self) -> String {
        let project = self.project_id.as_deref().unwrap_or("-");
        match &self.incarnation {
            Some(incarnation) => format!(
                "{}/{}/{}/{}@{incarnation}",
                self.account, self.source_id, project, self.task_id
            ),
            None => format!(
                "{}/{}/{}/{}",
                self.account, self.source_id, project, self.task_id
            ),
        }
    }

    /// Parses the canonical wire form.
    pub fn parse(value: &str) -> Option<Self> {
        let mut parts = value.trim().split('/');
        let account = parts.next()?;
        let source_id = parts.next()?;
        let project = parts.next()?;
        let task_part = parts.next()?;
        if parts.next().is_some() {
            return None;
        }
        let (task_id, incarnation) = match task_part.split_once('@') {
            Some((task, incarnation)) => (task.to_string(), Some(incarnation.to_string())),
            None => (task_part.to_string(), None),
        };
        let project_id = if project == "-" {
            None
        } else {
            Some(project.to_string())
        };
        Self::new(account, source_id, project_id, task_id, incarnation)
    }
}

impl fmt::Display for PortfolioKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.canonical())
    }
}

/// A parsed portable reference to a task in some source: a
/// portfolio canonical key, a `boards://` deep link (EXT-01) or a
/// global HRN work-item id (HST-04). Fields a form does not carry
/// (project in a deep link, incarnation in an HRN id) stay `None`
/// and match any value; ambiguity (several incarnations, several
/// candidates) resolves to the same uniform absence as missing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlobalReference {
    /// Account boundary named by the reference.
    pub account: String,
    /// Source identifier named by the reference.
    pub source_id: String,
    /// Project identifier, when the form carries one.
    pub project_id: Option<String>,
    /// Visible task identifier named by the reference.
    pub task_id: String,
    /// Incarnation, when the form carries one.
    pub incarnation: Option<String>,
}

impl GlobalReference {
    /// Parses any supported portable form; `None` is malformed.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        let trimmed = value.trim();
        if let Ok(link) = DeepLink::parse(trimmed) {
            return Some(Self {
                account: link.account,
                source_id: link.source_id,
                project_id: None,
                task_id: link.task_id,
                incarnation: link.incarnation,
            });
        }
        if trimmed.starts_with("hrn:") {
            if let Ok(global) = GlobalWorkItemId::parse(trimmed) {
                let source_hrn = global.source_hrn();
                return Some(Self {
                    account: source_hrn.account().to_string(),
                    source_id: source_hrn.resource_path().to_string(),
                    project_id: None,
                    task_id: global.visible_id().to_string(),
                    incarnation: None,
                });
            }
            return None;
        }
        let key = PortfolioKey::parse(trimmed)?;
        Some(Self {
            account: key.account,
            source_id: key.source_id,
            project_id: key.project_id,
            task_id: key.task_id,
            incarnation: key.incarnation,
        })
    }
}

/// Read state of one portfolio source. Mirrors the HST-04
/// provider contract, plus `stale` for an observation older than
/// the accepted maximum age.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortfolioSourceState {
    /// Source read completely within the authorized scope.
    Ok,
    /// Source could not be reached or failed.
    Unavailable,
    /// The principal may not read this source (redacted).
    PermissionDenied,
    /// Provider or tenant limit exhausted.
    LimitExhausted,
    /// Last observation is older than the accepted maximum age.
    Stale,
}

impl PortfolioSourceState {
    /// Stable wire label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Unavailable => "unavailable",
            Self::PermissionDenied => "permission-denied",
            Self::LimitExhausted => "limit-exhausted",
            Self::Stale => "stale",
        }
    }

    /// Whether tasks from this source may be served as known.
    #[must_use]
    pub const fn is_servable(self) -> bool {
        matches!(self, Self::Ok)
    }
}

fn bool_is_false(value: &bool) -> bool {
    !*value
}

/// Wire form of a source revision (Git SHA or provider
/// generation, kept distinct like the federation contract).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioRevisionRef {
    /// Revision kind (`git-sha` or `provider-generation`).
    pub kind: String,
    /// Revision value (SHA or generation). For a dirty Git
    /// source this is still the HEAD SHA; the served content
    /// is declared distinct by `dirty`, never presented as
    /// contained in that SHA.
    pub value: String,
    /// Issuing provider, for provider generations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Git ref the SHA was resolved from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    /// Whether the served working tree differs from the
    /// declared revision in the source path (uncommitted
    /// content served under a HEAD declaration, explicitly
    /// marked dirty so the SHA never counts as its revision).
    #[serde(default, skip_serializing_if = "bool_is_false")]
    pub dirty: bool,
}

impl From<&SourceRevision> for PortfolioRevisionRef {
    fn from(revision: &SourceRevision) -> Self {
        Self {
            kind: revision.kind().as_str().to_string(),
            value: revision.value().to_string(),
            provider: revision.provider().map(str::to_string),
            git_ref: revision.git_ref().map(str::to_string),
            dirty: false,
        }
    }
}

/// Revision ref as declared for one served source: the HEAD
/// (or provider) value plus the dirty mark when the served
/// working tree differs from it.
fn declared_revision(revision: &SourceRevision, dirty: bool) -> PortfolioRevisionRef {
    let mut declared = PortfolioRevisionRef::from(revision);
    declared.dirty = dirty;
    declared
}

/// One task adapted from an already-authorized source corpus:
/// the shared work input plus its portable incarnation and the
/// digest of its canonical file bytes (the revision a portfolio
/// edit must present back to the owning source).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortfolioTaskInput {
    /// Shared authorized task input (scope carries ownership).
    pub task: WorkTaskInput,
    /// Persistent incarnation from the portable identity block.
    pub incarnation: Option<String>,
    /// SHA-256 of the canonical task file bytes, when read.
    pub file_revision: Option<String>,
}

/// Already-authorized input of one portfolio source. Tasks of a
/// non-servable source are never resolved against: dependents
/// stay unknown instead of resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortfolioSourceInput {
    /// Verified account / tenant boundary of the source.
    pub account: String,
    /// Stable source identifier inside the account.
    pub source_id: String,
    /// Project identifier inside the source, when bound.
    pub project_id: Option<String>,
    /// Canonical source HRN, when registry-bound (HST-04).
    pub source_hrn: Option<String>,
    /// Read state of this source observation.
    pub state: PortfolioSourceState,
    /// Revision served by this source, when known.
    pub revision: Option<SourceRevision>,
    /// Whether the content actually served differs from
    /// `revision` in the source path (a Git working tree
    /// dirty against HEAD). The tasks are still served, but
    /// the revision is declared with the dirty mark and the
    /// coverage degrades to partial: the new content is
    /// never claimed to be contained in the declared SHA.
    pub working_tree_dirty: bool,
    /// Observation instant (Unix seconds), when known.
    pub observed_at_unix: Option<i64>,
    /// Anonymous count of items withheld inside the source.
    pub withheld_items: usize,
    /// Configured statuses of the owning project, in order.
    pub configured_statuses: Vec<String>,
    /// Configured terminal status (last), when any.
    pub terminal_status: Option<String>,
    /// Configured initial status (first), when any.
    pub initial_status: Option<String>,
    /// Authorized tasks of this source.
    pub tasks: Vec<PortfolioTaskInput>,
}

/// One direct dependency of a portfolio entry, resolved against
/// the authorized slice. Bare references resolve only inside the
/// owning source; global references resolve only against their
/// named owner. `not-in-authorized-slice` covers absent,
/// withheld and ambiguous uniformly; `unknown-source` declares
/// the owning source unreadable or stale, so the dependency is
/// never presented as resolved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioDependencyRef {
    /// Dependency reference as written on the task.
    pub written: String,
    /// Canonical portfolio key when resolved, else `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_key: Option<String>,
    /// Visible task id of the resolved target, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_task_id: Option<String>,
    /// `resolved-completed`, `resolved-not-completed`,
    /// `not-in-authorized-slice` or `unknown-source`.
    pub state: String,
}

/// One authorized task in the portfolio, keyed by its complete
/// global key. Hierarchy (parent) stays apart from dependencies:
/// a parent is never a blocker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioEntry {
    /// Complete global identity (never the bare task id).
    pub key: PortfolioKey,
    /// Canonical wire form of the key (the portable portfolio link).
    pub canonical_key: String,
    /// Stable deep link (`boards://account/source/TASK[@inc]`).
    pub deep_link: String,
    /// Visible task identifier inside its project.
    pub task_id: String,
    /// Task title as stored in the owning source.
    pub title: String,
    /// Task status as written.
    pub status: String,
    /// `completed`, `pending` or `unconfigured` under the owning
    /// project's configured statuses.
    pub status_class: String,
    /// Owning account.
    pub account: String,
    /// Owning source identifier.
    pub source_id: String,
    /// Owning project identifier, when bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Canonical source HRN, when registry-bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hrn: Option<String>,
    /// Revision served by the owning source, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<PortfolioRevisionRef>,
    /// SHA-256 of the canonical task file bytes, when read: the
    /// expected revision an edit through the portfolio must
    /// present to the owning source service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_revision: Option<String>,
    /// Optional planning team (UX-02), when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<String>,
    /// Optional planning work type, when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub work_type: Option<String>,
    /// Optional planning iteration, when interpreted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iteration: Option<String>,
    /// Planning extension state (`absent`, `known`,
    /// `unknown-version`, `unparseable`).
    pub planning_state: String,
    /// Resolved native parent canonical key, when the parent is
    /// visible in the same source. Hierarchy, not a blocker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_key: Option<String>,
    /// Direct dependencies resolved against the authorized slice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dependencies: Vec<PortfolioDependencyRef>,
    /// Unique canonical keys of visible unfinished transitive
    /// dependencies (a descendant reached by several paths or
    /// projects appears once), sorted.
    pub transitive_blocker_keys: Vec<String>,
    /// Number of distinct unresolved dependency references in
    /// the transitive closure (withheld, absent or unreadable).
    pub transitive_unknown_count: usize,
    /// `completed`, `open`, `blocked`, `blocked-unknown` or
    /// `unknown`. Unknown is never presented as unblocked.
    pub state: String,
    /// Whether every dependency is resolved-completed (false
    /// whenever any blocker or unknown exists).
    pub unblocked: bool,
    /// Whether the task can start now: unblocked, not completed
    /// and in the owning project's initial status.
    pub ready: bool,
    /// Canonical keys of direct dependents that completing this
    /// task alone would unblock (sole remaining visible blocker,
    /// no unknown dependency state).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unlocks: Vec<String>,
}

/// One unlockable result: completing the blocker key is the sole
/// remaining step that unblocks the dependent key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioUnlock {
    /// Canonical key of the blocking task.
    pub blocker_key: String,
    /// Canonical key of the task it would unblock.
    pub dependent_key: String,
}

/// Per-source coverage of a portfolio view, with the revision
/// actually served. A denied source is redacted (no id, HRN or
/// revision), mirroring the federation contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioSourceCoverage {
    /// Source identifier, `None` when the source is denied.
    pub source_id: Option<String>,
    /// Project identifier, when bound and readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Canonical source HRN, when registry-bound and readable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_hrn: Option<String>,
    /// Effective read state (`ok`, `unavailable`,
    /// `permission-denied`, `limit-exhausted`, `stale`).
    pub state: String,
    /// Revision served by the source, when known (kept even for
    /// a stale or down source that served it earlier).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<PortfolioRevisionRef>,
    /// Observation instant (Unix seconds), when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_unix: Option<i64>,
    /// Age of the observation at view time, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_seconds: Option<u64>,
    /// Whether the observation exceeds the accepted maximum age.
    pub stale: bool,
    /// Whether the served working tree differs from the
    /// declared revision (see `PortfolioRevisionRef::dirty`):
    /// coverage is partial while the tasks remain served.
    pub dirty: bool,
    /// Visible items this source contributed to the view.
    pub visible_items: usize,
    /// Anonymous withheld items inside the source.
    pub withheld_items: usize,
}

/// Multi-project portfolio view: a read-only list/table over
/// authorized sources. There is no atomic cross-source snapshot;
/// `coverage_status` and per-source revisions say exactly what
/// was served. `partial`/`unknown` never claim completeness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioView {
    /// DTO schema version.
    pub schema_version: u32,
    /// `complete`, `partial` or `unknown`.
    pub coverage_status: String,
    /// Whether coverage is less than complete.
    pub partial: bool,
    /// Per-source coverage in input order.
    pub sources: Vec<PortfolioSourceCoverage>,
    /// Sources that failed to be read (down or limited).
    pub failed_sources: usize,
    /// Sources the principal cannot read (anonymous).
    pub withheld_sources: usize,
    /// Listed entries sorted by canonical key.
    pub entries: Vec<PortfolioEntry>,
    /// Number of listed entries.
    pub total_items: usize,
    /// Listed entries with visible unfinished blockers.
    pub blocked_count: usize,
    /// Listed entries whose dependency state is (partly) unknown.
    pub blocked_unknown_count: usize,
    /// Listed entries whose state is `open`.
    pub open_count: usize,
    /// Listed entries ready to start now.
    pub ready_count: usize,
    /// Listed completed entries.
    pub completed_count: usize,
    /// Distinct transitive blocker keys across listed entries:
    /// a shared descendant is counted once, however many paths
    /// or projects reach it.
    pub unique_blocker_count: usize,
    /// Unlockable results (sole remaining blocker per dependent).
    pub unlockable: Vec<PortfolioUnlock>,
    /// Distinct dependents in `unlockable`.
    pub unlockable_count: usize,
}

fn effective_state(
    input: &PortfolioSourceInput,
    now_unix: i64,
    max_age_seconds: Option<u64>,
) -> (PortfolioSourceState, bool, Option<u64>) {
    let age = input.observed_at_unix.map(|seen| {
        let delta = now_unix.saturating_sub(seen);
        if delta <= 0 {
            0
        } else {
            delta as u64
        }
    });
    let stale_by_age = matches!(input.state, PortfolioSourceState::Ok)
        && max_age_seconds.is_some_and(|max| age.is_some_and(|value| value > max));
    let stale = matches!(input.state, PortfolioSourceState::Stale) || stale_by_age;
    let state = if stale_by_age {
        PortfolioSourceState::Stale
    } else {
        input.state
    };
    (state, stale, age)
}

fn status_class_of(status: &str, configured: &[String], terminal: Option<&str>) -> &'static str {
    if terminal.is_some_and(|terminal| eq_ci(status, terminal)) {
        "completed"
    } else if configured.iter().any(|value| eq_ci(value, status)) {
        "pending"
    } else {
        "unconfigured"
    }
}

/// Internal resolved node before public projection.
struct RawNode {
    key: PortfolioKey,
    canonical: String,
    task: WorkTaskInput,
    file_revision: Option<String>,
    source_index: usize,
    status_class: &'static str,
}

/// Resolves one written reference from the node in source
/// `owner_source_index` against the servable slice. Bare ids
/// resolve only inside that physical source (their project
/// corpus), whatever portable account/source labels the
/// resolved nodes' keys carry.
fn resolve_reference(
    written: &str,
    owner_source_index: usize,
    nodes: &[RawNode],
    sources: &[PortfolioSourceInput],
    effective: &[PortfolioSourceState],
) -> PortfolioDependencyRef {
    let unresolved = |state: &str| PortfolioDependencyRef {
        written: written.to_string(),
        resolved_key: None,
        target_task_id: None,
        state: state.to_string(),
    };
    let resolved_ref = |node: &RawNode| PortfolioDependencyRef {
        written: written.to_string(),
        resolved_key: Some(node.canonical.clone()),
        target_task_id: Some(node.task.id.clone()),
        state: if node.status_class == "completed" {
            DEP_RESOLVED_COMPLETED.to_string()
        } else {
            DEP_RESOLVED_NOT_COMPLETED.to_string()
        },
    };
    if let Some(reference) = GlobalReference::parse(written.trim()) {
        // A known but unservable owning source: state unknown,
        // never resolved. Unknown sources answer uniformly.
        let known_unservable = sources.iter().zip(effective).any(|(input, state)| {
            input.account == reference.account
                && input.source_id == reference.source_id
                && !state.is_servable()
        });
        let mut candidates: Vec<&RawNode> = nodes
            .iter()
            .filter(|node| {
                node.key.account == reference.account
                    && node.key.source_id == reference.source_id
                    && reference
                        .project_id
                        .as_ref()
                        .is_none_or(|project| node.key.project_id.as_deref() == Some(project))
                    && reference
                        .incarnation
                        .as_ref()
                        .is_none_or(|inc| node.key.incarnation.as_deref() == Some(inc))
                    && eq_ci(&node.key.task_id, &reference.task_id)
            })
            .collect();
        candidates.sort_by(|left, right| left.canonical.cmp(&right.canonical));
        candidates.dedup_by(|left, right| left.canonical == right.canonical);
        if candidates.len() == 1 {
            return resolved_ref(candidates[0]);
        }
        if known_unservable && candidates.is_empty() {
            return unresolved(DEP_UNKNOWN_SOURCE);
        }
        if known_unservable && reference.incarnation.is_some() {
            // Named incarnation in an unreadable source: the
            // reference itself distinguishes nothing more.
            return unresolved(DEP_UNKNOWN_SOURCE);
        }
        return unresolved(DEP_NOT_IN_SLICE);
    }
    // Bare reference: resolves only inside the owning source,
    // against exactly one visible task (readiness semantics).
    let mut candidates: Vec<&RawNode> = nodes
        .iter()
        .filter(|node| {
            node.source_index == owner_source_index && eq_ci(&node.key.task_id, written.trim())
        })
        .collect();
    candidates.sort_by(|left, right| left.canonical.cmp(&right.canonical));
    candidates.dedup_by(|left, right| left.canonical == right.canonical);
    if candidates.len() == 1 {
        resolved_ref(candidates[0])
    } else {
        unresolved(DEP_NOT_IN_SLICE)
    }
}

/// Builds the portfolio view over already-authorized sources.
///
/// Only servable (readable, fresh) sources contribute tasks and
/// resolvable blockers; every other source contributes coverage
/// (with its served revision) and makes references into it
/// unknown. Dependencies resolve over the full authorized slice
/// even when `filter` narrows the listed entries, like planning
/// resolves against the whole scope. Transitive blockers are a
/// visited set keyed by canonical key, so a shared descendant
/// reached by several paths or projects is counted once here and
/// once in `unique_blocker_count`.
#[must_use]
pub fn build_portfolio_view(
    sources: &[PortfolioSourceInput],
    filter: &WorkFilter,
    now_unix: i64,
    max_age_seconds: Option<u64>,
) -> PortfolioView {
    let effective: Vec<PortfolioSourceState> = sources
        .iter()
        .map(|input| effective_state(input, now_unix, max_age_seconds).0)
        .collect();

    // Servable nodes, keyed by their complete global identity.
    let mut nodes: Vec<RawNode> = Vec::new();
    for (source_index, input) in sources.iter().enumerate() {
        if !effective[source_index].is_servable() {
            continue;
        }
        for item in &input.tasks {
            // The task scope carries its portable ownership
            // (account/source from the EXT-01 identity when one
            // was adapted, else the source scope); the engine
            // never adopts tasks from an unservable source.
            let Some(key) = PortfolioKey::new(
                item.task.scope.account.clone(),
                item.task.scope.source_id.clone(),
                item.task.scope.project_id.clone(),
                item.task.id.clone(),
                item.incarnation.clone(),
            ) else {
                continue;
            };
            let canonical = key.canonical();
            nodes.push(RawNode {
                status_class: status_class_of(
                    &item.task.status,
                    &input.configured_statuses,
                    input.terminal_status.as_deref(),
                ),
                key,
                canonical,
                task: item.task.clone(),
                file_revision: item.file_revision.clone(),
                source_index,
            });
        }
    }
    nodes.sort_by(|left, right| left.canonical.cmp(&right.canonical));

    let index_by_canonical: BTreeMap<String, usize> = nodes
        .iter()
        .enumerate()
        .map(|(position, node)| (node.canonical.clone(), position))
        .collect();

    // Direct dependency refs per node (full slice resolution).
    let direct_refs: Vec<Vec<PortfolioDependencyRef>> = nodes
        .iter()
        .map(|node| {
            node.task
                .dependencies
                .iter()
                .map(|written| {
                    resolve_reference(written, node.source_index, &nodes, sources, &effective)
                })
                .collect()
        })
        .collect();

    // Transitive closure per node over resolved-not-completed
    // targets; completed targets stop the walk. Unknown refs are
    // collected distinctly by (owner canonical, written). The
    // root is never its own blocker: in a dependency cycle (or a
    // self-dependency) the walk still terminates on the visited
    // set and the entry stays blocked, but the root never
    // appears in its own transitive blocker list and is never
    // counted in `unique_blocker_count` for itself.
    let mut all_entries: Vec<PortfolioEntry> = Vec::with_capacity(nodes.len());
    for (position, node) in nodes.iter().enumerate() {
        let completed = node.status_class == "completed";
        let mut blockers: BTreeSet<String> = BTreeSet::new();
        let mut unknowns: BTreeSet<String> = BTreeSet::new();
        let mut saw_unfinished_edge_to_root = false;
        if !completed {
            let mut visited: BTreeSet<String> = BTreeSet::new();
            let mut stack: Vec<usize> = vec![position];
            while let Some(current) = stack.pop() {
                let current_node = &nodes[current];
                if !visited.insert(current_node.canonical.clone()) {
                    continue;
                }
                for dep in &direct_refs[current] {
                    match &dep.resolved_key {
                        Some(target_key) => {
                            if let Some(&target_pos) = index_by_canonical.get(target_key) {
                                if nodes[target_pos].status_class != "completed" {
                                    if target_key == &node.canonical {
                                        saw_unfinished_edge_to_root = true;
                                    } else {
                                        blockers.insert(target_key.clone());
                                    }
                                    stack.push(target_pos);
                                }
                            }
                        }
                        None => {
                            unknowns.insert(format!("{}::{}", current_node.canonical, dep.written));
                        }
                    }
                }
            }
        }
        let has_blockers = !blockers.is_empty() || saw_unfinished_edge_to_root;
        let has_unknowns = !unknowns.is_empty();
        let state = if completed {
            ENTRY_COMPLETED
        } else if has_blockers && has_unknowns {
            ENTRY_BLOCKED_UNKNOWN
        } else if has_blockers {
            ENTRY_BLOCKED
        } else if has_unknowns {
            ENTRY_UNKNOWN
        } else {
            ENTRY_OPEN
        };
        let unblocked = state == ENTRY_OPEN;
        let source = &sources[node.source_index];
        let ready = unblocked
            && source
                .initial_status
                .as_deref()
                .is_some_and(|initial| eq_ci(&node.task.status, initial));
        // Native parent resolves inside the same source only and
        // is hierarchy, never a blocker.
        let parent_key = node.task.parent_task_id.as_deref().and_then(|parent| {
            let resolved =
                resolve_reference(parent, node.source_index, &nodes, sources, &effective);
            resolved.resolved_key
        });
        all_entries.push(PortfolioEntry {
            key: node.key.clone(),
            canonical_key: node.canonical.clone(),
            deep_link: node.key.deep_link(),
            task_id: node.task.id.clone(),
            title: node.task.title.clone(),
            status: node.task.status.clone(),
            status_class: node.status_class.to_string(),
            account: node.key.account.clone(),
            source_id: node.key.source_id.clone(),
            project_id: node.key.project_id.clone(),
            source_hrn: source.source_hrn.clone(),
            revision: source
                .revision
                .as_ref()
                .map(|revision| declared_revision(revision, source.working_tree_dirty)),
            file_revision: node.file_revision.clone(),
            team: node.task.team.clone(),
            work_type: node.task.work_type.clone(),
            iteration: node.task.iteration.clone(),
            planning_state: node.task.planning_state.clone(),
            parent_key,
            dependencies: direct_refs[position].clone(),
            transitive_blocker_keys: blockers.into_iter().collect(),
            transitive_unknown_count: unknowns.len(),
            state: state.to_string(),
            unblocked,
            ready,
            unlocks: Vec::new(),
        });
    }

    // Unlockable results over the full slice: a dependent whose
    // sole remaining visible blocker is B, with no unknowns.
    // A pair inside a dependency cycle is suppressed: when the
    // blocker itself depends transitively on the dependent (or
    // is the dependent, a self-dependency), completing the
    // blocker can never be the step that unblocks the dependent,
    // so nobody in a cycle is unlockable through the other.
    let mut transitive_by_canonical: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for entry in &all_entries {
        transitive_by_canonical
            .entry(entry.canonical_key.clone())
            .or_default()
            .extend(entry.transitive_blocker_keys.iter().cloned());
    }
    let mut unlockable_all: Vec<PortfolioUnlock> = Vec::new();
    for entry in &all_entries {
        if entry.status_class == "completed" || entry.transitive_unknown_count > 0 {
            continue;
        }
        let remaining: Vec<&PortfolioDependencyRef> = entry
            .dependencies
            .iter()
            .filter(|dep| dep.state == DEP_RESOLVED_NOT_COMPLETED)
            .collect();
        if remaining.len() == 1 {
            if let Some(blocker) = &remaining[0].resolved_key {
                let cyclic = blocker == &entry.canonical_key
                    || transitive_by_canonical
                        .get(blocker.as_str())
                        .is_some_and(|deps| deps.contains(&entry.canonical_key));
                if !cyclic {
                    unlockable_all.push(PortfolioUnlock {
                        blocker_key: blocker.clone(),
                        dependent_key: entry.canonical_key.clone(),
                    });
                }
            }
        }
    }
    unlockable_all.sort_by(|left, right| {
        left.blocker_key
            .cmp(&right.blocker_key)
            .then_with(|| left.dependent_key.cmp(&right.dependent_key))
    });
    unlockable_all.dedup();

    // Filter narrows the listing only; resolution above used the
    // full authorized slice.
    let listed_canonical: BTreeSet<String> = all_entries
        .iter()
        .zip(nodes.iter())
        .filter(|(_, node)| filter.matches(&node.task))
        .map(|(entry, _)| entry.canonical_key.clone())
        .collect();
    let mut entries: Vec<PortfolioEntry> = all_entries
        .into_iter()
        .filter(|entry| listed_canonical.contains(&entry.canonical_key))
        .collect();
    for entry in &mut entries {
        entry.unlocks = unlockable_all
            .iter()
            .filter(|pair| {
                pair.blocker_key == entry.canonical_key
                    && listed_canonical.contains(&pair.dependent_key)
            })
            .map(|pair| pair.dependent_key.clone())
            .collect();
    }
    let unlockable: Vec<PortfolioUnlock> = unlockable_all
        .iter()
        .filter(|pair| listed_canonical.contains(&pair.dependent_key))
        .cloned()
        .collect();

    // Coverage and aggregates over the listed entries.
    let mut coverage_sources = Vec::with_capacity(sources.len());
    let mut failed_sources = 0usize;
    let mut withheld_sources = 0usize;
    let mut any_servable = false;
    let mut all_complete = !sources.is_empty();
    for (source_index, input) in sources.iter().enumerate() {
        let (state, stale, age) = effective_state(input, now_unix, max_age_seconds);
        if state.is_servable() {
            any_servable = true;
        }
        if matches!(
            state,
            PortfolioSourceState::Unavailable | PortfolioSourceState::LimitExhausted
        ) {
            failed_sources += 1;
        }
        if state == PortfolioSourceState::PermissionDenied {
            withheld_sources += 1;
        }
        if !state.is_servable() || input.withheld_items > 0 || input.working_tree_dirty {
            all_complete = false;
        }
        let denied = state == PortfolioSourceState::PermissionDenied;
        let visible_items = nodes
            .iter()
            .filter(|node| {
                node.source_index == source_index && listed_canonical.contains(&node.canonical)
            })
            .count();
        coverage_sources.push(PortfolioSourceCoverage {
            source_id: if denied {
                None
            } else {
                Some(input.source_id.clone())
            },
            project_id: if denied {
                None
            } else {
                input.project_id.clone()
            },
            source_hrn: if denied {
                None
            } else {
                input.source_hrn.clone()
            },
            state: state.as_str().to_string(),
            revision: if denied {
                None
            } else {
                input
                    .revision
                    .as_ref()
                    .map(|revision| declared_revision(revision, input.working_tree_dirty))
            },
            observed_at_unix: input.observed_at_unix,
            age_seconds: age,
            stale,
            dirty: !denied && input.working_tree_dirty,
            visible_items,
            withheld_items: input.withheld_items,
        });
    }
    let coverage_status = if sources.is_empty() || !any_servable {
        CoverageStatus::Unknown
    } else if all_complete {
        CoverageStatus::Complete
    } else {
        CoverageStatus::Partial
    };

    let unique_blockers: BTreeSet<String> = entries
        .iter()
        .flat_map(|entry| entry.transitive_blocker_keys.iter().cloned())
        .collect();
    let unlockable_dependents: BTreeSet<String> = unlockable
        .iter()
        .map(|pair| pair.dependent_key.clone())
        .collect();

    PortfolioView {
        schema_version: PORTFOLIO_SCHEMA_VERSION,
        coverage_status: coverage_status.as_str().to_string(),
        partial: coverage_status != CoverageStatus::Complete,
        sources: coverage_sources,
        failed_sources,
        withheld_sources,
        total_items: entries.len(),
        blocked_count: entries.iter().filter(|e| e.state == ENTRY_BLOCKED).count(),
        blocked_unknown_count: entries
            .iter()
            .filter(|e| e.state == ENTRY_BLOCKED_UNKNOWN || e.state == ENTRY_UNKNOWN)
            .count(),
        open_count: entries.iter().filter(|e| e.state == ENTRY_OPEN).count(),
        ready_count: entries.iter().filter(|e| e.ready).count(),
        completed_count: entries
            .iter()
            .filter(|e| e.state == ENTRY_COMPLETED)
            .count(),
        unique_blocker_count: unique_blockers.len(),
        unlockable_count: unlockable_dependents.len(),
        unlockable,
        entries,
    }
}

/// Opens a portable link against the authorized sources at open
/// time. Malformed input is `Invalid`; every other failure —
/// absent, withheld, ambiguous, wrong owner, wrong incarnation,
/// or an unservable source — is the same `NotFound`, so the link
/// never becomes an existence oracle across sources.
pub fn open_portable_link(
    sources: &[PortfolioSourceInput],
    link: &str,
    now_unix: i64,
    max_age_seconds: Option<u64>,
) -> Result<PortfolioEntry, PortfolioError> {
    let Some(reference) = GlobalReference::parse(link) else {
        return Err(PortfolioError::Invalid);
    };
    let view = build_portfolio_view(sources, &WorkFilter::default(), now_unix, max_age_seconds);
    let mut candidates: Vec<&PortfolioEntry> = view
        .entries
        .iter()
        .filter(|entry| {
            entry.key.account == reference.account
                && entry.key.source_id == reference.source_id
                && reference
                    .project_id
                    .as_ref()
                    .is_none_or(|project| entry.key.project_id.as_deref() == Some(project))
                && reference
                    .incarnation
                    .as_ref()
                    .is_none_or(|inc| entry.key.incarnation.as_deref() == Some(inc))
                && eq_ci(&entry.key.task_id, &reference.task_id)
        })
        .collect();
    candidates.sort_by(|left, right| left.canonical_key.cmp(&right.canonical_key));
    // An exact duplicate key inside one source is ambiguous
    // (two files, same complete key): opening it answers the
    // same uniform NotFound as an absent task, never the
    // first entry in silence — aligned with edit, which
    // already refuses ambiguous identities without writing.
    if candidates.len() == 1 {
        Ok(candidates[0].clone())
    } else {
        Err(PortfolioError::NotFound)
    }
}

/// DTO schema version emitted by the assignment simulation.
pub const ASSIGNMENT_SIMULATION_SCHEMA_VERSION: u32 = 1;

/// File origin: predicted from the plan for a task.
pub const FILE_ORIGIN_PREDICTED: &str = "predicted";
/// File origin: observed from real events for a task.
pub const FILE_ORIGIN_OBSERVED: &str = "observed";

/// Unassigned reason: the task is already completed in the view.
pub const UNASSIGNED_COMPLETED: &str = "completed";
/// Unassigned reason: visible unfinished dependencies remain
/// unassigned (including dependency cycles).
pub const UNASSIGNED_BLOCKED: &str = "blocked";
/// Unassigned reason: dependency state is (partly) unknown, so
/// the task is never presented as assignable.
pub const UNASSIGNED_UNKNOWN: &str = "unknown-dependency-state";

/// Duration status: every assigned task carries a known duration.
pub const DURATION_STATUS_KNOWN: &str = "known";
/// Duration status: at least one assigned task has no known
/// duration; uncertainty is declared, never estimated.
pub const DURATION_STATUS_UNKNOWN: &str = "unknown";
/// Absent-data dimension named when durations are unknown.
pub const ABSENT_DURATION_DATA: &str = "duration";

fn valid_file_path(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > 1024 || trimmed.chars().any(char::is_control) {
        return None;
    }
    Some(trimmed.to_string())
}

/// Typed failures of the assignment simulation. Caller input is
/// rejected as a value, never by panic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignmentSimulationError {
    /// The worker list is empty: nobody could receive work.
    EmptyWorkers,
    /// A worker identifier is malformed (empty, whitespace or
    /// control characters, or a portfolio token separator).
    InvalidWorker(String),
    /// The same worker identifier appears twice.
    DuplicateWorker(String),
    /// A file hint names a canonical task key absent from the view.
    UnknownTask(String),
    /// A predicted or observed file path is malformed.
    InvalidFile(String),
    /// A known duration is present but not positive.
    InvalidDuration(String),
    /// Two hints for one task carry different known durations.
    ConflictingDuration(String),
}

impl fmt::Display for AssignmentSimulationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyWorkers => f.write_str("at least one worker is required"),
            Self::InvalidWorker(worker) => write!(f, "invalid worker identifier: {worker}"),
            Self::DuplicateWorker(worker) => write!(f, "duplicate worker identifier: {worker}"),
            Self::UnknownTask(task_key) => {
                write!(f, "file hint names a task outside the view: {task_key}")
            }
            Self::InvalidFile(file) => write!(f, "invalid file path: {file}"),
            Self::InvalidDuration(task_key) => {
                write!(f, "known duration for {task_key} must be positive")
            }
            Self::ConflictingDuration(task_key) => {
                write!(f, "conflicting known durations for {task_key}")
            }
        }
    }
}

impl std::error::Error for AssignmentSimulationError {}

/// Per-task file and duration hints for the simulation, keyed by
/// canonical portfolio key. `predicted_files` come from the plan;
/// `observed_files` come from real events. Both are caller data:
/// the simulation never invents a file or a duration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskFileHint {
    /// Canonical portfolio key of the task (`account/source/...`).
    pub task_key: String,
    /// Files the plan predicts this task will affect.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub predicted_files: Vec<String>,
    /// Files real events observed this task affecting.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub observed_files: Vec<String>,
    /// Caller-known duration in seconds, when actually known.
    /// `None` declares the duration unknown; it is never estimated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_duration_secs: Option<u64>,
}

/// One worker's simulated assignment, in assignment order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerAssignment {
    /// Worker identifier as supplied by the caller.
    pub worker: String,
    /// Canonical keys assigned to this worker, in assignment order.
    pub task_keys: Vec<String>,
    /// Number of simulated assignments (a count, never a duration).
    pub assigned_count: usize,
}

/// One simulated assignment: a task placed on a worker in a
/// dependency round, with the tie-break keys that ranked it and
/// placed it there stated verbatim for replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SimulatedAssignment {
    /// Canonical portfolio key of the assigned task.
    pub task_key: String,
    /// Visible task identifier inside its project.
    pub task_id: String,
    /// Worker receiving the task in this simulation.
    pub worker: String,
    /// Dependency round (0-based): every direct dependency is
    /// completed in the view or assigned in an earlier round.
    pub round: usize,
    /// Zero-based rank inside its round, by the tie-break keys.
    pub rank_in_round: usize,
    /// Ordered reproducible tie-break keys for this placement.
    pub tie_break_keys: Vec<String>,
    /// Plain statement of why this task went to this worker now.
    pub explanation: String,
    /// Caller-known duration, echoed when known; never estimated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub known_duration_secs: Option<u64>,
    /// Whether this task's duration is unknown (declared).
    pub duration_uncertain: bool,
}

/// One task the simulation deliberately did not assign, with the
/// reason: completed, blocked by named unfinished dependencies,
/// or blocked by unknown dependency state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnassignedTask {
    /// Canonical portfolio key of the task.
    pub task_key: String,
    /// Visible task identifier inside its project.
    pub task_id: String,
    /// `completed`, `blocked` or `unknown-dependency-state`.
    pub reason: String,
    /// Canonical keys of visible unfinished dependencies that
    /// remain unassigned, sorted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocking_task_keys: Vec<String>,
    /// Number of unresolved dependency references, when any.
    pub unknown_dependency_count: usize,
}

/// One task's participation in a file-collision warning, with the
/// origin(s) of its claim on the file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CollisionTask {
    /// Canonical portfolio key of the task.
    pub task_key: String,
    /// `predicted` and/or `observed`, sorted.
    pub origins: Vec<String>,
}

/// Advisory warning: two or more assigned tasks affect the same
/// file. The warning is advisory only; it neither grants nor
/// denies authority, and effective delegation still has to
/// revalidate its reservation through the claim contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileCollisionWarning {
    /// The contested file path, as supplied in the hints.
    pub file: String,
    /// Assigned tasks affecting the file, with file origins.
    pub tasks: Vec<CollisionTask>,
    /// Always true: the warning never decides authority.
    pub advisory_only: bool,
    /// Authority effect, always `none` by construction.
    pub authority_effect: String,
    /// Plain statement of the advisory rule.
    pub explanation: String,
}

/// Result of a pure multi-worker assignment simulation over one
/// portfolio view. `reservations_acquired` is zero by
/// construction: simulating never reserves, persists no assignment
/// as delegation, and writes no state. Effective delegation
/// afterwards revalidates its reservation through the claim
/// contract; the advisory file-collision warnings carried here
/// neither grant nor deny that authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PortfolioAssignmentSimulation {
    /// DTO schema version.
    pub schema_version: u32,
    /// Per-worker simulated assignments, in caller worker order.
    pub workers: Vec<WorkerAssignment>,
    /// Simulated assignments in round and rank order.
    pub assignments: Vec<SimulatedAssignment>,
    /// Tasks deliberately not assigned, with the reason.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unassigned: Vec<UnassignedTask>,
    /// Advisory warnings for files affected by two or more
    /// assigned tasks, each with its task origins.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_collisions: Vec<FileCollisionWarning>,
    /// Number of dependency rounds the simulation ran.
    pub rounds: usize,
    /// `known` only when every assigned task carries a known
    /// duration; otherwise `unknown` (declared, never estimated).
    pub duration_status: String,
    /// Absent dimensions named when unknown (here: `duration`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub absent_data: Vec<String>,
    /// Reservations acquired by simulating: always zero.
    pub reservations_acquired: usize,
    /// Plain statement of the simulation and advisory rules.
    pub explanation: String,
}

/// Simulates assigning the view's tasks to several workers.
///
/// Pure what-if: the only inputs are the already-built view
/// (its dependency graph and entry states), the worker
/// identifiers, and the caller's per-task file/duration hints.
/// Nothing is reserved (no claim store is consulted), nothing
/// is persisted, and no task is assigned before every direct
/// dependency of it is completed in the view or assigned in an
/// earlier dependency round. Within a round, tasks rank by
/// dependents impact (descending), listed unlocks (descending),
/// then canonical key (ascending); each task goes to the least
/// loaded worker by assigned count, with caller worker order
/// breaking worker ties. Every placement records its tie-break
/// keys and a plain explanation. Durations are never used for
/// ranking and never estimated: a missing known duration is
/// declared uncertain. File collisions among assigned tasks are
/// advisory warnings carrying each task's file origin
/// (`predicted` vs `observed`); a warning neither grants nor
/// denies authority — effective delegation revalidates its
/// reservation through the claim contract outside this function.
pub fn simulate_portfolio_assignment(
    view: &PortfolioView,
    workers: &[String],
    hints: &[TaskFileHint],
) -> Result<PortfolioAssignmentSimulation, AssignmentSimulationError> {
    if workers.is_empty() {
        return Err(AssignmentSimulationError::EmptyWorkers);
    }
    let mut seen_workers: BTreeSet<&str> = BTreeSet::new();
    for worker in workers {
        if !valid_token(worker) {
            return Err(AssignmentSimulationError::InvalidWorker(worker.clone()));
        }
        if !seen_workers.insert(worker.as_str()) {
            return Err(AssignmentSimulationError::DuplicateWorker(worker.clone()));
        }
    }

    // Unique entries by canonical key, in canonical order.
    let mut by_key: BTreeMap<String, &PortfolioEntry> = BTreeMap::new();
    for entry in &view.entries {
        by_key.entry(entry.canonical_key.clone()).or_insert(entry);
    }
    let entries: Vec<&PortfolioEntry> = by_key.values().copied().collect();

    // Merge and validate hints; files are trimmed caller data.
    let mut merged_hints: BTreeMap<String, TaskFileHint> = BTreeMap::new();
    for hint in hints {
        if !by_key.contains_key(&hint.task_key) {
            return Err(AssignmentSimulationError::UnknownTask(
                hint.task_key.clone(),
            ));
        }
        if hint.known_duration_secs == Some(0) {
            return Err(AssignmentSimulationError::InvalidDuration(
                hint.task_key.clone(),
            ));
        }
        let mut predicted_files = Vec::with_capacity(hint.predicted_files.len());
        for file in &hint.predicted_files {
            let Some(file) = valid_file_path(file) else {
                return Err(AssignmentSimulationError::InvalidFile(file.clone()));
            };
            predicted_files.push(file);
        }
        let mut observed_files = Vec::with_capacity(hint.observed_files.len());
        for file in &hint.observed_files {
            let Some(file) = valid_file_path(file) else {
                return Err(AssignmentSimulationError::InvalidFile(file.clone()));
            };
            observed_files.push(file);
        }
        let slot = merged_hints.entry(hint.task_key.clone()).or_default();
        slot.task_key.clone_from(&hint.task_key);
        slot.predicted_files.extend(predicted_files);
        slot.observed_files.extend(observed_files);
        match (slot.known_duration_secs, hint.known_duration_secs) {
            (Some(existing), Some(new)) if existing != new => {
                return Err(AssignmentSimulationError::ConflictingDuration(
                    hint.task_key.clone(),
                ));
            }
            (None, Some(new)) => slot.known_duration_secs = Some(new),
            _ => {}
        }
    }

    // Dependents impact per task: listed entries whose transitive
    // blockers contain it. Stated, never estimated.
    let mut dependents_impact: BTreeMap<String, usize> = BTreeMap::new();
    for entry in &entries {
        for blocker in &entry.transitive_blocker_keys {
            *dependents_impact.entry(blocker.clone()).or_default() += 1;
        }
    }

    let mut assigned: BTreeSet<String> = BTreeSet::new();
    let mut assignments: Vec<SimulatedAssignment> = Vec::new();
    let mut worker_task_keys: Vec<Vec<String>> = vec![Vec::new(); workers.len()];
    let mut round = 0usize;
    loop {
        let mut candidates: Vec<&PortfolioEntry> = entries
            .iter()
            .copied()
            .filter(|entry| {
                !assigned.contains(&entry.canonical_key)
                    && entry.status_class != "completed"
                    && entry.transitive_unknown_count == 0
                    && entry.dependencies.iter().all(|dep| {
                        dep.state == DEP_RESOLVED_COMPLETED
                            || dep
                                .resolved_key
                                .as_ref()
                                .is_some_and(|key| assigned.contains(key))
                    })
            })
            .collect();
        if candidates.is_empty() {
            break;
        }
        candidates.sort_by(|left, right| {
            dependents_impact
                .get(&right.canonical_key)
                .copied()
                .unwrap_or(0)
                .cmp(
                    &dependents_impact
                        .get(&left.canonical_key)
                        .copied()
                        .unwrap_or(0),
                )
                .then_with(|| right.unlocks.len().cmp(&left.unlocks.len()))
                .then_with(|| left.canonical_key.cmp(&right.canonical_key))
        });
        let mut round_keys: Vec<String> = Vec::with_capacity(candidates.len());
        for (rank, entry) in candidates.iter().enumerate() {
            // Workers are validated non-empty above, so a least
            // loaded index always exists; input order breaks ties.
            let worker_index = (0..workers.len())
                .min_by_key(|&index| (worker_task_keys[index].len(), index))
                .unwrap_or(0);
            let worker = workers[worker_index].clone();
            let worker_assigned_before = worker_task_keys[worker_index].len();
            let impact = dependents_impact
                .get(&entry.canonical_key)
                .copied()
                .unwrap_or(0);
            let known_duration_secs = merged_hints
                .get(&entry.canonical_key)
                .and_then(|hint| hint.known_duration_secs);
            let tie_break_keys = vec![
                format!("dependents-impact={impact}"),
                format!("listed-unlocks={}", entry.unlocks.len()),
                format!("canonical-key={}", entry.canonical_key),
                format!("worker={worker}"),
                format!("worker-assigned-before={worker_assigned_before}"),
            ];
            assignments.push(SimulatedAssignment {
                task_key: entry.canonical_key.clone(),
                task_id: entry.task_id.clone(),
                worker: worker.clone(),
                round,
                rank_in_round: rank,
                explanation: format!(
                    "Round {round}, ranked {} in the round by dependents-impact={impact}, \
                     listed-unlocks={}, then canonical-key={}; assigned to {worker}, the \
                     least loaded worker ({worker_assigned_before} assigned before this \
                     placement, caller worker order breaks worker ties); every direct \
                     dependency is completed in the view or assigned in an earlier round",
                    rank + 1,
                    entry.unlocks.len(),
                    entry.canonical_key,
                ),
                tie_break_keys,
                known_duration_secs,
                duration_uncertain: known_duration_secs.is_none(),
            });
            worker_task_keys[worker_index].push(entry.canonical_key.clone());
            round_keys.push(entry.canonical_key.clone());
        }
        assigned.extend(round_keys);
        round += 1;
    }
    let rounds = round;

    // Everything not assigned is named with its reason; blocked
    // tasks name their still-unassigned unfinished dependencies.
    let mut unassigned: Vec<UnassignedTask> = Vec::new();
    for entry in &entries {
        if assigned.contains(&entry.canonical_key) {
            continue;
        }
        let reason = if entry.status_class == "completed" {
            UNASSIGNED_COMPLETED
        } else if entry.transitive_unknown_count > 0 {
            UNASSIGNED_UNKNOWN
        } else {
            UNASSIGNED_BLOCKED
        };
        let mut blocking: BTreeSet<String> = BTreeSet::new();
        for dep in &entry.dependencies {
            if let Some(target_key) = &dep.resolved_key {
                let target_completed = by_key
                    .get(target_key)
                    .is_some_and(|target| target.status_class == "completed");
                if !target_completed && !assigned.contains(target_key) {
                    blocking.insert(target_key.clone());
                }
            }
        }
        for blocker in &entry.transitive_blocker_keys {
            let target_completed = by_key
                .get(blocker)
                .is_some_and(|target| target.status_class == "completed");
            if !target_completed && !assigned.contains(blocker) {
                blocking.insert(blocker.clone());
            }
        }
        unassigned.push(UnassignedTask {
            task_key: entry.canonical_key.clone(),
            task_id: entry.task_id.clone(),
            reason: reason.to_string(),
            blocking_task_keys: blocking.into_iter().collect(),
            unknown_dependency_count: entry.transitive_unknown_count,
        });
    }

    // Advisory collisions among assigned tasks only: a file
    // predicted or observed for two or more of them, each task
    // carrying the origin(s) of its claim on the file.
    let mut by_file: BTreeMap<String, BTreeMap<String, BTreeSet<String>>> = BTreeMap::new();
    for assignment in &assignments {
        let Some(hint) = merged_hints.get(&assignment.task_key) else {
            continue;
        };
        for file in &hint.predicted_files {
            by_file
                .entry(file.clone())
                .or_default()
                .entry(assignment.task_key.clone())
                .or_default()
                .insert(FILE_ORIGIN_PREDICTED.to_string());
        }
        for file in &hint.observed_files {
            by_file
                .entry(file.clone())
                .or_default()
                .entry(assignment.task_key.clone())
                .or_default()
                .insert(FILE_ORIGIN_OBSERVED.to_string());
        }
    }
    let mut file_collisions: Vec<FileCollisionWarning> = Vec::new();
    for (file, tasks) in by_file {
        if tasks.len() < 2 {
            continue;
        }
        file_collisions.push(FileCollisionWarning {
            file,
            tasks: tasks
                .into_iter()
                .map(|(task_key, origins)| CollisionTask {
                    task_key,
                    origins: origins.into_iter().collect(),
                })
                .collect(),
            advisory_only: true,
            authority_effect: "none".to_string(),
            explanation: "Advisory only: this collision warning neither grants nor denies \
                          authority; effective delegation revalidates its reservation \
                          through the claim contract"
                .to_string(),
        });
    }

    let any_uncertain = assignments
        .iter()
        .any(|assignment| assignment.duration_uncertain);
    let duration_status = if !assignments.is_empty() && !any_uncertain {
        DURATION_STATUS_KNOWN
    } else {
        DURATION_STATUS_UNKNOWN
    };
    let absent_data = if duration_status == DURATION_STATUS_UNKNOWN {
        vec![ABSENT_DURATION_DATA.to_string()]
    } else {
        Vec::new()
    };
    let workers_out: Vec<WorkerAssignment> = workers
        .iter()
        .zip(worker_task_keys)
        .map(|(worker, task_keys)| WorkerAssignment {
            assigned_count: task_keys.len(),
            worker: worker.clone(),
            task_keys,
        })
        .collect();

    Ok(PortfolioAssignmentSimulation {
        schema_version: ASSIGNMENT_SIMULATION_SCHEMA_VERSION,
        workers: workers_out,
        assignments,
        unassigned,
        file_collisions,
        rounds,
        duration_status: duration_status.to_string(),
        absent_data,
        reservations_acquired: 0,
        explanation: format!(
            "Pure what-if simulation over the portfolio view in {rounds} dependency \
             round(s): a task only enters a round after every direct dependency is \
             completed in the view or assigned in an earlier round, tasks rank by \
             dependents-impact, listed-unlocks and canonical-key, and the least \
             loaded worker (by assigned count, caller order breaking ties) receives \
             each task. No reservation is acquired and no assignment is persisted \
             as delegation; file collisions are advisory warnings only. Durations \
             are never estimated: missing durations are declared uncertain."
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::experience::{ExperienceScope, PLANNING_STATE_ABSENT};

    fn task(
        account: &str,
        source: &str,
        project: Option<&str>,
        id: &str,
        title: &str,
        status: &str,
        deps: &[&str],
    ) -> WorkTaskInput {
        WorkTaskInput {
            id: id.to_string(),
            title: title.to_string(),
            status: status.to_string(),
            assignees: Vec::new(),
            labels: Vec::new(),
            milestone: None,
            scope: ExperienceScope {
                account: account.to_string(),
                project_id: project.map(str::to_string),
                source_id: source.to_string(),
            },
            team: None,
            work_type: None,
            iteration: None,
            planning_state: PLANNING_STATE_ABSENT.to_string(),
            parent_task_id: None,
            dependencies: deps.iter().map(|dep| dep.to_string()).collect(),
        }
    }

    fn item(
        account: &str,
        source: &str,
        project: Option<&str>,
        id: &str,
        title: &str,
        status: &str,
        deps: &[&str],
        incarnation: Option<&str>,
    ) -> PortfolioTaskInput {
        PortfolioTaskInput {
            task: task(account, source, project, id, title, status, deps),
            incarnation: incarnation.map(str::to_string),
            file_revision: Some(format!("rev-{id}")),
        }
    }

    fn source(
        account: &str,
        source: &str,
        project: Option<&str>,
        state: PortfolioSourceState,
        tasks: Vec<PortfolioTaskInput>,
    ) -> PortfolioSourceInput {
        PortfolioSourceInput {
            account: account.to_string(),
            source_id: source.to_string(),
            project_id: project.map(str::to_string),
            source_hrn: None,
            state,
            revision: SourceRevision::git_sha("abcdef1", "HEAD").ok(),
            working_tree_dirty: false,
            observed_at_unix: Some(1_000),
            withheld_items: 0,
            configured_statuses: vec![
                "To Do".to_string(),
                "In Progress".to_string(),
                "Done".to_string(),
            ],
            terminal_status: Some("Done".to_string()),
            initial_status: Some("To Do".to_string()),
            tasks,
        }
    }

    fn entry<'a>(view: &'a PortfolioView, canonical: &str) -> &'a PortfolioEntry {
        view.entries
            .iter()
            .find(|entry| entry.canonical_key == canonical)
            .unwrap_or_else(|| panic!("entry {canonical} missing in {view:?}"))
    }

    #[test]
    fn same_visible_id_in_two_sources_stays_distinct_and_global_link_crosses_to_owner() {
        let a = source(
            "acme",
            "src-a",
            Some("proj-a"),
            PortfolioSourceState::Ok,
            vec![
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-1",
                    "Alpha one",
                    "To Do",
                    &[],
                    Some("a1"),
                ),
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-2",
                    "Alpha two",
                    "To Do",
                    &["TASK-1"],
                    None,
                ),
            ],
        );
        let b = source(
            "acme",
            "src-b",
            Some("proj-b"),
            PortfolioSourceState::Ok,
            vec![item(
                "acme",
                "src-b",
                Some("proj-b"),
                "TASK-1",
                "Beta one",
                "Done",
                &[],
                Some("b1"),
            )],
        );
        let view = build_portfolio_view(
            &[a.clone(), b.clone()],
            &WorkFilter::default(),
            1_100,
            Some(300),
        );
        assert_eq!(view.coverage_status, "complete");
        assert_eq!(view.total_items, 3);
        let alpha = entry(&view, "acme/src-a/proj-a/TASK-1@a1");
        let beta = entry(&view, "acme/src-b/proj-b/TASK-1@b1");
        assert_eq!(alpha.title, "Alpha one");
        assert_eq!(beta.title, "Beta one");
        assert_ne!(alpha.canonical_key, beta.canonical_key);
        // Bare TASK-1 dep inside src-a resolves to Alpha, never Beta.
        let dependent = entry(&view, "acme/src-a/proj-a/TASK-2");
        assert_eq!(
            dependent.dependencies[0].resolved_key.as_deref(),
            Some("acme/src-a/proj-a/TASK-1@a1")
        );
        assert_eq!(dependent.state, ENTRY_BLOCKED);
        assert_eq!(beta.state, ENTRY_COMPLETED);
        // Portable links (canonical, deep link) cross to the owner.
        let opened = open_portable_link(
            &[a.clone(), b.clone()],
            "boards://acme/src-b/TASK-1@b1",
            1_100,
            Some(300),
        )
        .expect("deep link opens");
        assert_eq!(opened.title, "Beta one");
        let opened = open_portable_link(&[a, b], "acme/src-a/proj-a/TASK-1@a1", 1_100, Some(300))
            .expect("canonical opens");
        assert_eq!(opened.title, "Alpha one");
    }

    #[test]
    fn open_link_to_foreign_or_missing_owner_is_one_uniform_not_found() {
        let a = source(
            "acme",
            "src-a",
            Some("proj-a"),
            PortfolioSourceState::Ok,
            vec![item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-1",
                "Alpha",
                "To Do",
                &[],
                Some("a1"),
            )],
        );
        let wrong_incarnation = open_portable_link(
            std::slice::from_ref(&a),
            "acme/src-a/proj-a/TASK-1@nope",
            1_100,
            Some(300),
        );
        let foreign_source = open_portable_link(
            std::slice::from_ref(&a),
            "boards://acme/src-b/TASK-1@b1",
            1_100,
            Some(300),
        );
        let missing_task = open_portable_link(
            std::slice::from_ref(&a),
            "acme/src-a/proj-a/TASK-9",
            1_100,
            Some(300),
        );
        assert_eq!(wrong_incarnation, Err(PortfolioError::NotFound));
        assert_eq!(foreign_source, Err(PortfolioError::NotFound));
        assert_eq!(missing_task, Err(PortfolioError::NotFound));
        assert_eq!(
            open_portable_link(std::slice::from_ref(&a), "not a link", 1_100, Some(300)),
            Err(PortfolioError::Invalid)
        );
    }

    #[test]
    fn shared_descendant_is_counted_once_and_unlockable_names_sole_blocker() {
        // Diamond across projects: shared S (src-b) blocks both
        // A1 and A2 (src-a); A3 depends on A1 and A2.
        let shared = "boards://acme/src-b/TASK-5@s1";
        let a = source(
            "acme",
            "src-a",
            Some("proj-a"),
            PortfolioSourceState::Ok,
            vec![
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-1",
                    "A1",
                    "To Do",
                    &[shared],
                    None,
                ),
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-2",
                    "A2",
                    "To Do",
                    &[shared],
                    None,
                ),
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-3",
                    "A3",
                    "To Do",
                    &["TASK-1", "TASK-2"],
                    None,
                ),
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-4",
                    "A4 free",
                    "To Do",
                    &[],
                    None,
                ),
            ],
        );
        let b = source(
            "acme",
            "src-b",
            Some("proj-b"),
            PortfolioSourceState::Ok,
            vec![item(
                "acme",
                "src-b",
                Some("proj-b"),
                "TASK-5",
                "Shared",
                "To Do",
                &[],
                Some("s1"),
            )],
        );
        let view = build_portfolio_view(&[a, b], &WorkFilter::default(), 1_100, Some(300));
        let apex = entry(&view, "acme/src-a/proj-a/TASK-3");
        // A3 transitive: A1, A2, Shared — Shared once.
        assert_eq!(apex.transitive_blocker_keys.len(), 3, "{apex:?}");
        assert!(apex
            .transitive_blocker_keys
            .contains(&"acme/src-b/proj-b/TASK-5@s1".to_string()));
        // Global union: {A1, A2, Shared} = 3, Shared counted once.
        assert_eq!(view.unique_blocker_count, 3, "{view:?}");
        assert_eq!(view.blocked_count, 3);
        // Completing Shared alone unblocks A1 and A2 (not A3).
        let shared_entry = entry(&view, "acme/src-b/proj-b/TASK-5@s1");
        assert_eq!(
            shared_entry.unlocks,
            vec![
                "acme/src-a/proj-a/TASK-1".to_string(),
                "acme/src-a/proj-a/TASK-2".to_string()
            ]
        );
        assert_eq!(view.unlockable_count, 2);
        let free = entry(&view, "acme/src-a/proj-a/TASK-4");
        assert_eq!(free.state, ENTRY_OPEN);
        assert!(free.ready && free.unblocked);
        assert_eq!(shared_entry.state, ENTRY_OPEN);
    }

    #[test]
    fn unknown_dependency_is_never_ready_or_unblocked() {
        let a = source(
            "acme",
            "src-a",
            Some("proj-a"),
            PortfolioSourceState::Ok,
            vec![
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-1",
                    "Missing dep",
                    "To Do",
                    &["TASK-99"],
                    None,
                ),
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-2",
                    "Known plus missing",
                    "To Do",
                    &["TASK-3", "TASK-99"],
                    None,
                ),
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-3",
                    "Blocker",
                    "To Do",
                    &[],
                    None,
                ),
            ],
        );
        let view = build_portfolio_view(&[a], &WorkFilter::default(), 1_100, Some(300));
        let missing = entry(&view, "acme/src-a/proj-a/TASK-1");
        assert_eq!(missing.state, ENTRY_UNKNOWN);
        assert!(!missing.ready && !missing.unblocked, "{missing:?}");
        assert_eq!(missing.dependencies[0].state, DEP_NOT_IN_SLICE);
        let mixed = entry(&view, "acme/src-a/proj-a/TASK-2");
        assert_eq!(mixed.state, ENTRY_BLOCKED_UNKNOWN);
        assert!(!mixed.ready && !mixed.unblocked, "{mixed:?}");
        assert_eq!(view.blocked_unknown_count, 2);
        assert!(
            view.unlockable.is_empty(),
            "unknowns never unlock: {view:?}"
        );
    }

    #[test]
    fn down_or_stale_source_is_partial_with_served_revision_and_others_stay_useful() {
        let a = source(
            "acme",
            "src-a",
            Some("proj-a"),
            PortfolioSourceState::Ok,
            vec![item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-1",
                "Needs beta",
                "To Do",
                &["boards://acme/src-b/TASK-1@b1"],
                None,
            )],
        );
        let mut down_b = source(
            "acme",
            "src-b",
            Some("proj-b"),
            PortfolioSourceState::Unavailable,
            vec![item(
                "acme",
                "src-b",
                Some("proj-b"),
                "TASK-1",
                "Beta",
                "Done",
                &[],
                Some("b1"),
            )],
        );
        down_b.observed_at_unix = Some(900);
        let view = build_portfolio_view(
            &[a.clone(), down_b.clone()],
            &WorkFilter::default(),
            1_100,
            Some(300),
        );
        assert_eq!(view.coverage_status, "partial");
        assert_eq!(view.failed_sources, 1);
        let dependent = entry(&view, "acme/src-a/proj-a/TASK-1");
        assert_eq!(dependent.state, ENTRY_UNKNOWN, "{dependent:?}");
        assert_eq!(dependent.dependencies[0].state, DEP_UNKNOWN_SOURCE);
        assert!(!dependent.unblocked && !dependent.ready);
        // Down source contributes no entries but keeps its revision.
        assert_eq!(view.total_items, 1);
        let coverage_b = view
            .sources
            .iter()
            .find(|cov| cov.source_id.as_deref() == Some("src-b"))
            .expect("src-b coverage");
        assert_eq!(coverage_revision_value(coverage_b), "abcdef1");
        assert_eq!(coverage_b.visible_items, 0);

        // Stale by age: same shape, served revision retained.
        // Source A is observed fresh at the later instant.
        let mut stale_b = down_b;
        stale_b.state = PortfolioSourceState::Ok;
        stale_b.observed_at_unix = Some(100);
        let mut fresh_a = a;
        fresh_a.observed_at_unix = Some(9_900);
        let view = build_portfolio_view(
            &[fresh_a, stale_b],
            &WorkFilter::default(),
            10_000,
            Some(300),
        );
        assert_eq!(view.coverage_status, "partial");
        let coverage_b = view
            .sources
            .iter()
            .find(|cov| cov.source_id.as_deref() == Some("src-b"))
            .expect("src-b coverage");
        assert_eq!(coverage_b.state, "stale");
        assert!(coverage_b.stale);
        assert_eq!(coverage_revision_value(coverage_b), "abcdef1");
        let dependent = entry(&view, "acme/src-a/proj-a/TASK-1");
        assert_eq!(dependent.dependencies[0].state, DEP_UNKNOWN_SOURCE);
    }

    fn coverage_revision_value(coverage: &PortfolioSourceCoverage) -> &str {
        coverage
            .revision
            .as_ref()
            .expect("served revision")
            .value
            .as_str()
    }

    #[test]
    fn denied_source_is_redacted_and_all_down_is_unknown_coverage() {
        let mut denied = source(
            "acme",
            "src-b",
            Some("proj-b"),
            PortfolioSourceState::PermissionDenied,
            vec![item(
                "acme",
                "src-b",
                Some("proj-b"),
                "TASK-1",
                "Beta",
                "To Do",
                &[],
                Some("b1"),
            )],
        );
        denied.revision = SourceRevision::git_sha("0123abc", "HEAD").ok();
        let view = build_portfolio_view(&[denied], &WorkFilter::default(), 1_100, Some(300));
        assert_eq!(view.coverage_status, "unknown");
        assert_eq!(view.withheld_sources, 1);
        assert_eq!(view.total_items, 0);
        let coverage = &view.sources[0];
        assert_eq!(coverage.source_id, None);
        assert_eq!(coverage.source_hrn, None);
        assert_eq!(coverage.revision, None);
        assert_eq!(coverage.state, "permission-denied");
    }

    #[test]
    fn dependency_cycle_is_blocked_without_self_blocker_or_unlock() {
        // X <-> Y cycle plus one healthy sole-blocker pair: the
        // list terminates, both cycle members stay blocked, the
        // root never lists or counts itself, and no cycle pair
        // is unlockable. The healthy pair is untouched.
        let a = source(
            "acme",
            "src-a",
            Some("proj-a"),
            PortfolioSourceState::Ok,
            vec![
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-20",
                    "Cycle X",
                    "To Do",
                    &["TASK-21"],
                    None,
                ),
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-21",
                    "Cycle Y",
                    "To Do",
                    &["TASK-20"],
                    None,
                ),
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-30",
                    "Healthy dependent",
                    "To Do",
                    &["TASK-31"],
                    None,
                ),
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-31",
                    "Healthy blocker",
                    "To Do",
                    &[],
                    None,
                ),
            ],
        );
        let view = build_portfolio_view(&[a], &WorkFilter::default(), 1_100, Some(300));
        let x = entry(&view, "acme/src-a/proj-a/TASK-20");
        let y = entry(&view, "acme/src-a/proj-a/TASK-21");
        assert_eq!(x.state, ENTRY_BLOCKED, "{x:?}");
        assert_eq!(y.state, ENTRY_BLOCKED, "{y:?}");
        assert_eq!(
            x.transitive_blocker_keys,
            vec!["acme/src-a/proj-a/TASK-21".to_string()],
            "{x:?}"
        );
        assert_eq!(
            y.transitive_blocker_keys,
            vec!["acme/src-a/proj-a/TASK-20".to_string()],
            "{y:?}"
        );
        assert!(!x.ready && !x.unblocked && !y.ready && !y.unblocked);
        // Union is {Y, X, TASK-31}: each cycle member counted
        // once as the other's blocker, never as its own.
        assert_eq!(view.unique_blocker_count, 3, "{view:?}");
        assert_eq!(
            view.unlockable,
            vec![PortfolioUnlock {
                blocker_key: "acme/src-a/proj-a/TASK-31".to_string(),
                dependent_key: "acme/src-a/proj-a/TASK-30".to_string(),
            }],
            "{view:?}"
        );
        let blocker = entry(&view, "acme/src-a/proj-a/TASK-31");
        assert_eq!(
            blocker.unlocks,
            vec!["acme/src-a/proj-a/TASK-30".to_string()]
        );
    }

    #[test]
    fn self_dependency_is_blocked_without_counting_itself() {
        let a = source(
            "acme",
            "src-a",
            Some("proj-a"),
            PortfolioSourceState::Ok,
            vec![item(
                "acme",
                "src-a",
                Some("proj-a"),
                "TASK-22",
                "Self dep",
                "To Do",
                &["TASK-22"],
                None,
            )],
        );
        let view = build_portfolio_view(&[a], &WorkFilter::default(), 1_100, Some(300));
        let entry = entry(&view, "acme/src-a/proj-a/TASK-22");
        assert_eq!(entry.state, ENTRY_BLOCKED, "{entry:?}");
        assert!(entry.transitive_blocker_keys.is_empty(), "{entry:?}");
        assert!(!entry.ready && !entry.unblocked, "{entry:?}");
        assert_eq!(view.unique_blocker_count, 0, "{view:?}");
        assert!(view.unlockable.is_empty(), "{view:?}");
        assert!(entry.unlocks.is_empty(), "{entry:?}");
    }

    #[test]
    fn exact_duplicate_key_open_is_uniform_not_found() {
        // Two files carrying the same complete key in one
        // source: both list, but opening the exact key is the
        // same uniform NotFound as an absent task, never the
        // first entry in silence.
        let a = source(
            "acme",
            "src-a",
            Some("proj-a"),
            PortfolioSourceState::Ok,
            vec![
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-1",
                    "Dup A",
                    "To Do",
                    &[],
                    Some("d1"),
                ),
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-1",
                    "Dup B",
                    "Done",
                    &[],
                    Some("d1"),
                ),
            ],
        );
        let view = build_portfolio_view(
            std::slice::from_ref(&a),
            &WorkFilter::default(),
            1_100,
            Some(300),
        );
        assert_eq!(view.total_items, 2, "{view:?}");
        let duplicate = open_portable_link(
            std::slice::from_ref(&a),
            "acme/src-a/proj-a/TASK-1@d1",
            1_100,
            Some(300),
        );
        let missing = open_portable_link(
            std::slice::from_ref(&a),
            "acme/src-a/proj-a/TASK-9@d1",
            1_100,
            Some(300),
        );
        assert_eq!(duplicate, Err(PortfolioError::NotFound));
        assert_eq!(duplicate, missing);
    }

    #[test]
    fn portfolio_key_round_trips_and_identity_converts() {
        let identity = TaskIdentity {
            account: "acme".to_string(),
            source_id: "src-b".to_string(),
            task_id: "TASK-7".to_string(),
            incarnation: Some("inc-9".to_string()),
        };
        let key =
            PortfolioKey::from_identity(&identity, Some("proj-b".to_string())).expect("valid key");
        assert_eq!(key.canonical(), "acme/src-b/proj-b/TASK-7@inc-9");
        assert_eq!(PortfolioKey::parse(&key.canonical()), Some(key.clone()));
        assert_eq!(key.deep_link(), "boards://acme/src-b/TASK-7@inc-9");
        assert_eq!(key.task_identity(), identity);
        let bare = PortfolioKey::new("acme", "src-b", None, "TASK-7", None).expect("key");
        assert_eq!(bare.canonical(), "acme/src-b/-/TASK-7");
        assert_eq!(PortfolioKey::parse("acme/src-b/-/TASK-7"), Some(bare));
        assert_eq!(PortfolioKey::parse("acme/src-b/TASK-7"), None);
        assert_eq!(PortfolioKey::new("", "src-b", None, "TASK-7", None), None);
    }

    fn sim_item(id: &str, status: &str, deps: &[&str]) -> PortfolioTaskInput {
        item(
            "acme",
            "src-a",
            Some("proj-a"),
            id,
            &format!("Title {id}"),
            status,
            deps,
            None,
        )
    }

    fn sim_view(items: Vec<PortfolioTaskInput>) -> PortfolioView {
        let input = source(
            "acme",
            "src-a",
            Some("proj-a"),
            PortfolioSourceState::Ok,
            items,
        );
        build_portfolio_view(
            std::slice::from_ref(&input),
            &WorkFilter::default(),
            1_100,
            Some(300),
        )
    }

    fn sim_key(id: &str) -> String {
        format!("acme/src-a/proj-a/{id}")
    }

    fn four_workers() -> Vec<String> {
        ["agent-1", "agent-2", "agent-3", "agent-4"]
            .iter()
            .map(|worker| worker.to_string())
            .collect()
    }

    fn simulated<'a>(
        simulation: &'a PortfolioAssignmentSimulation,
        task_id: &str,
    ) -> &'a SimulatedAssignment {
        simulation
            .assignments
            .iter()
            .find(|assignment| assignment.task_id == task_id)
            .unwrap_or_else(|| panic!("assignment for {task_id} missing: {simulation:?}"))
    }

    fn unassigned<'a>(
        simulation: &'a PortfolioAssignmentSimulation,
        task_id: &str,
    ) -> &'a UnassignedTask {
        simulation
            .unassigned
            .iter()
            .find(|task| task.task_id == task_id)
            .unwrap_or_else(|| panic!("unassigned {task_id} missing: {simulation:?}"))
    }

    #[test]
    fn four_agents_never_receive_blocked_tasks_ties_are_explained_and_no_reservation_is_acquired() {
        // Chain A -> B -> C, E joins after A and D, F hangs on a
        // missing dependency, I/J form a cycle, H is completed.
        let view = sim_view(vec![
            sim_item("TASK-A", "To Do", &[]),
            sim_item("TASK-B", "To Do", &["TASK-A"]),
            sim_item("TASK-C", "To Do", &["TASK-B"]),
            sim_item("TASK-D", "To Do", &[]),
            sim_item("TASK-E", "To Do", &["TASK-A", "TASK-D"]),
            sim_item("TASK-F", "To Do", &["TASK-MISSING"]),
            sim_item("TASK-G", "To Do", &["TASK-F"]),
            sim_item("TASK-H", "Done", &[]),
            sim_item("TASK-I", "To Do", &["TASK-J"]),
            sim_item("TASK-J", "To Do", &["TASK-I"]),
        ]);
        let simulation =
            simulate_portfolio_assignment(&view, &four_workers(), &[]).expect("simulation");

        assert_eq!(simulation.reservations_acquired, 0);
        assert_eq!(simulation.rounds, 3);
        // Dependency rounds: roots first, dependents only later.
        assert_eq!(simulated(&simulation, "TASK-A").round, 0);
        assert_eq!(simulated(&simulation, "TASK-D").round, 0);
        assert_eq!(simulated(&simulation, "TASK-B").round, 1);
        assert_eq!(simulated(&simulation, "TASK-E").round, 1);
        assert_eq!(simulated(&simulation, "TASK-C").round, 2);
        // Least-loaded by count, caller order breaking worker ties.
        assert_eq!(simulated(&simulation, "TASK-A").worker, "agent-1");
        assert_eq!(simulated(&simulation, "TASK-D").worker, "agent-2");
        assert_eq!(simulated(&simulation, "TASK-B").worker, "agent-3");
        assert_eq!(simulated(&simulation, "TASK-E").worker, "agent-4");
        assert_eq!(simulated(&simulation, "TASK-C").worker, "agent-1");
        assert_eq!(
            simulation
                .workers
                .iter()
                .map(|worker| worker.assigned_count)
                .collect::<Vec<_>>(),
            vec![2, 1, 1, 1]
        );

        // No assigned task waited on a dependency that was neither
        // completed in the view nor assigned in an earlier round.
        let round_of: std::collections::BTreeMap<&str, usize> = simulation
            .assignments
            .iter()
            .map(|assignment| (assignment.task_key.as_str(), assignment.round))
            .collect();
        for assignment in &simulation.assignments {
            let task_entry = entry(&view, &assignment.task_key);
            for dep in &task_entry.dependencies {
                if dep.state == DEP_RESOLVED_NOT_COMPLETED {
                    let target = dep.resolved_key.as_deref().expect("resolved dep");
                    assert!(
                        round_of[target] < assignment.round,
                        "{assignment:?} depends on {target} from round {}",
                        round_of[target]
                    );
                }
            }
            // Every tie-break is stated and replayable.
            assert!(
                assignment
                    .tie_break_keys
                    .iter()
                    .any(|key| key.starts_with("dependents-impact=")),
                "{assignment:?}"
            );
            assert!(
                assignment
                    .tie_break_keys
                    .iter()
                    .any(|key| key.starts_with("canonical-key=")),
                "{assignment:?}"
            );
            assert!(assignment.explanation.contains("Round"), "{assignment:?}");
            assert!(
                assignment.explanation.contains("least loaded"),
                "{assignment:?}"
            );
        }

        // Blocked, unknown, cyclic and completed tasks are named
        // unassigned, never silently dropped or assigned.
        assert_eq!(unassigned(&simulation, "TASK-F").reason, UNASSIGNED_UNKNOWN);
        assert_eq!(unassigned(&simulation, "TASK-G").reason, UNASSIGNED_UNKNOWN);
        assert_eq!(
            unassigned(&simulation, "TASK-H").reason,
            UNASSIGNED_COMPLETED
        );
        assert_eq!(unassigned(&simulation, "TASK-I").reason, UNASSIGNED_BLOCKED);
        assert_eq!(
            unassigned(&simulation, "TASK-I").blocking_task_keys,
            vec![sim_key("TASK-J")]
        );
        assert_eq!(
            unassigned(&simulation, "TASK-J").blocking_task_keys,
            vec![sim_key("TASK-I")]
        );
        assert!(!simulation.assignments.iter().any(|assignment| matches!(
            assignment.task_id.as_str(),
            "TASK-F" | "TASK-G" | "TASK-H" | "TASK-I" | "TASK-J"
        )));

        // Without duration data, uncertainty is declared; nothing
        // is invented to fill it.
        assert_eq!(simulation.duration_status, DURATION_STATUS_UNKNOWN);
        assert_eq!(
            simulation.absent_data,
            vec![ABSENT_DURATION_DATA.to_string()]
        );
        assert!(simulation
            .assignments
            .iter()
            .all(|assignment| assignment.duration_uncertain
                && assignment.known_duration_secs.is_none()));
    }

    #[test]
    fn same_file_warns_with_predicted_and_observed_origins_and_stays_advisory() {
        let view = sim_view(vec![
            sim_item("TASK-1", "To Do", &[]),
            sim_item("TASK-2", "To Do", &[]),
            sim_item("TASK-3", "To Do", &["TASK-1"]),
            sim_item("TASK-4", "To Do", &["TASK-99"]),
        ]);
        let hints = vec![
            TaskFileHint {
                task_key: sim_key("TASK-1"),
                predicted_files: vec!["src/shared.rs".to_string(), "src/only-1.rs".to_string()],
                observed_files: Vec::new(),
                known_duration_secs: None,
            },
            TaskFileHint {
                task_key: sim_key("TASK-2"),
                predicted_files: Vec::new(),
                observed_files: vec!["src/shared.rs".to_string()],
                known_duration_secs: None,
            },
            TaskFileHint {
                task_key: sim_key("TASK-3"),
                predicted_files: vec!["src/shared.rs".to_string()],
                observed_files: vec!["src/shared.rs".to_string()],
                known_duration_secs: None,
            },
            // Unassigned (unknown dependency): its claim on the
            // same file must not enter the assigned collision.
            TaskFileHint {
                task_key: sim_key("TASK-4"),
                predicted_files: vec!["src/shared.rs".to_string()],
                observed_files: Vec::new(),
                known_duration_secs: None,
            },
        ];
        let simulation =
            simulate_portfolio_assignment(&view, &four_workers(), &hints).expect("simulation");

        assert_eq!(simulation.file_collisions.len(), 1, "{simulation:?}");
        let warning = &simulation.file_collisions[0];
        assert_eq!(warning.file, "src/shared.rs");
        assert!(warning.advisory_only);
        assert_eq!(warning.authority_effect, "none");
        assert!(warning.explanation.contains("neither grants nor denies"));
        let origins_of = |task_id: &str| {
            warning
                .tasks
                .iter()
                .find(|task| task.task_key == sim_key(task_id))
                .unwrap_or_else(|| panic!("{task_id} missing from {warning:?}"))
                .origins
                .clone()
        };
        assert_eq!(
            origins_of("TASK-1"),
            vec![FILE_ORIGIN_PREDICTED.to_string()]
        );
        assert_eq!(origins_of("TASK-2"), vec![FILE_ORIGIN_OBSERVED.to_string()]);
        assert_eq!(
            origins_of("TASK-3"),
            vec![
                FILE_ORIGIN_OBSERVED.to_string(),
                FILE_ORIGIN_PREDICTED.to_string()
            ]
        );
        assert!(!warning
            .tasks
            .iter()
            .any(|task| task.task_key == sim_key("TASK-4")));
        assert_eq!(unassigned(&simulation, "TASK-4").reason, UNASSIGNED_UNKNOWN);
    }

    #[test]
    fn known_durations_are_echoed_and_missing_ones_stay_uncertain_not_invented() {
        let view = sim_view(vec![
            sim_item("TASK-1", "To Do", &[]),
            sim_item("TASK-2", "To Do", &[]),
        ]);
        let hint = |id: &str, duration: Option<u64>| TaskFileHint {
            task_key: sim_key(id),
            predicted_files: Vec::new(),
            observed_files: Vec::new(),
            known_duration_secs: duration,
        };

        let all_known = simulate_portfolio_assignment(
            &view,
            &four_workers(),
            &[hint("TASK-1", Some(120)), hint("TASK-2", Some(45))],
        )
        .expect("simulation");
        assert_eq!(all_known.duration_status, DURATION_STATUS_KNOWN);
        assert!(all_known.absent_data.is_empty());
        assert_eq!(
            simulated(&all_known, "TASK-1").known_duration_secs,
            Some(120)
        );
        assert_eq!(
            simulated(&all_known, "TASK-2").known_duration_secs,
            Some(45)
        );
        assert!(all_known
            .assignments
            .iter()
            .all(|assignment| !assignment.duration_uncertain));

        let mixed = simulate_portfolio_assignment(
            &view,
            &four_workers(),
            &[hint("TASK-1", Some(120)), hint("TASK-2", None)],
        )
        .expect("simulation");
        assert_eq!(mixed.duration_status, DURATION_STATUS_UNKNOWN);
        assert_eq!(mixed.absent_data, vec![ABSENT_DURATION_DATA.to_string()]);
        assert_eq!(simulated(&mixed, "TASK-1").known_duration_secs, Some(120));
        assert!(!simulated(&mixed, "TASK-1").duration_uncertain);
        assert_eq!(simulated(&mixed, "TASK-2").known_duration_secs, None);
        assert!(simulated(&mixed, "TASK-2").duration_uncertain);
    }

    #[test]
    fn simulation_rejects_malformed_input_with_typed_errors_not_panics() {
        let view = sim_view(vec![sim_item("TASK-1", "To Do", &[])]);
        let workers = four_workers();
        let hint = |task_key: &str, files: &[&str], duration: Option<u64>| TaskFileHint {
            task_key: task_key.to_string(),
            predicted_files: files.iter().map(|file| file.to_string()).collect(),
            observed_files: Vec::new(),
            known_duration_secs: duration,
        };

        assert_eq!(
            simulate_portfolio_assignment(&view, &[], &[]),
            Err(AssignmentSimulationError::EmptyWorkers)
        );
        assert_eq!(
            simulate_portfolio_assignment(
                &view,
                &["agent-1".to_string(), "agent-1".to_string()],
                &[]
            ),
            Err(AssignmentSimulationError::DuplicateWorker(
                "agent-1".to_string()
            ))
        );
        assert_eq!(
            simulate_portfolio_assignment(&view, &["bad worker".to_string()], &[]),
            Err(AssignmentSimulationError::InvalidWorker(
                "bad worker".to_string()
            ))
        );
        assert_eq!(
            simulate_portfolio_assignment(
                &view,
                &workers,
                &[hint("acme/src-x/-/TASK-9", &[], None)]
            ),
            Err(AssignmentSimulationError::UnknownTask(
                "acme/src-x/-/TASK-9".to_string()
            ))
        );
        assert_eq!(
            simulate_portfolio_assignment(
                &view,
                &workers,
                &[hint(&sim_key("TASK-1"), &[" "], None)]
            ),
            Err(AssignmentSimulationError::InvalidFile(" ".to_string()))
        );
        assert_eq!(
            simulate_portfolio_assignment(
                &view,
                &workers,
                &[hint(&sim_key("TASK-1"), &[], Some(0))]
            ),
            Err(AssignmentSimulationError::InvalidDuration(sim_key(
                "TASK-1"
            )))
        );
        assert_eq!(
            simulate_portfolio_assignment(
                &view,
                &workers,
                &[
                    hint(&sim_key("TASK-1"), &[], Some(10)),
                    hint(&sim_key("TASK-1"), &[], Some(20)),
                ],
            ),
            Err(AssignmentSimulationError::ConflictingDuration(sim_key(
                "TASK-1"
            )))
        );
    }

    #[test]
    fn cross_project_blocking_and_tie_breaks_are_deterministic_and_replayable() {
        // AC1 characterization (HDB-156): a shared blocker in
        // src-b blocks a chain in src-a through a portable link,
        // an unknown dependency is never assignable, and the
        // simulation ranking (dependents-impact, listed unlocks,
        // canonical key) plus least-loaded worker selection
        // (caller order breaking ties) reproduce exactly when
        // the view and the simulation are rebuilt.
        let a = source(
            "acme",
            "src-a",
            Some("proj-a"),
            PortfolioSourceState::Ok,
            vec![
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-1",
                    "Needs shared",
                    "To Do",
                    &["boards://acme/src-b/TASK-5@s1"],
                    None,
                ),
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-2",
                    "Needs one",
                    "To Do",
                    &["TASK-1"],
                    None,
                ),
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-3",
                    "Free",
                    "To Do",
                    &[],
                    None,
                ),
                item(
                    "acme",
                    "src-a",
                    Some("proj-a"),
                    "TASK-4",
                    "Missing dep",
                    "To Do",
                    &["TASK-MISSING"],
                    None,
                ),
            ],
        );
        let b = source(
            "acme",
            "src-b",
            Some("proj-b"),
            PortfolioSourceState::Ok,
            vec![
                item(
                    "acme",
                    "src-b",
                    Some("proj-b"),
                    "TASK-5",
                    "Shared",
                    "To Do",
                    &[],
                    Some("s1"),
                ),
                item(
                    "acme",
                    "src-b",
                    Some("proj-b"),
                    "TASK-6",
                    "Done shared",
                    "Done",
                    &[],
                    None,
                ),
            ],
        );
        let sources = vec![a, b];
        let view = build_portfolio_view(&sources, &WorkFilter::default(), 1_100, Some(300));
        assert_eq!(
            view,
            build_portfolio_view(&sources, &WorkFilter::default(), 1_100, Some(300)),
            "rebuilt view must be identical: {view:?}"
        );
        let shared_key = "acme/src-b/proj-b/TASK-5@s1";
        let needs_shared = entry(&view, "acme/src-a/proj-a/TASK-1");
        assert_eq!(
            needs_shared.dependencies[0].resolved_key.as_deref(),
            Some(shared_key)
        );
        assert_eq!(needs_shared.dependencies[0].state, DEP_RESOLVED_NOT_COMPLETED);
        assert_eq!(needs_shared.state, ENTRY_BLOCKED);
        assert_eq!(
            needs_shared.transitive_blocker_keys,
            vec![shared_key.to_string()]
        );
        let needs_one = entry(&view, "acme/src-a/proj-a/TASK-2");
        assert_eq!(
            needs_one.transitive_blocker_keys,
            vec![
                "acme/src-a/proj-a/TASK-1".to_string(),
                shared_key.to_string()
            ]
        );
        let missing = entry(&view, "acme/src-a/proj-a/TASK-4");
        assert_eq!(missing.state, ENTRY_UNKNOWN);
        assert_eq!(missing.dependencies[0].state, DEP_NOT_IN_SLICE);
        assert_eq!(view.unique_blocker_count, 2, "{view:?}");
        assert_eq!(
            view.unlockable,
            vec![
                PortfolioUnlock {
                    blocker_key: "acme/src-a/proj-a/TASK-1".to_string(),
                    dependent_key: "acme/src-a/proj-a/TASK-2".to_string(),
                },
                PortfolioUnlock {
                    blocker_key: shared_key.to_string(),
                    dependent_key: "acme/src-a/proj-a/TASK-1".to_string(),
                },
            ],
            "{view:?}"
        );

        // Caller order is agent-2 before agent-1 on purpose: the
        // least-loaded tie must follow caller order, never the
        // alphabetical order of the worker identifiers.
        let workers = vec!["agent-2".to_string(), "agent-1".to_string()];
        let simulation =
            simulate_portfolio_assignment(&view, &workers, &[]).expect("simulation");
        assert_eq!(
            simulation,
            simulate_portfolio_assignment(&view, &workers, &[]).expect("rerun simulation")
        );
        assert_eq!(simulation.rounds, 3, "{simulation:?}");
        assert_eq!(simulation.reservations_acquired, 0);
        let placements: Vec<(&str, &str, usize, usize)> = simulation
            .assignments
            .iter()
            .map(|assignment| {
                (
                    assignment.task_id.as_str(),
                    assignment.worker.as_str(),
                    assignment.round,
                    assignment.rank_in_round,
                )
            })
            .collect();
        assert_eq!(
            placements,
            vec![
                ("TASK-5", "agent-2", 0, 0),
                ("TASK-3", "agent-1", 0, 1),
                ("TASK-1", "agent-2", 1, 0),
                ("TASK-2", "agent-1", 2, 0),
            ],
            "{simulation:?}"
        );
        assert_eq!(
            simulated(&simulation, "TASK-5").tie_break_keys,
            vec![
                "dependents-impact=2".to_string(),
                "listed-unlocks=1".to_string(),
                format!("canonical-key={shared_key}"),
                "worker=agent-2".to_string(),
                "worker-assigned-before=0".to_string(),
            ]
        );
        assert_eq!(
            simulation
                .workers
                .iter()
                .map(|worker| (worker.worker.as_str(), worker.assigned_count))
                .collect::<Vec<_>>(),
            vec![("agent-2", 2), ("agent-1", 2)]
        );
        assert_eq!(unassigned(&simulation, "TASK-4").reason, UNASSIGNED_UNKNOWN);
        assert!(unassigned(&simulation, "TASK-4").blocking_task_keys.is_empty());
        assert_eq!(
            unassigned(&simulation, "TASK-6").reason,
            UNASSIGNED_COMPLETED
        );
        assert!(!simulation.assignments.iter().any(|assignment| matches!(
            assignment.task_id.as_str(),
            "TASK-4" | "TASK-6"
        )));
    }
}
