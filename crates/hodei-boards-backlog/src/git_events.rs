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

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use hodei_boards_core::{
    parse_post_rewrite_pairs, parse_pre_push_refs, requested_push_publication, rewrite_terminal,
    transition_push_ref, PushEvidence, PushPublication, PushRefRequest, PushRefState, RewritePair,
};

use crate::git_hooks::{
    locator_argument_looks_like_value, remote_locator_digest_of, remote_locator_material,
    remote_name_of, HookCheckoutCapture, HOOKS_STATE_DIR, HOOK_EVENTS_FILE, HOOK_FAILURES_FILE,
};
use crate::locks::sha256_hex;
use crate::project::CheckoutIdentity;
use crate::workspace::{load_task_worktree_manifest, task_worktree_manifest_dir};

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

fn git_text_at(directory: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Whether two paths name the same place, tolerating symlinked
/// prefixes through canonicalization when both exist.
fn path_eq(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn path_str_eq(left: &str, right: &Path) -> bool {
    !left.is_empty() && path_eq(Path::new(left), right)
}

/// One parsed hook event line (v1 legacy, v2 with capture, v3
/// with occurrence identity, or v4 minimized, HDB-106/HDB-107).
///
/// A v4 line carries only the fields the builders below need:
/// the parser exposes the requested refs and rewrite pairs
/// through the same `stdin` view (reference and hash fields
/// only) and the rewrite command through `args`, while the
/// remote alias, locator digest and checkout flags travel in
/// their dedicated fields. Legacy lines keep their full
/// `args`/`stdin` views untouched.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedEvent {
    hook: String,
    /// Semantic idempotency key: the content digest carried as
    /// the digest field in v2 and the second identity field in
    /// v3/v4. Legacy lines have no occurrence identity.
    digest: String,
    /// Concrete occurrence identity, when the line carries one.
    event_id: Option<String>,
    args: Vec<String>,
    head: Option<String>,
    stdin: String,
    capture: Option<HookCheckoutCapture>,
    /// Remote alias of a minimized v4 `pre-push` line.
    remote_name: Option<String>,
    /// Digest of the raw remote locator of a minimized v4
    /// `pre-push` line; the raw locator itself never travels.
    remote_locator_digest: Option<String>,
    /// New HEAD argument of a minimized v4 `post-checkout` line.
    checkout_new_head: Option<String>,
    /// File-only flag of a minimized v4 `post-checkout` line.
    checkout_file_only: Option<bool>,
}

fn parse_event_line(line: &str) -> Result<ParsedEvent, String> {
    let mut fields = line.split('\t');
    let version = fields.next().unwrap_or_default();
    if version != "v1" && version != "v2" && version != "v3" && version != "v4" {
        return Err(format!("unknown event version {version:?}"));
    }
    let hook = fields.next().unwrap_or_default().to_string();
    // v3/v4 carry the occurrence identity first and the semantic
    // idempotency key second; v1/v2 carry only the key (their
    // digest), written when content deduplication still made the
    // line itself occurrence-unique.
    let (mut event_id, digest) = if version == "v3" || version == "v4" {
        let event_id = fields.next().unwrap_or_default().to_string();
        let digest = fields.next().unwrap_or_default().to_string();
        (Some(event_id), digest)
    } else {
        (None, fields.next().unwrap_or_default().to_string())
    };
    if hook.is_empty() || digest.is_empty() {
        return Err("event line misses hook or digest".to_string());
    }
    if event_id.as_deref().is_some_and(str::is_empty) {
        return Err("v3 event line misses its occurrence identity".to_string());
    }
    let mut args: Vec<String> = Vec::new();
    let mut head: Option<String> = None;
    let mut stdin = String::new();
    let mut capture = HookCheckoutCapture::default();
    let mut has_capture = false;
    let mut remote_name: Option<String> = None;
    let mut remote_locator_digest: Option<String> = None;
    let mut checkout_new_head: Option<String> = None;
    let mut checkout_file_only: Option<bool> = None;
    for field in fields {
        let Some((key, value)) = field.split_once('=') else {
            return Err(format!("event field without '=': {field:?}"));
        };
        match key {
            "args" => args = value.split_whitespace().map(str::to_string).collect(),
            "head" => head = (!value.is_empty() && value != "none").then(|| value.to_string()),
            "stdin" => stdin = value.to_string(),
            "branch" => {
                capture.branch = value.to_string();
                has_capture = true;
            }
            "root" => {
                capture.worktree_root = value.to_string();
                has_capture = true;
            }
            "gitdir" => {
                capture.git_dir = value.to_string();
                has_capture = true;
            }
            "common" => {
                capture.common_dir = value.to_string();
                has_capture = true;
            }
            "detached" => capture.detached = value == "1",
            // v1 lines written by the Rust recorder carry their
            // occurrence identity as a field (HDB-106).
            "eventId" if !value.is_empty() => event_id = Some(value.to_string()),
            // Minimized v4 fields (HDB-107): refs and rewrite
            // pairs are reference/hash data the builders need, so
            // they surface through the same stdin view; the
            // rewrite command surfaces as the single argument.
            "refs" | "rewrites" => stdin = value.to_string(),
            "command" if !value.is_empty() => args = vec![value.to_string()],
            "remoteName" => remote_name = Some(value.to_string()),
            "locatorDigest" => remote_locator_digest = Some(value.to_string()),
            "newHead" => checkout_new_head = Some(value.to_string()),
            "fileOnly" => checkout_file_only = Some(value == "1"),
            _ => {}
        }
    }
    if version == "v4"
        && hook == "pre-push"
        && remote_locator_digest
            .as_deref()
            .is_none_or(|digest| digest.is_empty())
    {
        return Err("v4 pre-push event line misses its locator digest".to_string());
    }
    Ok(ParsedEvent {
        hook,
        digest,
        event_id,
        args,
        head,
        stdin,
        capture: has_capture.then_some(capture),
        remote_name,
        remote_locator_digest,
        checkout_new_head,
        checkout_file_only,
    })
}

/// One task-worktree manifest entry flattened for binding.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ManifestBinding {
    task_id: String,
    worktree: PathBuf,
    source_common_dir: PathBuf,
    branch: String,
    removed: bool,
}

fn load_bindings(common_dir: &Path) -> (Vec<ManifestBinding>, Vec<String>) {
    let dir = task_worktree_manifest_dir(common_dir);
    let mut diagnostics = Vec::new();
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return (Vec::new(), diagnostics)
        }
        Err(error) => {
            diagnostics.push(format!(
                "cannot read task-worktree manifests in {}: {error}",
                dir.display()
            ));
            return (Vec::new(), diagnostics);
        }
    };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    paths.sort();
    let mut bindings = Vec::new();
    for path in paths {
        match load_task_worktree_manifest(&path) {
            Ok(manifest) => {
                for entry in manifest.entries {
                    bindings.push(ManifestBinding {
                        task_id: manifest.task_id.clone(),
                        worktree: entry.worktree,
                        source_common_dir: entry.source_common_dir,
                        branch: entry.branch,
                        removed: entry.status.as_str() == "removed",
                    });
                }
            }
            Err(error) => diagnostics.push(format!(
                "task-worktree manifest {} is unreadable and was skipped: {error}",
                path.display()
            )),
        }
    }
    (bindings, diagnostics)
}

/// Outcome of resolving a captured checkout against the manifests.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct TaskResolution {
    task_id: Option<String>,
    suggested_task_ids: Vec<String>,
    diagnostics: Vec<String>,
}

/// Binds only on an exact manifest match; a branch-name coincidence
/// with a different checkout only suggests its task.
fn resolve_task_binding(
    captured: &HookCheckoutCapture,
    bindings: &[ManifestBinding],
) -> TaskResolution {
    let mut resolution = TaskResolution::default();
    if captured.branch.is_empty() && !captured.detached {
        return resolution;
    }
    let bound: Vec<&ManifestBinding> = bindings
        .iter()
        .filter(|entry| {
            !entry.removed
                && !captured.branch.is_empty()
                && entry.branch == captured.branch
                && path_str_eq(&captured.worktree_root, &entry.worktree)
                && path_str_eq(&captured.common_dir, &entry.source_common_dir)
        })
        .collect();
    let mut bound_tasks: Vec<String> = bound.iter().map(|e| e.task_id.clone()).collect();
    bound_tasks.sort();
    bound_tasks.dedup();
    if bound_tasks.len() == 1 {
        resolution.task_id = bound_tasks.into_iter().next();
    } else if bound_tasks.len() > 1 {
        resolution.diagnostics.push(format!(
            "captured checkout matches several task bindings ({}); no task is assigned",
            bound_tasks.join(", ")
        ));
    }
    let mut suggested: BTreeSet<String> = BTreeSet::new();
    if !captured.branch.is_empty() {
        for entry in bindings {
            if entry.removed || entry.branch != captured.branch {
                continue;
            }
            if bound.iter().any(|candidate| {
                candidate.task_id == entry.task_id && candidate.worktree == entry.worktree
            }) {
                continue;
            }
            if resolution.task_id.as_deref() != Some(entry.task_id.as_str()) {
                suggested.insert(entry.task_id.clone());
            }
        }
    }
    resolution.suggested_task_ids = suggested.into_iter().collect();
    resolution
}

/// Revalidates a captured checkout against what resolves now.
///
/// Returns drift diagnostics; an empty result means the captured
/// destination is still the checkout at that root. Drift never
/// feeds back into task resolution: the binding was decided from
/// the captured destination, and a later switch away and back
/// clears the diagnostic on the next pass.
fn revalidate_captured(captured: &HookCheckoutCapture) -> Vec<String> {
    if captured.worktree_root.is_empty() {
        return vec![
            "captured checkout has no worktree root; it cannot be revalidated".to_string(),
        ];
    }
    let root = Path::new(&captured.worktree_root);
    let current = HookCheckoutCapture::capture_at(root);
    if current.worktree_root.is_empty() {
        return vec![format!(
            "captured worktree {} no longer resolves through Git (moved or removed); the captured link is preserved",
            captured.worktree_root
        )];
    }
    let mut differences: Vec<String> = Vec::new();
    if !path_str_eq(&captured.worktree_root, Path::new(&current.worktree_root)) {
        differences.push(format!(
            "worktree root {} -> {}",
            captured.worktree_root, current.worktree_root
        ));
    }
    if !captured.common_dir.is_empty()
        && !path_str_eq(&captured.common_dir, Path::new(&current.common_dir))
    {
        differences.push(format!(
            "clone changed (common {} -> {})",
            captured.common_dir, current.common_dir
        ));
    }
    if !captured.git_dir.is_empty() && !path_str_eq(&captured.git_dir, Path::new(&current.git_dir))
    {
        differences.push(format!(
            "Git directory {} -> {}",
            captured.git_dir, current.git_dir
        ));
    }
    if captured.detached != current.detached || captured.branch != current.branch {
        let describe = |capture: &HookCheckoutCapture| {
            if capture.detached {
                "a detached HEAD".to_string()
            } else if capture.branch.is_empty() {
                "HEAD".to_string()
            } else {
                format!("branch '{}'", capture.branch)
            }
        };
        differences.push(format!(
            "HEAD changed from {} to {}",
            describe(captured),
            describe(&current)
        ));
    }
    if differences.is_empty() {
        Vec::new()
    } else {
        vec![format!(
            "checkout changed since the event was captured: {}",
            differences.join("; ")
        )]
    }
}

fn current_head_at(root: &Path) -> Option<String> {
    git_text_at(root, &["rev-parse", "--verify", "-q", "HEAD"]).filter(|value| !value.is_empty())
}

/// Whether a merge stands unresolved at `root`: a `MERGE_HEAD`
/// marker or any unmerged index path.
fn merge_in_progress_at(root: &Path) -> bool {
    if let Some(git_dir) = CheckoutIdentity::capture_at(root).and_then(|id| id.git_dir) {
        if git_dir.join("MERGE_HEAD").exists() {
            return true;
        }
    }
    git_text_at(root, &["ls-files", "-u"]).is_some_and(|output| !output.trim().is_empty())
}

/// Whether the merge behind a captured commit still stands
/// unresolved. A captured HEAD that no longer is the current HEAD
/// proves the checkout moved on (for example the resolution was
/// committed), so the merge no longer counts as unresolved.
fn merge_unresolved(
    captured: &HookCheckoutCapture,
    captured_commit: Option<&str>,
    fallback_root: &Path,
) -> bool {
    let root = if !captured.worktree_root.is_empty() && Path::new(&captured.worktree_root).exists()
    {
        PathBuf::from(&captured.worktree_root)
    } else {
        fallback_root.to_path_buf()
    };
    if !merge_in_progress_at(&root) {
        return false;
    }
    match (captured_commit, current_head_at(&root).as_deref()) {
        (Some(captured_head), Some(current_head)) => captured_head == current_head,
        _ => !captured.worktree_root.is_empty(),
    }
}

/// Whether `commit` is a merge commit in the clone at `root`.
fn commit_is_merge(root: &Path, commit: &str) -> bool {
    git_text_at(root, &["rev-list", "--parents", "-n", "1", commit])
        .is_some_and(|line| line.split_whitespace().count() >= 3)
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

fn link_id(
    kind: GitLinkKind,
    commit: Option<&str>,
    capture: &HookCheckoutCapture,
    digest: &str,
    occurrence: Option<&str>,
) -> String {
    // Checkout and rewrite links are per occurrence: a v3 event
    // keys them by its concrete occurrence identity (HDB-106),
    // while a legacy event (no occurrence identity) keeps keying
    // by its digest, which the old content deduplication made
    // occurrence-unique. Commit and merge links stay keyed by
    // commit identity so a Boards-emitted commit and its hook
    // event converge on one link.
    let occurrence_key = occurrence.unwrap_or(digest);
    match (kind, commit) {
        (GitLinkKind::Checkout, _) => sha256_hex(
            format!(
                "checkout\u{0}{occurrence_key}\u{0}{}\u{0}{}",
                capture.worktree_root, capture.branch
            )
            .as_bytes(),
        ),
        (GitLinkKind::Rewrite, _) => sha256_hex(
            format!(
                "rewrite\u{0}{occurrence_key}\u{0}{}\u{0}{}",
                capture.worktree_root, capture.branch
            )
            .as_bytes(),
        ),
        (_, Some(commit)) => sha256_hex(
            format!(
                "{}\u{0}{commit}\u{0}{}",
                kind.as_str(),
                capture.worktree_root
            )
            .as_bytes(),
        ),
        _ => sha256_hex(format!("{}\u{0}{digest}", kind.as_str()).as_bytes()),
    }
}

fn commit_lookup_root(capture: &HookCheckoutCapture, fallback_root: &Path) -> PathBuf {
    if !capture.worktree_root.is_empty() && Path::new(&capture.worktree_root).exists() {
        PathBuf::from(&capture.worktree_root)
    } else {
        fallback_root.to_path_buf()
    }
}

fn build_link_from_event(
    event: &ParsedEvent,
    bindings: &[ManifestBinding],
    fallback_root: &Path,
) -> (Option<GitLink>, Vec<String>) {
    let capture = event.capture.clone().unwrap_or_default();
    let legacy = event.capture.is_none();
    let mut parse_diagnostics: Vec<String> = Vec::new();
    let (kind, commit, file_only, rewrites, rewrite_command) = match event.hook.as_str() {
        "post-checkout" => (
            GitLinkKind::Checkout,
            event
                .checkout_new_head
                .clone()
                .filter(|value| !value.is_empty())
                .or_else(|| event.args.get(1).cloned())
                .or_else(|| event.head.clone()),
            event
                .checkout_file_only
                .unwrap_or_else(|| event.args.get(2).map(String::as_str) == Some("0")),
            Vec::new(),
            None,
        ),
        "post-commit" => {
            let root = commit_lookup_root(&capture, fallback_root);
            let kind = match &event.head {
                Some(commit) if commit_is_merge(&root, commit) => GitLinkKind::Merge,
                _ => GitLinkKind::Commit,
            };
            (kind, event.head.clone(), false, Vec::new(), None)
        }
        "post-merge" => (
            GitLinkKind::Merge,
            event.head.clone(),
            false,
            Vec::new(),
            None,
        ),
        "post-rewrite" => {
            let parsed = parse_post_rewrite_pairs(&event.stdin);
            if parsed.pairs.is_empty() {
                return (None, parsed.diagnostics);
            }
            parse_diagnostics = parsed.diagnostics;
            (
                GitLinkKind::Rewrite,
                event.head.clone(),
                false,
                parsed.pairs,
                event.args.first().cloned(),
            )
        }
        _ => return (None, Vec::new()),
    };
    let mut diagnostics: Vec<String> = Vec::new();
    diagnostics.extend(parse_diagnostics);
    let resolution = if legacy {
        diagnostics.push(
            "legacy hook event without a captured checkout destination; no task is bound from it"
                .to_string(),
        );
        TaskResolution::default()
    } else {
        let resolution = resolve_task_binding(&capture, bindings);
        diagnostics.extend(resolution.diagnostics.iter().cloned());
        resolution
    };
    if !legacy {
        diagnostics.extend(revalidate_captured(&capture));
    }
    let unresolved =
        kind == GitLinkKind::Merge && merge_unresolved(&capture, commit.as_deref(), fallback_root);
    if unresolved {
        diagnostics.push(
            "merge is not integrated: an unresolved merge still stands at the captured checkout"
                .to_string(),
        );
    }
    let pending = legacy
        || unresolved
        || diagnostics.iter().any(|line| {
            line.starts_with("checkout changed since")
                || line.contains("no longer resolves")
                || line.contains("matches several task bindings")
        });
    (
        Some(GitLink {
            id: link_id(
                kind,
                commit.as_deref(),
                &capture,
                &event.digest,
                event.event_id.as_deref(),
            ),
            kind,
            hook: Some(event.hook.clone()),
            commit,
            branch: (!capture.branch.is_empty()).then(|| capture.branch.clone()),
            checkout: capture,
            task_id: resolution.task_id,
            suggested_task_ids: resolution.suggested_task_ids,
            source: GitLinkSource::HookEvent,
            file_only,
            integrated: kind != GitLinkKind::Merge || !unresolved,
            pending,
            diagnostics,
            event_digest: Some(event.digest.clone()),
            event_id: event.event_id.clone(),
            idempotency_key: Some(event.digest.clone()),
            rewrites,
            rewrite_command,
        }),
        Vec::new(),
    )
}

/// Refreshes drift and merge state of a link kept without a fresh
/// event (a Boards-emitted commit whose hook event never landed).
fn refresh_link(link: &mut GitLink, fallback_root: &Path) {
    let mut diagnostics = revalidate_captured(&link.checkout);
    let unresolved = link.kind == GitLinkKind::Merge
        && merge_unresolved(&link.checkout, link.commit.as_deref(), fallback_root);
    if unresolved {
        diagnostics.push(
            "merge is not integrated: an unresolved merge still stands at the captured checkout"
                .to_string(),
        );
    }
    link.integrated = link.kind != GitLinkKind::Merge || !unresolved;
    link.pending = unresolved
        || diagnostics.iter().any(|line| {
            line.starts_with("checkout changed since") || line.contains("no longer resolves")
        });
    link.diagnostics = diagnostics;
}

/// Digest identifying a remote locator without persisting it
/// (HDB-81). The pre-push hook reports the locator exactly as
/// configured; provider events must present the same string to
/// converge on the same attempt.
fn remote_locator_digest(raw_locator: &str) -> String {
    remote_locator_digest_of(raw_locator)
}

/// Whether a locator can be persisted for later explicit queries
/// without storing credentials: no userinfo in a URL authority
/// and no scp-like `user@host` spelling.
fn locator_is_credential_free(locator: &str) -> bool {
    if let Some((_, rest)) = locator.split_once("://") {
        let authority = rest.split('/').next().unwrap_or_default();
        return !authority.contains('@');
    }
    !(locator.contains('@') && locator.contains(':'))
}

/// Remote name, safely persistable locator and locator digest
/// derived from the pre-push hook arguments (HDB-81).
struct RemoteParts {
    name: Option<String>,
    stored_locator: Option<String>,
    digest: String,
}

fn remote_parts(args: &[String]) -> RemoteParts {
    let raw_name = args.first().map(String::as_str);
    let raw_url = args.get(1).map(String::as_str);
    let stored_locator = raw_url
        .filter(|value| locator_is_credential_free(value))
        .or_else(|| {
            raw_name.filter(|value| {
                locator_argument_looks_like_value(value) && locator_is_credential_free(value)
            })
        })
        .map(str::to_string);
    RemoteParts {
        name: remote_name_of(args),
        stored_locator,
        digest: remote_locator_digest_of(remote_locator_material(args)),
    }
}

/// Builds the requested attempt for one captured pre-push event
/// (HDB-81), plus global diagnostics when no ref could be parsed.
fn build_requested_push_from_event(
    event: &ParsedEvent,
    bindings: &[ManifestBinding],
) -> (Option<PushPublication>, Vec<String>) {
    let parsed = parse_pre_push_refs(&event.stdin);
    if parsed.refs.is_empty() {
        return (None, parsed.diagnostics);
    }
    // A ref whose local commit already equals the previous remote
    // commit moves nothing: it is not a publication (HDB-106,
    // the consumer twin of the empty pre-push the shell script
    // no longer records). Deletions and creations keep differing
    // commits and survive the filter.
    let mut diagnostics: Vec<String> = parsed.diagnostics;
    let mut moving_refs: Vec<PushRefRequest> = Vec::new();
    for request in parsed.refs {
        if !request.local_commit.is_empty()
            && request.local_commit == request.previous_remote_commit
        {
            diagnostics.push(format!(
                "skipping pre-push ref {}: local commit equals the previous remote commit; nothing moves",
                request.remote_ref
            ));
        } else {
            moving_refs.push(request);
        }
    }
    if moving_refs.is_empty() {
        return (None, diagnostics);
    }
    let capture = event.capture.clone().unwrap_or_default();
    let legacy = event.capture.is_none();
    let resolution = if legacy {
        diagnostics.push(
            "legacy hook event without a captured checkout destination; no task is bound from it"
                .to_string(),
        );
        TaskResolution::default()
    } else {
        let resolution = resolve_task_binding(&capture, &bindings);
        diagnostics.extend(resolution.diagnostics.iter().cloned());
        diagnostics.extend(revalidate_captured(&capture));
        resolution
    };
    // A minimized v4 line identifies the remote by alias and
    // locator digest only (HDB-107); legacy lines keep deriving
    // both from their full arguments, still withholding any
    // credential-bearing locator from storage (HDB-81).
    let parts = match &event.remote_locator_digest {
        Some(digest) if !digest.is_empty() => RemoteParts {
            name: event.remote_name.clone().filter(|value| !value.is_empty()),
            stored_locator: None,
            digest: digest.clone(),
        },
        _ => remote_parts(&event.args),
    };
    let mut attempt = requested_push_publication(
        parts.name,
        parts.stored_locator,
        parts.digest,
        (!capture.branch.is_empty()).then(|| capture.branch.clone()),
        (!capture.worktree_root.is_empty()).then(|| capture.worktree_root.clone()),
        (!capture.common_dir.is_empty()).then(|| capture.common_dir.clone()),
        Some(event.digest.clone()),
        moving_refs,
    );
    // Bind the attempt to its concrete occurrence (HDB-106): the
    // identity derives from the semantic attempt identity plus
    // the EventId, so publishing, deleting remotely and
    // republishing the same commit yields a second attempt,
    // while reprocessing this occurrence derives the same
    // identity again and converges. Legacy events keep the
    // semantic identity, as provider-created attempts do.
    attempt.idempotency_key = Some(event.digest.clone());
    if let Some(event_id) = &event.event_id {
        attempt.event_id = Some(event_id.clone());
        let semantic_id = attempt.id.clone();
        attempt.id =
            sha256_hex(format!("push-occurrence\u{0}{semantic_id}\u{0}{event_id}").as_bytes());
    }
    attempt.task_id = resolution.task_id;
    attempt.suggested_task_ids = resolution.suggested_task_ids;
    attempt.diagnostics = diagnostics;
    (Some(attempt), Vec::new())
}

/// Merges one freshly requested attempt into the registry,
/// preserving every already-proven ref state (HDB-81).
/// Returns whether a new attempt was created.
fn merge_requested_push(
    by_id: &mut BTreeMap<String, PushPublication>,
    incoming: PushPublication,
) -> bool {
    if by_id.contains_key(&incoming.id) {
        enrich_push(by_id.get_mut(&incoming.id).expect("present"), incoming);
        return false;
    }
    // Converge on a provider-created attempt whose refs are a
    // subset of this intention (the webhook arrived first). The
    // candidate must not already be bound to a concrete
    // occurrence (HDB-106): an attempt created by an earlier
    // genuine publication of the same refs is a distinct attempt,
    // never a convergence target for a later occurrence.
    let reusable_id = by_id
        .values()
        .find(|candidate| {
            candidate.event_id.is_none()
                && candidate.remote_locator_digest == incoming.remote_locator_digest
                && !candidate.refs.is_empty()
                && candidate.refs.iter().all(|record| {
                    incoming.refs.iter().any(|inc| {
                        inc.remote_ref == record.remote_ref
                            && inc.expected_commit == record.expected_commit
                    })
                })
        })
        .map(|candidate| candidate.id.clone());
    if let Some(existing) = reusable_id.and_then(|id| by_id.get_mut(&id)) {
        enrich_push(existing, incoming);
        return false;
    }
    by_id.insert(incoming.id.clone(), incoming);
    true
}

fn enrich_push(existing: &mut PushPublication, incoming: PushPublication) {
    if existing.remote_name.is_none() {
        existing.remote_name = incoming.remote_name;
    }
    if existing.remote_locator.is_none() {
        existing.remote_locator = incoming.remote_locator;
    }
    if existing.checkout_branch.is_none() {
        existing.checkout_branch = incoming.checkout_branch;
    }
    if existing.worktree_root.is_none() {
        existing.worktree_root = incoming.worktree_root;
    }
    if existing.common_dir.is_none() {
        existing.common_dir = incoming.common_dir;
    }
    if existing.task_id.is_none() {
        existing.task_id = incoming.task_id;
    }
    if existing.suggested_task_ids.is_empty() {
        existing.suggested_task_ids = incoming.suggested_task_ids;
    }
    if existing.event_digest.is_none() {
        existing.event_digest = incoming.event_digest;
    }
    if existing.event_id.is_none() {
        existing.event_id = incoming.event_id;
    }
    if existing.idempotency_key.is_none() {
        existing.idempotency_key = incoming.idempotency_key;
    }
    for diagnostic in incoming.diagnostics {
        if !existing.diagnostics.contains(&diagnostic) {
            existing.diagnostics.push(diagnostic);
        }
    }
    for record in incoming.refs {
        let existing_record = existing.refs.iter_mut().find(|candidate| {
            candidate.remote_ref == record.remote_ref
                && candidate.expected_commit == record.expected_commit
        });
        match existing_record {
            Some(candidate) => {
                // A provider-created record carries an unknown
                // previous commit; the intention knows it.
                if candidate.previous_remote_commit.is_empty() {
                    candidate.previous_remote_commit = record.previous_remote_commit;
                }
            }
            None => existing.refs.push(record),
        }
    }
    existing.refs.sort_by(|left, right| {
        left.remote_ref
            .cmp(&right.remote_ref)
            .then_with(|| left.expected_commit.cmp(&right.expected_commit))
    });
}

/// Parents of one commit in the clone at `root`, when resolvable.
fn commit_parents(root: &Path, commit: &str) -> Vec<String> {
    git_text_at(root, &["rev-list", "--parents", "-n", "1", commit])
        .map(|line| {
            line.split_whitespace()
                .skip(1)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Advances confirmed refs whose commit a recorded integrated
/// merge (HDB-80) contains to `integrated` (HDB-81). A push
/// alone never reaches this state.
fn apply_merge_evidence(pushes: &mut [PushPublication], links: &[GitLink], fallback_root: &Path) {
    for push in pushes.iter_mut() {
        let root = match &push.worktree_root {
            Some(root) if Path::new(root).exists() => PathBuf::from(root),
            _ => fallback_root.to_path_buf(),
        };
        for record in push.refs.iter_mut() {
            if record.state != PushRefState::Confirmed {
                continue;
            }
            let integrated = links.iter().any(|link| {
                link.kind == GitLinkKind::Merge
                    && link.integrated
                    && link.commit.as_deref().is_some_and(|merge_commit| {
                        merge_commit == record.expected_commit
                            || commit_parents(&root, merge_commit)
                                .iter()
                                .any(|parent| parent == &record.expected_commit)
                    })
            });
            if integrated {
                transition_push_ref(record, &PushEvidence::MergeObserved { integrated: true });
            }
        }
    }
}

/// Every captured rewrite pair of a link set (HDB-82),
/// deduplicated and in origin/destination order.
#[must_use]
pub fn rewrite_pairs_from_links(links: &[GitLink]) -> Vec<RewritePair> {
    let mut pairs: Vec<RewritePair> = Vec::new();
    for link in links {
        for pair in &link.rewrites {
            if !pairs.contains(pair) {
                pairs.push(pair.clone());
            }
        }
    }
    pairs.sort_by(|left, right| {
        left.old_commit
            .cmp(&right.old_commit)
            .then_with(|| left.new_commit.cmp(&right.new_commit))
    });
    pairs
}

fn git_exit_ok(directory: &Path, args: &[&str]) -> bool {
    Command::new("git")
        .args(args)
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .is_ok_and(|output| output.status.success())
}

/// Whether `commit` still resolves to a commit object in the
/// clone at `root` (read-only).
fn commit_resolves(root: &Path, commit: &str) -> bool {
    let object = format!("{commit}^{{commit}}");
    git_text_at(root, &["rev-parse", "--verify", "-q", &object])
        .is_some_and(|value| !value.is_empty())
}

/// Whether `ancestor` is reachable from `descendant` (equal
/// counts) in the clone at `root` (read-only).
fn commit_is_ancestor(root: &Path, ancestor: &str, descendant: &str) -> bool {
    git_exit_ok(root, &["merge-base", "--is-ancestor", ancestor, descendant])
}

fn push_diagnostic(link: &mut GitLink, diagnostic: String) {
    if !link.diagnostics.contains(&diagnostic) {
        link.diagnostics.push(diagnostic);
    }
}

/// Post-pass traceability over one link (HDB-82).
///
/// A commit a captured rewrite chain supersedes gains a
/// diagnostic naming its terminal commit (the reference itself is
/// preserved verbatim). A registered commit that neither resolves
/// nor stays reachable from HEAD at its captured checkout — and
/// that no captured rewrite explains — is divergence: flagged
/// pending with a diagnostic, preserved untouched, and never
/// mapped to any other commit. Checkout links carry only a
/// contextual HEAD, so branch drift already covers them.
fn apply_rewrite_trace(link: &mut GitLink, pairs: &[RewritePair], fallback_root: &Path) {
    if link.kind == GitLinkKind::Checkout {
        return;
    }
    let Some(commit) = link.commit.clone() else {
        return;
    };
    if let Some(terminal) = rewrite_terminal(&commit, pairs).filter(|terminal| terminal != &commit)
    {
        push_diagnostic(
            link,
            format!(
                "commit {commit} superseded by captured rewrite to {terminal}; evidence bound to this revision needs revalidation"
            ),
        );
        return;
    }
    let resolve_root = commit_lookup_root(&link.checkout, fallback_root);
    if !commit_resolves(&resolve_root, &commit) {
        push_diagnostic(
            link,
            format!(
                "registered commit {commit} no longer resolves in this clone and no captured rewrite explains it; the reference is preserved and no equivalence is invented"
            ),
        );
        link.pending = true;
        return;
    }
    let captured_root = (!link.checkout.worktree_root.is_empty()
        && Path::new(&link.checkout.worktree_root).exists())
    .then(|| PathBuf::from(&link.checkout.worktree_root));
    if let Some(captured_root) = captured_root {
        if let Some(head) = current_head_at(&captured_root) {
            if head != commit && !commit_is_ancestor(&captured_root, &commit, &head) {
                push_diagnostic(
                    link,
                    format!(
                        "registered commit {commit} is not reachable from current HEAD {head} at the captured checkout and no captured rewrite explains it; the reference is preserved and no equivalence is invented"
                    ),
                );
                link.pending = true;
            }
        }
    }
}

/// Reconciles the local hook events of a checkout into the Git
/// registry (HDB-80).
///
/// Reads only: the hook event and failure logs in the clone-common
/// Git directory, task-worktree manifests, captured checkout
/// identities and read-only Git state (`rev-parse`, `ls-files`,
/// `rev-list`, `symbolic-ref`). It runs no hook and no
/// state-changing Git command, uses no network, and therefore
/// cannot recurse into the hook chain or block Git. Malformed
/// lines, hook recording failures and drift are returned as
/// recoverable diagnostics instead of failing the pass; a corrupt
/// registry file is a typed error and is preserved untouched.
pub fn reconcile_git_events(start: &Path) -> Result<GitReconcileReport, GitEventsError> {
    let identity =
        CheckoutIdentity::capture_at(start).ok_or_else(|| GitEventsError::NotGitRepository {
            path: start.display().to_string(),
        })?;
    let common_dir = identity.common_dir.clone().ok_or_else(|| {
        GitEventsError::Message(
            "cannot resolve the clone-common Git directory for this checkout".to_string(),
        )
    })?;
    let start_root = identity
        .worktree_root
        .clone()
        .unwrap_or_else(|| start.to_path_buf());
    let state_dir = common_dir.join(HOOKS_STATE_DIR);
    let registry_path = git_registry_path(&common_dir);
    let existing = load_registry_file(&registry_path)?;
    let mut by_id: BTreeMap<String, GitLink> = existing
        .into_iter()
        .map(|link| (link.id.clone(), link))
        .collect();
    let push_registry_path = git_push_registry_path(&common_dir);
    let mut pushes_by_id: BTreeMap<String, PushPublication> =
        load_push_registry_file(&push_registry_path)?
            .into_iter()
            .map(|push| (push.id.clone(), push))
            .collect();
    let (bindings, mut diagnostics) = load_bindings(&common_dir);

    let failures_path = state_dir.join(HOOK_FAILURES_FILE);
    if let Ok(content) = fs::read_to_string(&failures_path) {
        for line in content.lines().filter(|line| !line.trim().is_empty()) {
            diagnostics.push(format!("hook recording failure: {line}"));
        }
    }

    let events_path = state_dir.join(HOOK_EVENTS_FILE);
    let events_content = fs::read_to_string(&events_path).unwrap_or_default();
    let mut events_seen = 0usize;
    let mut links_added = 0usize;
    let mut pushes_added = 0usize;
    let mut touched: BTreeSet<String> = BTreeSet::new();
    // Occurrence identities already applied in this pass
    // (HDB-106): a duplicated log line (a retried append) is
    // reprocessing of the same occurrence and must produce no
    // second effect. Legacy lines carry no occurrence identity
    // and keep converging by their semantic identities below.
    let mut seen_event_ids: BTreeSet<String> = BTreeSet::new();
    for line in events_content
        .lines()
        .filter(|line| !line.trim().is_empty())
    {
        let event = match parse_event_line(line) {
            Ok(event) => event,
            Err(reason) => {
                diagnostics.push(format!(
                    "malformed hook event line skipped ({reason}): {line}"
                ));
                continue;
            }
        };
        if let Some(event_id) = &event.event_id {
            if !seen_event_ids.insert(event_id.clone()) {
                continue;
            }
        }
        if event.hook == "pre-push" {
            // Intention only (HDB-81): never a publication. The
            // attempt converges by identity; proven states are
            // preserved across repeated events.
            let (incoming, parse_diagnostics) = build_requested_push_from_event(&event, &bindings);
            diagnostics.extend(parse_diagnostics);
            if let Some(incoming) = incoming {
                if merge_requested_push(&mut pushes_by_id, incoming) {
                    pushes_added += 1;
                }
            }
            continue;
        }
        let (link_option, parse_diagnostics) =
            build_link_from_event(&event, &bindings, &start_root);
        let Some(mut link) = link_option else {
            diagnostics.extend(parse_diagnostics);
            continue;
        };
        events_seen += 1;
        // Converge on a Boards record for the same commit even if
        // the shell-captured root and the Rust-captured root differ
        // in spelling (for example through a symlinked prefix).
        if !by_id.contains_key(&link.id) {
            if let Some(convergent_id) = by_id
                .values()
                .find(|candidate| {
                    candidate.kind == link.kind
                        && candidate.commit.is_some()
                        && candidate.commit == link.commit
                        && candidate.source != GitLinkSource::HookEvent
                })
                .map(|candidate| candidate.id.clone())
            {
                if let Some(previous) = by_id.remove(&convergent_id) {
                    link.id = convergent_id;
                    link.source = GitLinkSource::HookEvent.upgraded_with(previous.source);
                    if link.task_id.is_none() {
                        link.task_id = previous.task_id.clone();
                    }
                }
            }
        }
        if let Some(previous) = by_id.get(&link.id) {
            link.source = GitLinkSource::HookEvent.upgraded_with(previous.source);
            // A Boards-emitted commit may carry a task hint from
            // its subject that event consumption cannot re-derive;
            // preserve it when convergent resolution binds nothing.
            if link.task_id.is_none() && previous.source != GitLinkSource::HookEvent {
                link.task_id = previous.task_id.clone();
            }
            if link.hook.is_none() {
                link.hook = previous.hook.clone();
            }
            if link.event_id.is_none() {
                link.event_id = previous.event_id.clone();
            }
            if link.idempotency_key.is_none() {
                link.idempotency_key = previous.idempotency_key.clone();
            }
        } else {
            links_added += 1;
        }
        touched.insert(link.id.clone());
        by_id.insert(link.id.clone(), link);
    }
    // Boards-emitted links whose hook event never landed (bypass,
    // hosted-adjacent paths) survive on their captured context.
    for link in by_id
        .values_mut()
        .filter(|link| !touched.contains(&link.id))
    {
        refresh_link(link, &start_root);
    }
    if merge_in_progress_at(&start_root) {
        diagnostics.push(format!(
            "merge in progress at {}; it is not integrated while it remains unresolved",
            start_root.display()
        ));
    }
    let mut links: Vec<GitLink> = by_id.into_values().collect();
    let rewrites = rewrite_pairs_from_links(&links);
    for link in links.iter_mut() {
        apply_rewrite_trace(link, &rewrites, &start_root);
    }
    let mut pushes: Vec<PushPublication> = pushes_by_id.into_values().collect();
    apply_merge_evidence(&mut pushes, &links, &start_root);
    save_registry_file(&registry_path, &links)?;
    save_push_registry_file(&push_registry_path, &pushes)?;
    Ok(GitReconcileReport {
        registry_path: registry_path.display().to_string(),
        links,
        diagnostics,
        events_seen,
        links_added,
        pushes,
        pushes_added,
        rewrites,
    })
}

/// Extracts a task identifier hint such as `TASK-1` from a Boards
/// commit subject ("Create task TASK-1").
fn task_hint_from_subject(message: &str) -> Option<String> {
    for token in message.lines().next().unwrap_or(message).split_whitespace() {
        let cleaned = token.trim_matches(|ch: char| matches!(ch, '"' | '\'' | ':' | ',' | ';'));
        let Some((prefix, suffix)) = cleaned.split_once('-') else {
            continue;
        };
        if !prefix.is_empty()
            && prefix.chars().all(|ch| ch.is_ascii_alphabetic())
            && !suffix.is_empty()
            && suffix.chars().all(|ch| ch.is_ascii_digit())
        {
            return Some(format!("{}-{suffix}", prefix.to_ascii_uppercase()));
        }
    }
    None
}

/// Registers one commit emitted by Boards itself (HDB-80).
///
/// Keyed by the same commit identity the `post-commit` hook event
/// reconciles to, so the Boards record and the hook event converge
/// on a single link. Returns whether a new link was created. The
/// captured checkout is resolved now, at emission time; the task
/// binds through an exact manifest match, falling back to the task
/// hint in the commit subject only when no manifest binds. This
/// function writes only the local registry file; it runs no Git
/// command that could fire a hook.
pub fn record_boards_commit(
    repo_root: &Path,
    commit: &str,
    board_message: Option<&str>,
) -> Result<bool, GitEventsError> {
    let identity = CheckoutIdentity::capture_at(repo_root).ok_or_else(|| {
        GitEventsError::NotGitRepository {
            path: repo_root.display().to_string(),
        }
    })?;
    let common_dir = identity.common_dir.clone().ok_or_else(|| {
        GitEventsError::Message(
            "cannot resolve the clone-common Git directory for this checkout".to_string(),
        )
    })?;
    let capture = HookCheckoutCapture::capture_at(repo_root);
    let (bindings, _) = load_bindings(&common_dir);
    let resolution = resolve_task_binding(&capture, &bindings);
    let kind = if commit_is_merge(repo_root, commit) {
        GitLinkKind::Merge
    } else {
        GitLinkKind::Commit
    };
    let task_id = resolution
        .task_id
        .clone()
        .or_else(|| board_message.and_then(task_hint_from_subject));
    let id = link_id(kind, Some(commit), &capture, "", None);
    let registry_path = git_registry_path(&common_dir);
    let mut by_id: BTreeMap<String, GitLink> = load_registry_file(&registry_path)?
        .into_iter()
        .map(|link| (link.id.clone(), link))
        .collect();
    if let Some(existing) = by_id.get_mut(&id) {
        existing.source = existing.source.upgraded_with(GitLinkSource::BoardsCommit);
        if existing.task_id.is_none() {
            existing.task_id = task_id;
        }
        let links: Vec<GitLink> = by_id.into_values().collect();
        save_registry_file(&registry_path, &links)?;
        return Ok(false);
    }
    // Converge on a hook-event link for the same commit even if
    // the captured root spellings differ (symlinked prefixes).
    let convergent_id = by_id
        .values()
        .find(|candidate| {
            candidate.kind == kind
                && candidate.commit.as_deref() == Some(commit)
                && candidate.source == GitLinkSource::HookEvent
        })
        .map(|candidate| candidate.id.clone());
    if let Some(convergent_id) = convergent_id {
        if let Some(existing) = by_id.get_mut(&convergent_id) {
            let _ = id;
            existing.source = existing.source.upgraded_with(GitLinkSource::BoardsCommit);
            if existing.task_id.is_none() {
                existing.task_id = task_id;
            }
            let links: Vec<GitLink> = by_id.into_values().collect();
            save_registry_file(&registry_path, &links)?;
            return Ok(false);
        }
    }
    let unresolved =
        kind == GitLinkKind::Merge && merge_unresolved(&capture, Some(commit), repo_root);
    let mut diagnostics = resolution.diagnostics.clone();
    if unresolved {
        diagnostics.push(
            "merge is not integrated: an unresolved merge still stands at the captured checkout"
                .to_string(),
        );
    }
    let link = GitLink {
        id: id.clone(),
        kind,
        hook: None,
        commit: Some(commit.to_string()),
        branch: (!capture.branch.is_empty()).then(|| capture.branch.clone()),
        checkout: capture,
        task_id,
        suggested_task_ids: resolution.suggested_task_ids,
        source: GitLinkSource::BoardsCommit,
        file_only: false,
        integrated: kind != GitLinkKind::Merge || !unresolved,
        pending: unresolved,
        diagnostics,
        event_digest: None,
        event_id: None,
        idempotency_key: None,
        rewrites: Vec::new(),
        rewrite_command: None,
    };
    by_id.insert(id, link);
    let links: Vec<GitLink> = by_id.into_values().collect();
    save_registry_file(&registry_path, &links)?;
    Ok(true)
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

/// Runs one bounded `git ls-remote` query (HDB-81).
///
/// Returns the commit observed on the exact ref, `Ok(None)` when
/// the ref is absent, or `Err(detail)` when no definitive answer
/// arrived (nonzero exit, spawn failure or timeout).
fn ls_remote_ref(
    directory: &Path,
    locator: &str,
    remote_ref: &str,
    timeout: std::time::Duration,
) -> Result<Option<String>, String> {
    let mut child = Command::new("git")
        .args(["ls-remote", "--", locator, remote_ref])
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot run git ls-remote: {error}"))?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let exited = child
            .try_wait()
            .map_err(|error| format!("cannot wait for git ls-remote: {error}"))?;
        if exited.is_some() {
            break;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "git ls-remote timed out after {}s; publication stays unknown",
                timeout.as_secs()
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let output = child
        .wait_with_output()
        .map_err(|error| format!("cannot collect git ls-remote output: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("git ls-remote failed");
        let trimmed: String = detail.chars().take(200).collect();
        return Err(format!("git ls-remote failed: {trimmed}"));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    for line in stdout.lines() {
        let mut fields = line.split_whitespace();
        if let (Some(commit), Some(name)) = (fields.next(), fields.next()) {
            if name == remote_ref {
                return Ok(Some(commit.to_string()));
            }
        }
    }
    Ok(None)
}

fn resolve_push_locator(root: &Path, push: &PushPublication) -> Option<String> {
    if let Some(name) = &push.remote_name {
        if let Some(url) = git_text_at(root, &["remote", "get-url", "--", name]) {
            if !url.is_empty() {
                return Some(url);
            }
        }
    }
    push.remote_locator.clone()
}

/// Verifies recorded push intentions against their remotes (HDB-81).
///
/// For every ref not already confirmed or integrated, runs one
/// explicit bounded `git ls-remote` query for its remote ref:
/// observed at the expected commit confirms, still at the
/// previous commit proves the ref was not published, and a
/// query without a definitive answer (disconnect, timeout)
/// leaves the ref `unknown` — a timeout is never a success.
/// Afterwards the recorded integrated merges join confirmed
/// refs to `integrated`. This is the explicit query path that
/// needs no webhook. Only the local push registry is written;
/// repeating the pass converges on the same records.
pub fn verify_git_pushes(start: &Path) -> Result<GitPushVerifyReport, GitEventsError> {
    let identity =
        CheckoutIdentity::capture_at(start).ok_or_else(|| GitEventsError::NotGitRepository {
            path: start.display().to_string(),
        })?;
    let common_dir = identity.common_dir.clone().ok_or_else(|| {
        GitEventsError::Message(
            "cannot resolve the clone-common Git directory for this checkout".to_string(),
        )
    })?;
    let start_root = identity
        .worktree_root
        .clone()
        .unwrap_or_else(|| start.to_path_buf());
    let registry_path = git_push_registry_path(&common_dir);
    let mut pushes = load_push_registry_file(&registry_path)?;
    let links = load_registry_file(&git_registry_path(&common_dir))?;
    let timeout = std::time::Duration::from_secs(GIT_PUSH_QUERY_TIMEOUT_SECS);
    let before: Vec<Vec<PushRefState>> = pushes
        .iter()
        .map(|push| push.refs.iter().map(|record| record.state).collect())
        .collect();
    let mut diagnostics = Vec::new();
    let mut queries_run = 0usize;
    for push in pushes.iter_mut() {
        let needs_query = push.refs.iter().any(|record| {
            !matches!(
                record.state,
                PushRefState::Confirmed | PushRefState::Integrated
            )
        });
        let locator = if needs_query {
            resolve_push_locator(&start_root, push)
        } else {
            None
        };
        if needs_query && locator.is_none() {
            diagnostics.push(format!(
                "push {}: cannot resolve the remote locator for an explicit query; its refs stay unknown",
                push.id.get(..8).unwrap_or(&push.id)
            ));
        }
        for record in push.refs.iter_mut() {
            if matches!(
                record.state,
                PushRefState::Confirmed | PushRefState::Integrated
            ) {
                continue;
            }
            match &locator {
                Some(locator) => {
                    queries_run += 1;
                    let evidence =
                        match ls_remote_ref(&start_root, locator, &record.remote_ref, timeout) {
                            Ok(observed) => PushEvidence::RemoteReferenceObserved {
                                observed_commit: observed,
                            },
                            Err(detail) => PushEvidence::TransportFailure { detail },
                        };
                    transition_push_ref(record, &evidence);
                }
                None => {
                    transition_push_ref(
                        record,
                        &PushEvidence::TransportFailure {
                            detail: "cannot resolve the remote locator for an explicit query"
                                .to_string(),
                        },
                    );
                }
            }
        }
    }
    apply_merge_evidence(&mut pushes, &links, &start_root);
    let transitions = pushes
        .iter()
        .zip(before.iter())
        .map(|(push, states)| {
            push.refs
                .iter()
                .zip(states.iter())
                .filter(|(record, previous)| record.state != **previous)
                .count()
        })
        .sum();
    save_push_registry_file(&registry_path, &pushes)?;
    Ok(GitPushVerifyReport {
        registry_path: registry_path.display().to_string(),
        pushes,
        diagnostics,
        queries_run,
        transitions,
    })
}

/// Records one provider push notification (HDB-81).
///
/// Converges on the attempt recorded from the pre-push
/// intention when the locator digest, remote ref and reported
/// commit match; a repeated event identity is then a no-op.
/// With no matching attempt, an authenticated event creates a
/// single-ref attempt (its previous remote commit stays
/// unknown) that a later pre-push reconciliation merges into;
/// an unauthenticated event creates nothing. Returns whether
/// a new attempt was created.
pub fn record_provider_push_event(
    start: &Path,
    event: &ProviderPushEvent,
) -> Result<bool, GitEventsError> {
    let identity =
        CheckoutIdentity::capture_at(start).ok_or_else(|| GitEventsError::NotGitRepository {
            path: start.display().to_string(),
        })?;
    let common_dir = identity.common_dir.clone().ok_or_else(|| {
        GitEventsError::Message(
            "cannot resolve the clone-common Git directory for this checkout".to_string(),
        )
    })?;
    let registry_path = git_push_registry_path(&common_dir);
    let mut pushes = load_push_registry_file(&registry_path)?;
    let digest = remote_locator_digest(&event.remote_locator);
    let evidence = PushEvidence::ProviderPushEvent {
        event_id: event.event_id.clone(),
        commit: event.commit.clone(),
        authenticated: event.authenticated,
    };
    // With several distinguishable attempts for the same ref and
    // commit (HDB-106), a repeated delivery revisits the attempt
    // that already carries its event identity; a fresh delivery
    // prefers the attempt still awaiting confirmation, and only
    // then falls back to the first matching attempt.
    let record_matches = |push: &PushPublication| {
        push.remote_locator_digest == digest
            && push.refs.iter().any(|record| {
                record.remote_ref == event.remote_ref && record.expected_commit == event.commit
            })
    };
    let matching_index = pushes
        .iter()
        .position(|push| {
            record_matches(push)
                && push.refs.iter().any(|record| {
                    record.remote_ref == event.remote_ref
                        && record.expected_commit == event.commit
                        && record
                            .provider_event_ids
                            .iter()
                            .any(|id| id == &event.event_id)
                })
        })
        .or_else(|| {
            pushes.iter().position(|push| {
                record_matches(push)
                    && push.refs.iter().any(|record| {
                        record.remote_ref == event.remote_ref
                            && record.expected_commit == event.commit
                            && !matches!(
                                record.state,
                                PushRefState::Confirmed | PushRefState::Integrated
                            )
                    })
            })
        })
        .or_else(|| pushes.iter().position(|push| record_matches(push)));
    let matching = matching_index.map(|index| &mut pushes[index]);
    if let Some(push) = matching {
        if let Some(record) = push.refs.iter_mut().find(|record| {
            record.remote_ref == event.remote_ref && record.expected_commit == event.commit
        }) {
            transition_push_ref(record, &evidence);
        }
        save_push_registry_file(&registry_path, &pushes)?;
        return Ok(false);
    }
    if !event.authenticated {
        return Ok(false);
    }
    let stored_locator =
        locator_is_credential_free(&event.remote_locator).then(|| event.remote_locator.clone());
    let mut attempt = requested_push_publication(
        None,
        stored_locator,
        digest,
        None,
        None,
        None,
        None,
        vec![PushRefRequest {
            local_ref: event.remote_ref.clone(),
            local_commit: event.commit.clone(),
            remote_ref: event.remote_ref.clone(),
            previous_remote_commit: String::new(),
        }],
    );
    attempt.diagnostics.push(
        "created from an authenticated provider event without a local pre-push intention; the local ref and previous remote commit are unknown"
            .to_string(),
    );
    if let Some(record) = attempt.refs.first_mut() {
        transition_push_ref(record, &evidence);
    }
    pushes.push(attempt);
    save_push_registry_file(&registry_path, &pushes)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(task: &str, root: &str, branch: &str) -> ManifestBinding {
        ManifestBinding {
            task_id: task.to_string(),
            worktree: PathBuf::from(root),
            source_common_dir: PathBuf::from("/clone/.git"),
            branch: branch.to_string(),
            removed: false,
        }
    }

    fn capture(branch: &str, root: &str) -> HookCheckoutCapture {
        HookCheckoutCapture {
            branch: branch.to_string(),
            worktree_root: root.to_string(),
            git_dir: format!("{root}/.git"),
            common_dir: "/clone/.git".to_string(),
            detached: false,
        }
    }

    #[test]
    fn parses_v2_event_with_captured_checkout() {
        let line = "v2\tpost-checkout\tabc123\targs=aaa bbb 1\thead=bbb\tstdin=\tbranch=feature/task-1\troot=/wt\tgitdir=/clone/.git/worktrees/wt\tcommon=/clone/.git\tdetached=0";
        let event = parse_event_line(line).expect("parse v2");
        assert_eq!(event.hook, "post-checkout");
        assert_eq!(event.head.as_deref(), Some("bbb"));
        assert_eq!(event.args, vec!["aaa", "bbb", "1"]);
        let capture = event.capture.expect("capture");
        assert_eq!(capture.branch, "feature/task-1");
        assert_eq!(capture.worktree_root, "/wt");
        assert!(!capture.detached);
    }

    #[test]
    fn parses_legacy_v1_event_without_capture() {
        let line = "v1\tpost-commit\tdeadbeef\targs=\thead=0123abc\tstdin=";
        let event = parse_event_line(line).expect("parse v1");
        assert!(event.capture.is_none());
        assert_eq!(event.head.as_deref(), Some("0123abc"));
    }

    #[test]
    fn parses_v3_event_with_occurrence_identity() {
        let line = "v3\tpre-push\tevt-42\tkey-9\targs=origin url\thead=abc\tstdin=refs/heads/main abc refs/heads/main 000;\tbranch=main\troot=/wt\tgitdir=/clone/.git\tcommon=/clone/.git\tdetached=0";
        let event = parse_event_line(line).expect("parse v3");
        assert_eq!(event.hook, "pre-push");
        assert_eq!(event.event_id.as_deref(), Some("evt-42"));
        assert_eq!(event.digest, "key-9", "semantic key stays the digest");
        assert_eq!(event.capture.expect("capture").branch, "main");
        assert!(parse_event_line("v3\tpre-push\t\tkey\targs=").is_err());
    }

    /// Versioned fixtures for the same post-checkout occurrence
    /// (HDB-107): the v2 line carries full arguments, the v4 line
    /// carries only the fields the reader needs.
    const V2_CHECKOUT_FIXTURE: &str = "v2\tpost-checkout\tabc123\targs=prev000 new111 1\thead=new111\tstdin=\tbranch=feature/task-1\troot=/wt-task\tgitdir=/clone/.git/worktrees/wt\tcommon=/clone/.git\tdetached=0";
    const V4_CHECKOUT_FIXTURE: &str = "v4\tpost-checkout\tevt-42\tabc123\thead=new111\tnewHead=new111\tfileOnly=0\tbranch=feature/task-1\troot=/wt-task\tgitdir=/clone/.git/worktrees/wt\tcommon=/clone/.git\tdetached=0";

    #[test]
    fn v2_and_v4_fixtures_resolve_the_same_destination() {
        let bindings = vec![binding("TASK-1", "/wt-task", "feature/task-1")];
        let fallback = Path::new("/wt-task");
        let v2 = parse_event_line(V2_CHECKOUT_FIXTURE).expect("parse v2 fixture");
        let v4 = parse_event_line(V4_CHECKOUT_FIXTURE).expect("parse v4 fixture");
        let (link_v2, _) = build_link_from_event(&v2, &bindings, fallback);
        let (link_v4, _) = build_link_from_event(&v4, &bindings, fallback);
        let link_v2 = link_v2.expect("v2 link");
        let link_v4 = link_v4.expect("v4 link");
        assert_eq!(link_v2.task_id.as_deref(), Some("TASK-1"));
        assert_eq!(link_v4.task_id, link_v2.task_id, "same bound task");
        assert_eq!(link_v4.commit, link_v2.commit, "same commit");
        assert_eq!(link_v4.file_only, link_v2.file_only, "same file-only flag");
        assert_eq!(
            link_v4.checkout.worktree_root, link_v2.checkout.worktree_root,
            "same captured worktree"
        );
        assert_eq!(
            link_v4.checkout.common_dir, link_v2.checkout.common_dir,
            "same captured clone"
        );
        assert_eq!(link_v4.checkout.branch, link_v2.checkout.branch);
    }

    #[test]
    fn v4_pre_push_fixture_builds_attempt_without_persisted_locator() {
        let url = "https://user:s3cr3tpass@host.invalid/private/repo.git";
        let digest = remote_locator_digest(url);
        let line = format!(
            "v4\tpre-push\tevt-7\tkey-7\thead=abc\tremoteName=origin\tlocatorDigest={digest}\trefs=refs/heads/main abc refs/heads/main 000;\tbranch=main\troot=/wt\tgitdir=/clone/.git\tcommon=/clone/.git\tdetached=0"
        );
        let event = parse_event_line(&line).expect("parse v4 pre-push");
        let (attempt, _) = build_requested_push_from_event(&event, &[]);
        let attempt = attempt.expect("push attempt");
        assert_eq!(attempt.remote_name.as_deref(), Some("origin"));
        assert_eq!(attempt.remote_locator, None, "full address never persists");
        assert_eq!(attempt.remote_locator_digest, digest);
        assert_eq!(
            attempt.refs[0].remote_ref, "refs/heads/main",
            "refs survive minimization"
        );
        assert!(
            parse_event_line(
                "v4\tpre-push\tevt-7\tkey-7\thead=abc\tremoteName=origin\trefs=refs/heads/main abc refs/heads/main 000;\tbranch=main\troot=/wt\tgitdir=/clone/.git\tcommon=/clone/.git\tdetached=0"
            )
            .is_err(),
            "a v4 pre-push without its locator digest is diagnosed, never guessed"
        );
    }

    #[test]
    fn unknown_event_version_is_diagnosed() {
        let error = parse_event_line("v5\tpost-commit\tevt-1\tkey-1\thead=abc").expect_err("v5");
        assert!(
            error.contains("unknown event version"),
            "diagnostic must name the unknown format: {error}"
        );
    }

    #[test]
    fn malformed_event_lines_are_rejected() {
        assert!(parse_event_line("v9\tpost-commit\tx").is_err());
        assert!(parse_event_line("v1\t\t").is_err());
        assert!(parse_event_line("v1\tpost-commit\tx\tno-equals").is_err());
    }

    #[test]
    fn exact_manifest_match_binds_and_branch_only_suggests() {
        let bindings = vec![
            binding("TASK-1", "/wt-task", "feature/task-1"),
            binding("TASK-2", "/wt-other", "feature/task-2"),
        ];
        let exact = resolve_task_binding(&capture("feature/task-1", "/wt-task"), &bindings);
        assert_eq!(exact.task_id.as_deref(), Some("TASK-1"));
        assert!(exact.suggested_task_ids.is_empty(), "{exact:?}");

        // Same branch name, different checkout: suggestion only.
        let other_checkout =
            resolve_task_binding(&capture("feature/task-1", "/primary"), &bindings);
        assert_eq!(other_checkout.task_id, None);
        assert_eq!(
            other_checkout.suggested_task_ids,
            vec!["TASK-1".to_string()]
        );

        // Restored-file style capture in the bound worktree keeps
        // the exact binding; nothing about files reassigns it.
        let restored = resolve_task_binding(&capture("feature/task-2", "/wt-other"), &bindings);
        assert_eq!(restored.task_id.as_deref(), Some("TASK-2"));
    }

    #[test]
    fn removed_manifest_entries_never_bind_or_suggest() {
        let mut gone = binding("TASK-9", "/wt-gone", "feature/task-9");
        gone.removed = true;
        let resolution = resolve_task_binding(&capture("feature/task-9", "/wt-gone"), &[gone]);
        assert_eq!(resolution.task_id, None);
        assert!(resolution.suggested_task_ids.is_empty());
    }

    #[test]
    fn task_hint_comes_from_boards_subjects_only() {
        assert_eq!(
            task_hint_from_subject("Create task TASK-12"),
            Some("TASK-12".to_string())
        );
        assert_eq!(
            task_hint_from_subject("Update task task-3 title"),
            Some("TASK-3".to_string())
        );
        assert_eq!(task_hint_from_subject("Add AI agent instructions"), None);
        assert_eq!(task_hint_from_subject("feat: 42 things"), None);
    }

    #[test]
    fn commit_link_identity_is_stable_per_commit_and_root() {
        let captured = capture("feature/task-1", "/wt-task");
        let a = link_id(
            GitLinkKind::Commit,
            Some("abc"),
            &captured,
            "digest-a",
            None,
        );
        let b = link_id(
            GitLinkKind::Commit,
            Some("abc"),
            &captured,
            "digest-b",
            None,
        );
        let other_root = capture("feature/task-1", "/primary");
        let c = link_id(
            GitLinkKind::Commit,
            Some("abc"),
            &other_root,
            "digest-a",
            None,
        );
        assert_eq!(a, b, "same commit and root converge regardless of digest");
        assert_ne!(a, c, "different checkouts keep distinct links");
    }

    #[test]
    fn credential_bearing_locators_are_withheld_but_named_remotes_resolve() {
        assert!(locator_is_credential_free("file:///tmp/bare.git"));
        assert!(locator_is_credential_free("https://host/repo.git"));
        assert!(locator_is_credential_free("/tmp/bare.git"));
        assert!(!locator_is_credential_free(
            "https://user:pass@host/repo.git"
        ));
        assert!(!locator_is_credential_free("git@host:repo.git"));

        let named = remote_parts(&[
            "origin".to_string(),
            "https://user:pass@host/repo.git".to_string(),
        ]);
        assert_eq!(named.name.as_deref(), Some("origin"));
        assert_eq!(named.stored_locator, None, "credentials never persist");
        assert_eq!(
            named.digest,
            remote_locator_digest("https://user:pass@host/repo.git")
        );

        let by_path = remote_parts(&["file:///tmp/bare.git".to_string()]);
        assert_eq!(by_path.name, None);
        assert_eq!(
            by_path.stored_locator.as_deref(),
            Some("file:///tmp/bare.git")
        );
    }

    #[test]
    fn merge_requested_push_preserves_proven_states() {
        use hodei_boards_core::PushRefState as State;

        let mut attempt = requested_push_publication(
            Some("origin".to_string()),
            Some("file:///tmp/bare.git".to_string()),
            remote_locator_digest("file:///tmp/bare.git"),
            None,
            None,
            None,
            Some("digest-1".to_string()),
            vec![PushRefRequest {
                local_ref: "HEAD".to_string(),
                local_commit: "abc".to_string(),
                remote_ref: "refs/heads/feature/x".to_string(),
                previous_remote_commit: "prev".to_string(),
            }],
        );
        attempt.refs[0].state = State::Confirmed;
        let mut by_id: BTreeMap<String, PushPublication> =
            BTreeMap::from([(attempt.id.clone(), attempt.clone())]);

        // Reconciling the same intention again creates nothing
        // and never resets the confirmed ref to requested.
        assert!(!merge_requested_push(&mut by_id, attempt.clone()));
        assert_eq!(by_id.len(), 1);
        let kept = by_id.get(&attempt.id).expect("kept attempt");
        assert_eq!(
            kept.state_of("refs/heads/feature/x"),
            Some(State::Confirmed)
        );

        // A provider-created subset converges on the intention.
        let mut provider = requested_push_publication(
            None,
            Some("file:///tmp/bare.git".to_string()),
            remote_locator_digest("file:///tmp/bare.git"),
            None,
            None,
            None,
            None,
            vec![PushRefRequest {
                local_ref: "refs/heads/feature/x".to_string(),
                local_commit: "abc".to_string(),
                remote_ref: "refs/heads/feature/x".to_string(),
                previous_remote_commit: String::new(),
            }],
        );
        provider.refs[0].state = State::Confirmed;
        let mut by_id: BTreeMap<String, PushPublication> =
            BTreeMap::from([(provider.id.clone(), provider)]);
        assert!(!merge_requested_push(&mut by_id, attempt.clone()));
        assert_eq!(
            by_id.len(),
            1,
            "webhook-first and intention converge on one attempt"
        );
        let merged = by_id.values().next().expect("merged attempt");
        assert_eq!(
            merged.state_of("refs/heads/feature/x"),
            Some(State::Confirmed)
        );
        assert_eq!(
            merged.refs[0].previous_remote_commit, "prev",
            "the intention enriches the provider record"
        );
    }

    fn link_with_rewrites(pairs: Vec<RewritePair>) -> GitLink {
        GitLink {
            id: format!("link-{}", pairs.len()),
            kind: GitLinkKind::Rewrite,
            hook: Some("post-rewrite".to_string()),
            commit: Some("head".to_string()),
            branch: Some("main".to_string()),
            checkout: capture("main", "/wt"),
            task_id: None,
            suggested_task_ids: Vec::new(),
            source: GitLinkSource::HookEvent,
            file_only: false,
            integrated: true,
            pending: false,
            diagnostics: Vec::new(),
            event_digest: Some("digest".to_string()),
            event_id: None,
            idempotency_key: None,
            rewrites: pairs,
            rewrite_command: Some("rebase".to_string()),
        }
    }

    fn rewrite_pair(old: &str, new: &str) -> RewritePair {
        RewritePair {
            old_commit: old.to_string(),
            new_commit: new.to_string(),
        }
    }

    #[test]
    fn rewrite_pairs_from_links_dedups_sorts_and_conserves_squash() {
        let links = vec![
            link_with_rewrites(vec![
                rewrite_pair("s2", "final"),
                rewrite_pair("s1", "final"),
            ]),
            link_with_rewrites(vec![
                rewrite_pair("s1", "final"),
                rewrite_pair("s3", "final"),
            ]),
        ];
        assert_eq!(
            rewrite_pairs_from_links(&links),
            vec![
                rewrite_pair("s1", "final"),
                rewrite_pair("s2", "final"),
                rewrite_pair("s3", "final"),
            ],
            "several origins against one destination all survive"
        );
        assert!(rewrite_pairs_from_links(&[]).is_empty());
    }

    #[test]
    fn rewrite_link_identity_is_per_occurrence() {
        let captured = capture("feature/task-1", "/wt-task");
        let a = link_id(
            GitLinkKind::Rewrite,
            Some("new"),
            &captured,
            "digest-a",
            None,
        );
        let b = link_id(
            GitLinkKind::Rewrite,
            Some("new"),
            &captured,
            "digest-b",
            None,
        );
        let a_again = link_id(
            GitLinkKind::Rewrite,
            Some("new"),
            &captured,
            "digest-a",
            None,
        );
        assert_eq!(a, a_again, "the same occurrence converges");
        assert_ne!(a, b, "distinct occurrences keep distinct links");
        // HDB-106: two v3 occurrences sharing one semantic digest
        // still key distinct links by occurrence identity, and
        // the same occurrence reprocessed keys the same link.
        let occ_1 = link_id(
            GitLinkKind::Rewrite,
            Some("new"),
            &captured,
            "shared-key",
            Some("evt-1"),
        );
        let occ_2 = link_id(
            GitLinkKind::Rewrite,
            Some("new"),
            &captured,
            "shared-key",
            Some("evt-2"),
        );
        let occ_1_again = link_id(
            GitLinkKind::Rewrite,
            Some("new"),
            &captured,
            "shared-key",
            Some("evt-1"),
        );
        assert_ne!(occ_1, occ_2, "distinct occurrences keep distinct links");
        assert_eq!(occ_1, occ_1_again, "the same occurrence converges");
    }

    fn characterization_dir(tag: &str) -> PathBuf {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let counter = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let root = std::env::temp_dir().join(format!(
            "hodei-boards-hdb159-{tag}-{}-{nanos}-{counter}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create characterization temp dir");
        root
    }

    fn characterization_git(project: &Path, args: &[&str]) -> String {
        let output = std::process::Command::new("git")
            .current_dir(project)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .expect("run git for characterization");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Characterization of the HDB-159 journey (AC1): a pre-push
    /// intention reconciled twice converges on one requested
    /// attempt, an explicit query against a remote still at the
    /// previous commit proves rejection (never unknown), and a
    /// captured rebase (`post-rewrite`) conserves its pair and
    /// marks the superseded commit link. Exercises only the
    /// public facade: `reconcile_git_events`, `verify_git_pushes`
    /// and the registry loaders.
    #[test]
    fn duplicate_push_rejection_and_rebase_journey_is_stable() {
        use crate::git_hooks::{HOOKS_STATE_DIR, HOOK_EVENTS_FILE};
        use hodei_boards_core::PushRefState;

        let root = characterization_dir("journey");
        let bare = root.join("bare.git");
        let project = root.join("project");
        std::fs::create_dir_all(&project).expect("project dir");
        characterization_git(
            &root,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                bare.to_str().expect("bare path is UTF-8"),
            ],
        );
        let bare_url = format!("file://{}", bare.display());

        characterization_git(&project, &["init", "-q", "-b", "main"]);
        characterization_git(&project, &["config", "user.name", "Hodei Test"]);
        characterization_git(&project, &["config", "user.email", "test@example.invalid"]);
        std::fs::write(project.join("f.txt"), "base\n").expect("base file");
        characterization_git(&project, &["add", "-A"]);
        characterization_git(
            &project,
            &["commit", "-q", "--no-verify", "-m", "chore: baseline"],
        );
        let base = characterization_git(&project, &["rev-parse", "HEAD"]);
        characterization_git(&project, &["remote", "add", "origin", &bare_url]);
        characterization_git(&project, &["push", "-q", "origin", "main"]);

        std::fs::write(project.join("f.txt"), "v1\n").expect("v1 file");
        characterization_git(&project, &["add", "f.txt"]);
        characterization_git(&project, &["commit", "-q", "--no-verify", "-m", "feat: v1"]);
        let superseded = characterization_git(&project, &["rev-parse", "HEAD"]);
        std::fs::write(project.join("f.txt"), "v2\n").expect("v2 file");
        characterization_git(&project, &["add", "f.txt"]);
        characterization_git(
            &project,
            &["commit", "-q", "--no-verify", "--amend", "-m", "feat: v2"],
        );
        let rebased = characterization_git(&project, &["rev-parse", "HEAD"]);
        assert_ne!(superseded, rebased, "the amend must rewrite the commit");

        let captured = HookCheckoutCapture::capture_at(&project);
        assert_eq!(captured.branch, "main");
        let fields = format!(
            "branch={}\troot={}\tgitdir={}\tcommon={}\tdetached=0",
            captured.branch, captured.worktree_root, captured.git_dir, captured.common_dir
        );
        let events = [
            format!(
                "v2\tpost-commit\tdigest-commit\targs=\thead={superseded}\tstdin=\t{fields}"
            ),
            format!(
                "v2\tpost-rewrite\tdigest-rewrite\targs=rebase\thead={rebased}\tstdin={superseded} {rebased};\t{fields}"
            ),
            format!(
                "v2\tpre-push\tdigest-push\targs=origin {bare_url}\thead={rebased}\tstdin=refs/heads/main {rebased} refs/heads/main {base};\t{fields}"
            ),
        ]
        .join("\n")
            + "\n";
        let state_dir = project.join(".git").join(HOOKS_STATE_DIR);
        std::fs::create_dir_all(&state_dir).expect("hook state dir");
        std::fs::write(state_dir.join(HOOK_EVENTS_FILE), &events).expect("hook events log");

        let first = reconcile_git_events(&project).expect("first reconcile");
        assert_eq!(
            first.pushes_added, 1,
            "one push intention: {:?}",
            first.pushes
        );
        assert_eq!(first.pushes.len(), 1);
        assert_eq!(first.pushes[0].refs[0].state, PushRefState::Requested);
        // Rebase pairs are conserved verbatim.
        assert_eq!(first.rewrites.len(), 1);
        assert_eq!(first.rewrites[0].old_commit, superseded);
        assert_eq!(first.rewrites[0].new_commit, rebased);
        assert_eq!(rewrite_pairs_from_links(&first.links), first.rewrites);
        let commit_link = first
            .links
            .iter()
            .find(|link| {
                link.commit.as_deref() == Some(superseded.as_str())
                    && link.kind == GitLinkKind::Commit
            })
            .expect("superseded commit link");
        assert!(
            commit_link
                .diagnostics
                .iter()
                .any(|line| line.contains("superseded by captured rewrite")),
            "{:?}",
            commit_link.diagnostics
        );
        let rewrite_link = first
            .links
            .iter()
            .find(|link| link.kind == GitLinkKind::Rewrite)
            .expect("rewrite link");
        assert_eq!(rewrite_link.rewrites.len(), 1);
        assert_eq!(rewrite_link.rewrite_command.as_deref(), Some("rebase"));

        // Duplicate delivery: reconciling the same occurrences
        // again converges on the same links and the same attempt.
        let second = reconcile_git_events(&project).expect("second reconcile");
        assert_eq!(second.pushes_added, 0);
        assert_eq!(second.links_added, 0);
        assert_eq!(second.pushes.len(), 1);
        assert_eq!(second.pushes[0].refs[0].state, PushRefState::Requested);

        // Proven rejection: the remote still advertises the
        // previous commit, so the attempt was not published.
        let verified = verify_git_pushes(&project).expect("verify pushes");
        assert_eq!(verified.queries_run, 1);
        assert_eq!(verified.transitions, 1);
        let pushes = load_git_push_registry(&project.join(".git")).expect("load push registry");
        assert_eq!(pushes.len(), 1);
        assert_eq!(pushes[0].refs[0].state, PushRefState::Rejected);
        assert_ne!(pushes[0].refs[0].state, PushRefState::Unknown);
        let links = load_git_registry(&project.join(".git")).expect("load git registry");
        assert_eq!(links.len(), first.links.len());

        // Repeating the query converges without new transitions.
        let verified_again = verify_git_pushes(&project).expect("verify pushes again");
        assert_eq!(verified_again.transitions, 0);
        let pushes =
            load_git_push_registry(&project.join(".git")).expect("load push registry again");
        assert_eq!(pushes[0].refs[0].state, PushRefState::Rejected);

        let _ = std::fs::remove_dir_all(&root);
    }
}
