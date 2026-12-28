//! Portfolio scope (HDB-156): global identity, portable
//! references and already-authorized source inputs;
//! nothing is read here.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::experience::{DeepLink, WorkTaskInput};
use crate::extension::TaskIdentity;
use crate::federation::{GlobalWorkItemId, SourceRevision};

pub(super) fn valid_token(value: &str) -> bool {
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
pub(super) fn declared_revision(revision: &SourceRevision, dirty: bool) -> PortfolioRevisionRef {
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
