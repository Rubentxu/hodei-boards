//! Git event registry (HDB-80 / DIST-GIT2): branch, commit and
//! merge links built from the brief local hook events of HDB-79.
//!
//! The managed hook scripts stay brief and local: they only append
//! one idempotent event carrying the checkout destination captured
//! at occurrence time. This module is the consumer. Reconciliation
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

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::git_hooks::{
    HookCheckoutCapture, HOOKS_STATE_DIR, HOOK_EVENTS_FILE, HOOK_FAILURES_FILE,
};
use crate::locks::sha256_hex;
use crate::project::CheckoutIdentity;
use crate::workspace::{load_task_worktree_manifest, task_worktree_manifest_dir};

/// File, inside the hook state directory, holding the Git registry.
pub const GIT_REGISTRY_FILE: &str = "git-links.json";

/// Current registry schema version.
pub const GIT_REGISTRY_VERSION: u32 = 1;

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
}

impl GitLinkKind {
    /// Stable wire label of the kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Checkout => "checkout",
            Self::Commit => "commit",
            Self::Merge => "merge",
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

/// One parsed hook event line (v1 legacy or v2 with capture).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedEvent {
    hook: String,
    digest: String,
    args: Vec<String>,
    head: Option<String>,
    capture: Option<HookCheckoutCapture>,
}

fn parse_event_line(line: &str) -> Result<ParsedEvent, String> {
    let mut fields = line.split('\t');
    let version = fields.next().unwrap_or_default();
    if version != "v1" && version != "v2" {
        return Err(format!("unknown event version {version:?}"));
    }
    let hook = fields.next().unwrap_or_default().to_string();
    let digest = fields.next().unwrap_or_default().to_string();
    if hook.is_empty() || digest.is_empty() {
        return Err("event line misses hook or digest".to_string());
    }
    let mut args: Vec<String> = Vec::new();
    let mut head: Option<String> = None;
    let mut capture = HookCheckoutCapture::default();
    let mut has_capture = false;
    for field in fields {
        let Some((key, value)) = field.split_once('=') else {
            return Err(format!("event field without '=': {field:?}"));
        };
        match key {
            "args" => args = value.split_whitespace().map(str::to_string).collect(),
            "head" => head = (!value.is_empty() && value != "none").then(|| value.to_string()),
            "stdin" => {}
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
            _ => {}
        }
    }
    Ok(ParsedEvent {
        hook,
        digest,
        args,
        head,
        capture: has_capture.then_some(capture),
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
) -> String {
    match (kind, commit) {
        (GitLinkKind::Checkout, _) => sha256_hex(
            format!(
                "checkout\u{0}{digest}\u{0}{}\u{0}{}",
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
) -> Option<GitLink> {
    let capture = event.capture.clone().unwrap_or_default();
    let legacy = event.capture.is_none();
    let (kind, commit, file_only) = match event.hook.as_str() {
        "post-checkout" => (
            GitLinkKind::Checkout,
            event.args.get(1).cloned().or_else(|| event.head.clone()),
            event.args.get(2).map(String::as_str) == Some("0"),
        ),
        "post-commit" => {
            let root = commit_lookup_root(&capture, fallback_root);
            let kind = match &event.head {
                Some(commit) if commit_is_merge(&root, commit) => GitLinkKind::Merge,
                _ => GitLinkKind::Commit,
            };
            (kind, event.head.clone(), false)
        }
        "post-merge" => (GitLinkKind::Merge, event.head.clone(), false),
        _ => return None,
    };
    let mut diagnostics: Vec<String> = Vec::new();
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
    Some(GitLink {
        id: link_id(kind, commit.as_deref(), &capture, &event.digest),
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
    })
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
    let mut touched: BTreeSet<String> = BTreeSet::new();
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
        let Some(mut link) = build_link_from_event(&event, &bindings, &start_root) else {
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
    let links: Vec<GitLink> = by_id.into_values().collect();
    save_registry_file(&registry_path, &links)?;
    Ok(GitReconcileReport {
        registry_path: registry_path.display().to_string(),
        links,
        diagnostics,
        events_seen,
        links_added,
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
    let id = link_id(kind, Some(commit), &capture, "");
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
    };
    by_id.insert(id, link);
    let links: Vec<GitLink> = by_id.into_values().collect();
    save_registry_file(&registry_path, &links)?;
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
        let a = link_id(GitLinkKind::Commit, Some("abc"), &captured, "digest-a");
        let b = link_id(GitLinkKind::Commit, Some("abc"), &captured, "digest-b");
        let other_root = capture("feature/task-1", "/primary");
        let c = link_id(GitLinkKind::Commit, Some("abc"), &other_root, "digest-a");
        assert_eq!(a, b, "same commit and root converge regardless of digest");
        assert_ne!(a, c, "different checkouts keep distinct links");
    }
}
