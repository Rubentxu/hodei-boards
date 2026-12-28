//! Git event registry (HDB-80 / DIST-GIT2): branch, commit and
//! merge links built from the brief local hook events of HDB-79.
//!
//! The managed hook scripts stay brief and local: they only append
//! one event per concrete occurrence (fresh `EventId` plus the
//! semantic idempotency-key digest, HDB-106) carrying the checkout
//! destination captured at occurrence time. Since HDB-107 new
//! lines are minimized v4 records (alias, locator digest, refs
//! and hashes; never full arguments or a credential-bearing
//! address), while v1/v2/v3 lines stay readable and resolve the
//! same destination; an unknown line version is a diagnostic,
//! never a guess. This module is the
//! consumer: reprocessing one occurrence collapses to one effect
//! here, while two genuine occurrences of equal content stay
//! distinguishable. Reconciliation
//! reads the event log, the captured checkout identities (CTX3 /
//! HDB-69), the task-worktree manifests and read-only Git state, and
//! writes one local registry (`git-links.json` in the clone-common
//! Git directory). It never runs a Git command that could fire a
//! hook (no commit, checkout, merge or hook execution), never
//! touches the network, and never waits on a daemon or server, so
//! recording can neither block Git nor recurse into the hooks.
//!
//! Binding rules are conservative by construction: a task is bound
//! only when a task-worktree manifest entry matches the captured
//! checkout exactly (worktree root, clone-common directory and
//! branch). A branch-name coincidence alone only ever suggests a
//! task. Revalidation at consumption time compares the captured
//! destination with the checkout that resolves now; a drift (a
//! later switch, a moved tree) is kept as a recoverable diagnostic
//! on the link and never reassigns the link to a different task or
//! checkout. Restoring a file (`post-checkout` with the file flag)
//! is recorded as a file-only checkout and changes no binding. A
//! commit emitted by Boards itself (through `git_write`) and the
//! matching `post-commit` hook event converge on one link keyed by
//! the commit identity. A merge counts as integrated only when no
//! unresolved merge stands at the captured checkout for the
//! captured HEAD; otherwise the link stays pending with a
//! diagnostic a later reconciliation can clear.
//!
//! Push publication (HDB-81 / DIST-GIT3) consumes the `pre-push`
//! events of HDB-79 as intention only. Reconciliation turns each
//! captured pre-push into one attempt record in a sibling local
//! registry (`git-pushes.json`), every requested ref starting
//! `requested` — a hook proves somebody asked, never that the
//! remote published. Confirmation arrives afterwards, through
//! the explicit remote-reference query of `verify_git_pushes`
//! (`git ls-remote` against the resolved remote, bounded by a
//! timeout that stays `unknown`, never a success) or through an
//! authenticated provider event recorded with
//! `record_provider_push_event`. Both converge on the same
//! attempt identity, so a repeated webhook and a later query
//! reconcile without duplicating records. A proven rejection
//! (the remote answered no, or a definitive query still shows
//! the previous commit) stays distinct from an unknown outcome
//! (disconnect or timeout). Integration is joined only from a
//! GitLink merge already recorded as integrated whose merge
//! commit is (or has as a parent) the confirmed commit; a
//! confirmed push never closes a task and never implies a merge.
//!
//! Rewrite traceability (HDB-82 / DIST-GIT4) consumes the
//! `post-rewrite` events of HDB-79 as one `rewrite` link per
//! captured event in this same registry (no second link book):
//! every reported old-to-new pair is conserved verbatim, including
//! a squash reporting several origins against one destination.
//! Commit links a captured chain supersedes gain a diagnostic
//! naming the terminal commit; the evidence layer derives
//! `needs-revalidation` for supports bound to superseded
//! revisions from these pairs. Without a hook, reconciliation
//! instead checks that each registered commit still resolves and
//! stays reachable from HEAD at its captured checkout: an
//! unexplained divergence is flagged pending with a diagnostic,
//! the previous references are preserved untouched, and no
//! equivalence between commits is ever invented.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use hodei_boards_core::{PushPublication, RewritePair};

use crate::git_hooks::{HookCheckoutCapture, HOOKS_STATE_DIR};

mod capture;
mod parse;
mod push;
mod reconcile;
mod rewrites;

pub use push::{record_provider_push_event, verify_git_pushes};
pub use reconcile::{reconcile_git_events, record_boards_commit};
pub use rewrites::rewrite_pairs_from_links;

/// File, inside the hook state directory, holding the Git registry.
pub const GIT_REGISTRY_FILE: &str = "git-links.json";

/// Current registry schema version.
pub const GIT_REGISTRY_VERSION: u32 = 1;

/// File, inside the hook state directory, holding push attempts.
pub const GIT_PUSH_REGISTRY_FILE: &str = "git-pushes.json";

/// Current push registry schema version.
pub const GIT_PUSH_REGISTRY_VERSION: u32 = 1;

/// Bound for one explicit remote-reference query (HDB-81). A
/// query that exceeds it stays `unknown`; it is never a success.
pub const GIT_PUSH_QUERY_TIMEOUT_SECS: u64 = 15;

/// Failure of a Git event registry operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitEventsError {
    /// The start directory is not inside a Git work tree.
    NotGitRepository {
        /// Directory the lookup started from.
        path: String,
    },
    /// A Git command or filesystem operation failed.
    Message(String),
}

impl fmt::Display for GitEventsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotGitRepository { path } => write!(
                f,
                "not a Git repository: no Git work tree found from {path}; run this command inside a Git checkout"
            ),
            Self::Message(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for GitEventsError {}

/// Kind of a registered Git link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GitLinkKind {
    /// A branch checkout or worktree creation, captured as it happened.
    Checkout,
    /// A regular commit.
    Commit,
    /// A merge commit or a completed merge.
    Merge,
    /// A captured `post-rewrite` occurrence (amend, rebase,
    /// squash) conserving its origin/destination pairs (HDB-82).
    Rewrite,
}

impl GitLinkKind {
    /// Stable wire label of the kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Checkout => "checkout",
            Self::Commit => "commit",
            Self::Merge => "merge",
            Self::Rewrite => "rewrite",
        }
    }
}

/// Provenance of a registered Git link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GitLinkSource {
    /// Recorded from a local hook event.
    HookEvent,
    /// Recorded directly when Boards emitted the commit.
    BoardsCommit,
    /// Both provenances converged on the same single link.
    BoardsAndHook,
}

impl GitLinkSource {
    /// Stable wire label of the source.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HookEvent => "hook-event",
            Self::BoardsCommit => "boards-commit",
            Self::BoardsAndHook => "boards-and-hook",
        }
    }

    fn upgraded_with(self, other: Self) -> Self {
        if matches!(self, Self::BoardsCommit | Self::BoardsAndHook)
            || matches!(other, Self::BoardsCommit | Self::BoardsAndHook)
        {
            Self::BoardsAndHook
        } else {
            Self::HookEvent
        }
    }
}

/// One registered branch, commit or merge link.
///
/// The checkout is the destination captured when the event
/// happened, never a guess from the state at consumption time.
/// `task_id` is set only for an exact manifest binding (see the
/// module docs); branch-name coincidences land in
/// `suggested_task_ids` and never assign.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitLink {
    /// Stable link identity derived from kind, commit or event
    /// digest, and captured worktree root.
    pub id: String,
    /// Link kind.
    pub kind: GitLinkKind,
    /// Hook that produced the event, when hook-derived.
    pub hook: Option<String>,
    /// Commit the link refers to (new HEAD for checkouts).
    pub commit: Option<String>,
    /// Branch captured at occurrence time.
    pub branch: Option<String>,
    /// Checkout destination captured at occurrence time.
    pub checkout: HookCheckoutCapture,
    /// Task bound through an exact task-worktree manifest match.
    pub task_id: Option<String>,
    /// Tasks suggested by a branch-name coincidence only.
    pub suggested_task_ids: Vec<String>,
    /// Provenance of the link.
    pub source: GitLinkSource,
    /// Whether this was a file-only checkout (`git checkout -- path`,
    /// `git restore`): it changed no branch and binds no new task.
    pub file_only: bool,
    /// Whether a merge link counts as integrated. Always true for
    /// non-merge links; false while its merge stands unresolved.
    pub integrated: bool,
    /// Whether the link carries a recoverable diagnostic that a
    /// later reconciliation should clear (checkout drift, legacy
    /// capture without destination, unresolved merge).
    pub pending: bool,
    /// Recoverable diagnostics recorded on this link.
    pub diagnostics: Vec<String>,
    /// Digest of the originating hook event, when hook-derived.
    pub event_digest: Option<String>,
    /// Identity of the concrete originating occurrence, when the
    /// event carried one (HDB-106; v3/v4 events and v1 events with
    /// an occurrence field). Legacy v1/v2 events carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    /// Semantic idempotency key of the originating event: the
    /// content digest two genuine occurrences of equal content
    /// share (HDB-106).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<String>,
    /// Origin/destination pairs conserved from a `post-rewrite`
    /// event (HDB-82; rewrite links only, empty otherwise). A
    /// squash keeps several origins against one destination.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rewrites: Vec<RewritePair>,
    /// Rewrite command captured at occurrence time (`amend` or
    /// `rebase`; rewrite links only, when the event carried one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rewrite_command: Option<String>,
}

impl GitLink {
    /// Whether the link is bound to a task.
    #[must_use]
    pub fn is_bound(&self) -> bool {
        self.task_id.is_some()
    }
}

/// Outcome of one reconciliation pass.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitReconcileReport {
    /// Registry file written by this pass.
    pub registry_path: String,
    /// All registered links after this pass, in identity order.
    pub links: Vec<GitLink>,
    /// Global recoverable diagnostics (hook recording failures,
    /// malformed event lines, corrupt manifest copies, a merge in
    /// progress at the starting checkout).
    pub diagnostics: Vec<String>,
    /// Hook events consumed by this pass.
    pub events_seen: usize,
    /// Links created by this pass.
    pub links_added: usize,
    /// Push attempts after this pass (HDB-81), in identity order.
    /// Pre-push events only ever record intention here; this
    /// pass runs no network query, so no ref is confirmed by it
    /// (only the local merge join can advance a confirmed ref).
    pub pushes: Vec<PushPublication>,
    /// Push attempts created by this pass.
    pub pushes_added: usize,
    /// Every captured origin/destination rewrite pair in the
    /// registry after this pass (HDB-82), deduplicated and in
    /// origin/destination order. Empty when no `post-rewrite`
    /// event was ever captured: none are invented here.
    pub rewrites: Vec<RewritePair>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct GitRegistry {
    version: u32,
    #[serde(default)]
    links: Vec<GitLink>,
}

/// Path of the registry for one clone-common Git directory.
#[must_use]
pub fn git_registry_path(common_dir: &Path) -> PathBuf {
    common_dir.join(HOOKS_STATE_DIR).join(GIT_REGISTRY_FILE)
}

/// Path of the push registry for one clone-common Git directory.
#[must_use]
pub fn git_push_registry_path(common_dir: &Path) -> PathBuf {
    common_dir
        .join(HOOKS_STATE_DIR)
        .join(GIT_PUSH_REGISTRY_FILE)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct GitPushRegistry {
    version: u32,
    #[serde(default)]
    pushes: Vec<PushPublication>,
}

fn load_push_registry_file(path: &Path) -> Result<Vec<PushPublication>, GitEventsError> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(GitEventsError::Message(format!(
                "cannot read Git push registry {}: {error}",
                path.display()
            )))
        }
    };
    let registry: GitPushRegistry = serde_json::from_str(&content).map_err(|error| {
        GitEventsError::Message(format!(
            "Git push registry {} is corrupt ({error}); it was preserved untouched - fix or remove it and reconcile again",
            path.display()
        ))
    })?;
    Ok(registry.pushes)
}

/// Loads the registered push attempts of one clone (HDB-81).
///
/// A missing registry loads as empty; a corrupt one is a typed
/// error and the file is left untouched.
pub fn load_git_push_registry(common_dir: &Path) -> Result<Vec<PushPublication>, GitEventsError> {
    load_push_registry_file(&git_push_registry_path(common_dir))
}

fn save_push_registry_file(path: &Path, pushes: &[PushPublication]) -> Result<(), GitEventsError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            GitEventsError::Message(format!(
                "cannot create Git push registry directory {}: {error}",
                parent.display()
            ))
        })?;
    }
    let registry = GitPushRegistry {
        version: GIT_PUSH_REGISTRY_VERSION,
        pushes: pushes.to_vec(),
    };
    let content = serde_json::to_string_pretty(&registry).map_err(|error| {
        GitEventsError::Message(format!("cannot encode Git push registry: {error}"))
    })?;
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&temporary, format!("{content}\n")).map_err(|error| {
        GitEventsError::Message(format!(
            "cannot write Git push registry {}: {error}",
            path.display()
        ))
    })?;
    fs::rename(&temporary, path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        GitEventsError::Message(format!(
            "cannot store Git push registry {}: {error}",
            path.display()
        ))
    })?;
    Ok(())
}

fn load_registry_file(path: &Path) -> Result<Vec<GitLink>, GitEventsError> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(GitEventsError::Message(format!(
                "cannot read Git registry {}: {error}",
                path.display()
            )))
        }
    };
    let registry: GitRegistry = serde_json::from_str(&content).map_err(|error| {
        GitEventsError::Message(format!(
            "Git registry {} is corrupt ({error}); it was preserved untouched - fix or remove it and reconcile again",
            path.display()
        ))
    })?;
    Ok(registry.links)
}

/// Loads the registered Git links of one clone.
///
/// A missing registry loads as empty; a corrupt one is a typed
/// error and the file is left untouched.
pub fn load_git_registry(common_dir: &Path) -> Result<Vec<GitLink>, GitEventsError> {
    load_registry_file(&git_registry_path(common_dir))
}

fn save_registry_file(path: &Path, links: &[GitLink]) -> Result<(), GitEventsError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|error| {
            GitEventsError::Message(format!(
                "cannot create Git registry directory {}: {error}",
                parent.display()
            ))
        })?;
    }
    let registry = GitRegistry {
        version: GIT_REGISTRY_VERSION,
        links: links.to_vec(),
    };
    let content = serde_json::to_string_pretty(&registry)
        .map_err(|error| GitEventsError::Message(format!("cannot encode Git registry: {error}")))?;
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&temporary, format!("{content}\n")).map_err(|error| {
        GitEventsError::Message(format!(
            "cannot write Git registry {}: {error}",
            path.display()
        ))
    })?;
    fs::rename(&temporary, path).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        GitEventsError::Message(format!(
            "cannot store Git registry {}: {error}",
            path.display()
        ))
    })?;
    Ok(())
}

/// Outcome of one explicit push verification pass (HDB-81).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GitPushVerifyReport {
    /// Push registry file written by this pass.
    pub registry_path: String,
    /// All registered push attempts after this pass, in identity order.
    pub pushes: Vec<PushPublication>,
    /// Global recoverable diagnostics (unresolvable locators).
    pub diagnostics: Vec<String>,
    /// Remote-reference queries actually run by this pass.
    pub queries_run: usize,
    /// Refs whose state changed during this pass.
    pub transitions: usize,
}

/// One provider push notification (HDB-81).
///
/// The caller owns signature verification (it needs the
/// provider secret); `authenticated` must be true only for an
/// event whose signature verified. Unauthenticated events
/// never confirm anything and never create an attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderPushEvent {
    /// Provider event identity (idempotency key).
    pub event_id: String,
    /// Remote locator exactly as configured on this clone (the
    /// string Git reports for the remote), so the notification
    /// converges on the pre-push intention when both exist.
    pub remote_locator: String,
    /// Remote ref the provider reports.
    pub remote_ref: String,
    /// Commit the provider reports for the ref.
    pub commit: String,
    /// Whether the caller authenticated the event.
    pub authenticated: bool,
}

#[cfg(test)]
mod tests;
