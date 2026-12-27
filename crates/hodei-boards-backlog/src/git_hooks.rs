//! Local Git hook lifecycle (HDB-79 / DIST-GIT1): install, inspect,
//! diagnose and uninstall delegating hook chains without breaking the
//! user's existing chain.
//!
//! The managed hooks are `pre-commit`, `prepare-commit-msg`,
//! `commit-msg`, `post-checkout`, `post-commit`, `post-merge`,
//! `post-rewrite` and `pre-push` (the events HDB-80/HDB-81 consume
//! later; the commit-message hooks carry the HDB-83 trailer
//! convention described below). Installation is an explicit,
//! personal, local opt-in: it is
//! triggered only by running `hooks install` in the checkout, its
//! state lives in the Git directory (`<git-common-dir>/hodei-boards/`),
//! and nothing is ever read from or written to the versioned `.board`
//! association file.
//!
//! A previous hook file is never edited or discarded: it is moved to
//! a `<hook>.hodei-boards-prev` sidecar next to the managed file, and
//! the managed script delegates to it with the same arguments and the
//! same stdin, propagating its exit status (a veto stays a veto).
//! Only after the previous hook succeeds (or none exists) does the
//! script append one brief local event line and exit 0. Each
//! invocation mints a fresh occurrence identity (`EventId`,
//! HDB-106): two genuine invocations with equal content (for
//! example publishing a ref, deleting it remotely and publishing
//! the same commit again) record two distinguishable occurrences
//! sharing one semantic `IdempotencyKey`, while re-recording the
//! same occurrence collapses onto its per-occurrence receipt
//! without scanning the event log. An empty `pre-push` (nothing
//! moves) records nothing at all;
//! it never waits on the network and a recording failure never blocks
//! Git. The event captures the checkout destination at occurrence
//! time (branch, worktree root, Git and common directories, detached
//! HEAD and HEAD commit; HDB-80) so a later consumer can revalidate
//! that captured context instead of guessing from whatever checkout
//! happens to be current then. Since HDB-107 the written line is a
//! minimized v4 record: it carries only the fields the consumer
//! needs (for `pre-push`, the remote alias, a digest of the raw
//! locator and the requested refs; full arguments and stdin still
//! reach the previous hook byte for byte and still feed the
//! semantic idempotency-key digest, but a credential-bearing URL
//! or any other full argument never reaches the diary). A recording failure
//! appends one diagnostic line to `hook-failures.log` (or stderr when
//! even that is unwritable) and still exits 0. In a hosted-profile
//! process (`HODEI_BOARDS_HOSTED_MODE`) the script exits 0
//! immediately without delegating or recording, so a
//! hosted checkout never executes tenant hook content; the library
//! entry points likewise refuse to install in the hosted profile.
//! The `bypass_git_hooks` project policy is honoured at install time
//! (install refuses while it is enabled) and per invocation through
//! `HODEI_BOARDS_BYPASS_GIT_HOOKS=1` (delegate only, no event).
//!
//! For `prepare-commit-msg` and `commit-msg` the chain composes
//! the same way (HDB-83): the previous hook runs first and its veto
//! or message edits are preserved, then the managed script calls
//! `hodei-boards hooks commit-msg prepare|validate <message-file>`
//! to suggest or validate the optional `Task-Id:` trailer under the
//! locally configured `hodei-boards.commit-trailer-mode`
//! (`off`/`informative`/`strict`). Without opt-in the trailer step
//! is a no-op. The managed `pre-commit` hook adds no Boards-imposed
//! check of its own: it only delegates to the user's locally
//! configured previous hook. If the binary is missing from `PATH`,
//! informative/off modes degrade to delegation only, while strict
//! mode fails closed with a diagnostic instead of silently
//! skipping the mandatory rule. The same rule is revalidated by
//! the authority commit path in [`crate::git_write`] even when the
//! client hooks are bypassed, so the hook is never the only gate.
//!
//! Hook managers are detected before anything is written: Husky,
//! Lefthook, the pre-commit framework and a custom
//! `core.hooksPath`. When a manager is present, plain `install`
//! refuses and offers the explicit `--integrate` opt-in; integrating
//! installs the delegating chain in the already-resolved hooks
//! directory and never changes `core.hooksPath` nor any manager
//! configuration file. Declared limit: a manager that regenerates its
//! hooks directory (for example `husky install`) can wipe the chain;
//! `status`/`doctor` then report the hook as missing or changed.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::locks::sha256_hex;

/// Hooks managed by this lifecycle, in installation order.
pub const MANAGED_HOOKS: [&str; 8] = [
    "pre-commit",
    "prepare-commit-msg",
    "commit-msg",
    "post-checkout",
    "post-commit",
    "post-merge",
    "post-rewrite",
    "pre-push",
];

/// Marker every managed hook script carries.
pub const MANAGED_HOOK_MARKER: &str = "hodei-boards managed hook v1";

/// Suffix of the sidecar holding the hook that preceded the chain.
pub const PREVIOUS_HOOK_SUFFIX: &str = ".hodei-boards-prev";

/// Directory, inside the Git common directory, holding local state.
pub const HOOKS_STATE_DIR: &str = "hodei-boards";

/// File holding installed-hook hashes and previous-hook records.
pub const HOOKS_MANIFEST_FILE: &str = "hooks-manifest.json";

/// Append-only local event log written by the managed scripts.
pub const HOOK_EVENTS_FILE: &str = "hook-events.log";

/// Append-only local diagnostic log for events that could not be
/// recorded in the event log (HDB-80).
pub const HOOK_FAILURES_FILE: &str = "hook-failures.log";

/// Directory, inside the hook state directory, holding one receipt
/// file per recorded occurrence identity (HDB-106). A receipt is
/// the bounded proof that an occurrence was already recorded: the
/// recorder checks for its occurrence file instead of scanning
/// the whole event log, so recording cost stays constant as the
/// log grows.
pub const HOOK_RECEIPTS_DIR: &str = "hook-event-receipts";

/// Environment variable marking a hosted-profile process.
pub const HOSTED_MODE_ENV: &str = "HODEI_BOARDS_HOSTED_MODE";

/// Environment variable requesting delegation without recording.
pub const BYPASS_HOOKS_ENV: &str = "HODEI_BOARDS_BYPASS_GIT_HOOKS";

/// Failure of a Git hook lifecycle operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitHooksError {
    /// The start directory is not inside a Git repository.
    NotGitRepository {
        /// Directory the lookup started from.
        path: String,
    },
    /// The hosted profile never installs or removes tenant hooks.
    HostedProfile,
    /// The project configuration bypasses Git hooks.
    Bypassed,
    /// A detected manager must be integrated explicitly, not replaced.
    IncompatibleManager {
        /// Manager kind label.
        manager: String,
        /// Detection detail.
        detail: String,
        /// Explicit integration guidance.
        hint: String,
    },
    /// A managed hook changed after installation and is preserved.
    ChangedSinceInstall {
        /// Hook name.
        hook: String,
        /// Hook file path.
        path: String,
    },
    /// Another file occupies a path the chain needs.
    Conflict {
        /// Conflicting path.
        path: String,
        /// What conflicts with what.
        message: String,
    },
    /// A Git command or filesystem operation failed.
    Message(String),
}

impl fmt::Display for GitHooksError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotGitRepository { path } => write!(
                f,
                "not a Git repository: no Git metadata found from {path}; run this command inside a Git checkout"
            ),
            Self::HostedProfile => f.write_str(
                "hosted profile: local Git hooks are never installed in a hosted checkout, because a hosted checkout must not execute tenant hook content",
            ),
            Self::Bypassed => f.write_str(
                "bypass_git_hooks is enabled in the project configuration: hook installation is refused while the bypass policy is on",
            ),
            Self::IncompatibleManager {
                manager,
                detail,
                hint,
            } => write!(
                f,
                "incompatible hook manager ({manager}): {detail}\n{hint}"
            ),
            Self::ChangedSinceInstall { hook, path } => write!(
                f,
                "hook {hook} at {path} changed since installation; it is preserved untouched - review it, restore the managed content, or remove it by hand"
            ),
            Self::Conflict { path, message } => {
                write!(f, "conflict at {path}: {message}")
            }
            Self::Message(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for GitHooksError {}

/// Options shared by the hook lifecycle entry points.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HooksOptions {
    /// Hosted-profile process: install/uninstall always refuse.
    pub hosted: bool,
    /// Project `bypass_git_hooks` policy: install refuses.
    pub bypass_git_hooks: bool,
    /// Explicit integration with a detected manager.
    pub integrate: bool,
}

/// Detected hook manager kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HookManagerKind {
    /// No manager and no custom `core.hooksPath`.
    None,
    /// Husky (`.husky` directory or a husky `core.hooksPath`).
    Husky,
    /// Lefthook (`lefthook.yml`/`lefthook.yaml` at the root).
    Lefthook,
    /// The pre-commit framework (`.pre-commit-config.yaml`).
    PreCommit,
    /// A custom `core.hooksPath` without a recognised manager.
    CustomHooksPath,
}

impl HookManagerKind {
    /// Stable wire label of the manager kind.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Husky => "husky",
            Self::Lefthook => "lefthook",
            Self::PreCommit => "pre-commit",
            Self::CustomHooksPath => "custom-hooks-path",
        }
    }
}

impl fmt::Display for HookManagerKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One detected hook manager with its explicit integration offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookManagerDetection {
    /// Manager kind.
    pub kind: HookManagerKind,
    /// Human-readable detection detail.
    pub detail: String,
    /// Explicit integration guidance (empty when no manager).
    pub integration_hint: String,
}

/// Installation state of one managed hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum HookState {
    /// No managed chain is in place.
    NotInstalled,
    /// The managed script is in place and matches installation.
    Installed,
    /// The hook changed (or vanished) after installation.
    ChangedSinceInstall,
    /// A foreign hook file exists without a managed chain.
    Foreign,
}

impl fmt::Display for HookState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl HookState {
    /// Stable wire label of the state.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotInstalled => "not-installed",
            Self::Installed => "installed",
            Self::ChangedSinceInstall => "changed-since-install",
            Self::Foreign => "foreign",
        }
    }
}

/// Status of one managed hook.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookStatus {
    /// Hook name.
    pub name: String,
    /// Hook file path.
    pub path: String,
    /// Installation state.
    pub state: HookState,
    /// Previous hook sidecar name, when one was preserved.
    pub previous_hook: Option<String>,
    /// Whether the previous hook sidecar is currently present.
    pub previous_present: bool,
    /// Whether the installation recorded a previous hook that is now missing.
    pub previous_missing: bool,
    /// Whether the hook file changed after installation.
    pub changed_since_install: bool,
    /// Whether the hook file is currently executable.
    pub executable: bool,
}

/// Snapshot of the whole local hook chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HooksStatus {
    /// Repository top level.
    pub repository_root: String,
    /// Directory Git resolves hooks from.
    pub hooks_dir: String,
    /// Configured `core.hooksPath`, when set.
    pub core_hooks_path: Option<String>,
    /// Detected manager.
    pub manager: HookManagerKind,
    /// Manager detection detail.
    pub manager_detail: String,
    /// Explicit integration guidance (empty when no manager).
    pub integration_hint: String,
    /// Project `bypass_git_hooks` policy reported by the caller.
    pub bypass_git_hooks: bool,
    /// Hosted profile reported by the caller.
    pub hosted: bool,
    /// Per-hook status, in managed order.
    pub hooks: Vec<HookStatus>,
    /// Local manifest path, when one exists.
    pub manifest_path: Option<String>,
    /// Local event log path.
    pub event_log: String,
    /// Number of recorded event lines.
    pub event_count: usize,
}

impl HooksStatus {
    /// Whether every managed hook is installed and unchanged.
    #[must_use]
    pub fn all_installed(&self) -> bool {
        self.hooks
            .iter()
            .all(|hook| hook.state == HookState::Installed)
    }

    /// Whether nothing managed is installed.
    #[must_use]
    pub fn none_installed(&self) -> bool {
        self.hooks
            .iter()
            .all(|hook| matches!(hook.state, HookState::NotInstalled | HookState::Foreign))
    }
}

/// Outcome of an installation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookInstallOutcome {
    /// Directory the chain was installed into.
    pub hooks_dir: String,
    /// Detected manager kind.
    pub manager: HookManagerKind,
    /// Whether installation proceeded through explicit integration.
    pub integrated: bool,
    /// Hooks installed by this call.
    pub installed: Vec<String>,
    /// Hooks already installed unchanged by an earlier call.
    pub already_installed: Vec<String>,
    /// Hooks whose previous file was preserved as a sidecar.
    pub previous_preserved: Vec<String>,
}

/// Outcome of an uninstallation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookUninstallOutcome {
    /// Managed hooks removed by this call.
    pub removed: Vec<String>,
    /// Hooks whose previous file was restored into place.
    pub restored_previous: Vec<String>,
    /// Foreign hook files left untouched.
    pub preserved_foreign: Vec<String>,
    /// Hooks that changed after installation and were preserved.
    pub changed: Vec<String>,
    /// Hooks whose recorded previous file was missing at removal.
    pub missing_previous: Vec<String>,
}

/// One actionable doctor finding about the hook chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookFinding {
    /// Stable finding code.
    pub code: String,
    /// Hook name, when the finding is hook-scoped.
    pub hook: Option<String>,
    /// Human-readable finding.
    pub message: String,
}

/// Doctor report over the local hook chain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HookDoctorReport {
    /// Chain status the findings were derived from.
    pub status: HooksStatus,
    /// Actionable findings, empty when the chain is healthy.
    pub findings: Vec<HookFinding>,
}

impl HookDoctorReport {
    /// Whether any finding requires action.
    #[must_use]
    pub fn has_findings(&self) -> bool {
        !self.findings.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct ManifestEntry {
    hash: String,
    previous: Option<String>,
    previous_hash: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct HooksManifest {
    version: u32,
    hooks: BTreeMap<String, ManifestEntry>,
}

struct RepoLayout {
    root: PathBuf,
    common_dir: PathBuf,
    hooks_dir: PathBuf,
    core_hooks_path: Option<String>,
    manager: HookManagerDetection,
}

fn git_output(repo_root: &Path, args: &[&str]) -> Result<(bool, String), GitHooksError> {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_root)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| {
            GitHooksError::Message(format!(
                "Git command failed: git {}\n{error}",
                args.join(" ")
            ))
        })?;
    Ok((
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).trim().to_string(),
    ))
}

fn absolute_from(repo_root: &Path, value: &str) -> PathBuf {
    let path = Path::new(value);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        repo_root.join(path)
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        normalized
    }
}

fn detect_manager(root: &Path, core_hooks_path: Option<&str>) -> HookManagerDetection {
    let integrate = "`hodei-boards hooks install --integrate`";
    if core_hooks_path.is_some_and(|value| value.to_ascii_lowercase().contains("husky"))
        || root.join(".husky").is_dir()
    {
        return HookManagerDetection {
            kind: HookManagerKind::Husky,
            detail: "Husky owns the hook chain".to_string(),
            integration_hint: format!(
                "Explicit integration: run {integrate} to install a delegating chain in the resolved hooks directory. core.hooksPath and every Husky file stay untouched and the previous hook still runs first; a later `husky install` may regenerate that directory, which `hooks doctor` will then report."
            ),
        };
    }
    if root.join("lefthook.yml").is_file() || root.join("lefthook.yaml").is_file() {
        return HookManagerDetection {
            kind: HookManagerKind::Lefthook,
            detail: "Lefthook configuration found at the repository root".to_string(),
            integration_hint: format!(
                "Explicit integration: run {integrate} to install a delegating chain in the resolved hooks directory without editing lefthook.yml/lefthook.yaml. Git runs the chain file, which delegates to the previous hook unchanged."
            ),
        };
    }
    if root.join(".pre-commit-config.yaml").is_file()
        || root.join(".pre-commit-config.yml").is_file()
    {
        return HookManagerDetection {
            kind: HookManagerKind::PreCommit,
            detail: "pre-commit framework configuration found at the repository root".to_string(),
            integration_hint: format!(
                "Explicit integration: run {integrate} to install a delegating chain in the resolved hooks directory without editing .pre-commit-config.yaml. The previous hook still runs first with the same arguments and stdin."
            ),
        };
    }
    if let Some(value) = core_hooks_path {
        return HookManagerDetection {
            kind: HookManagerKind::CustomHooksPath,
            detail: format!("core.hooksPath is set to {value}"),
            integration_hint: format!(
                "Explicit integration: run {integrate} to install the delegating chain into the core.hooksPath directory. The configuration value itself is never changed and the previous hook there is preserved and delegated to."
            ),
        };
    }
    HookManagerDetection {
        kind: HookManagerKind::None,
        detail: "no hook manager detected".to_string(),
        integration_hint: String::new(),
    }
}

fn repo_layout(start: &Path) -> Result<RepoLayout, GitHooksError> {
    let probe = if start.is_absolute() {
        start.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| {
                GitHooksError::Message(format!("cannot resolve working directory: {error}"))
            })?
            .join(start)
    };
    let (ok, top) = {
        let output = Command::new("git")
            .args(["rev-parse", "--show-toplevel"])
            .current_dir(&probe)
            .stdin(Stdio::null())
            .output()
            .map_err(|error| {
                GitHooksError::Message(format!("Git command failed: git rev-parse\n{error}"))
            })?;
        (
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        )
    };
    if !ok || top.is_empty() {
        return Err(GitHooksError::NotGitRepository {
            path: start.display().to_string(),
        });
    }
    let root = PathBuf::from(top);
    let (_, common) = git_output(&root, &["rev-parse", "--git-common-dir"])?;
    let common_dir = normalize_lexical(&absolute_from(&root, &common));
    let common_dir = fs::canonicalize(&common_dir).unwrap_or(common_dir);
    let (has_path, hooks_path_value) = git_output(&root, &["config", "--get", "core.hooksPath"])?;
    let core_hooks_path = if has_path && !hooks_path_value.is_empty() {
        Some(hooks_path_value)
    } else {
        None
    };
    let hooks_dir = match &core_hooks_path {
        Some(value) => normalize_lexical(&absolute_from(&root, value)),
        None => {
            let (_, local) = git_output(&root, &["rev-parse", "--git-path", "hooks"])?;
            normalize_lexical(&absolute_from(&root, &local))
        }
    };
    let manager = detect_manager(&root, core_hooks_path.as_deref());
    Ok(RepoLayout {
        root,
        common_dir,
        hooks_dir,
        core_hooks_path,
        manager,
    })
}

fn state_dir(layout: &RepoLayout) -> PathBuf {
    layout.common_dir.join(HOOKS_STATE_DIR)
}

fn manifest_path(layout: &RepoLayout) -> PathBuf {
    state_dir(layout).join(HOOKS_MANIFEST_FILE)
}

fn event_log_path(layout: &RepoLayout) -> PathBuf {
    state_dir(layout).join(HOOK_EVENTS_FILE)
}

fn load_manifest(path: &Path) -> HooksManifest {
    let Ok(content) = fs::read_to_string(path) else {
        return HooksManifest::default();
    };
    serde_json::from_str(&content).unwrap_or_default()
}

fn save_manifest(path: &Path, manifest: &HooksManifest) -> Result<(), GitHooksError> {
    if let Some(parent) = path.parent() {
        create_dir(parent)?;
    }
    let content = serde_json::to_string_pretty(manifest)
        .map_err(|error| GitHooksError::Message(format!("cannot encode hook manifest: {error}")))?;
    fs::write(path, format!("{content}\n")).map_err(|error| {
        GitHooksError::Message(format!(
            "cannot write hook manifest {}: {error}",
            path.display()
        ))
    })
}

fn create_dir(path: &Path) -> Result<(), GitHooksError> {
    fs::create_dir_all(path).map_err(|error| {
        GitHooksError::Message(format!(
            "cannot create directory {}: {error}",
            path.display()
        ))
    })
}

fn make_executable(path: &Path) -> Result<(), GitHooksError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).map_err(|error| {
            GitHooksError::Message(format!(
                "cannot make {} executable: {error}",
                path.display()
            ))
        })?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match fs::metadata(path) {
            Ok(metadata) => metadata.is_file() && metadata.permissions().mode() & 0o111 != 0,
            Err(_) => false,
        }
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

fn file_bytes(path: &Path) -> Option<Vec<u8>> {
    fs::read(path).ok()
}

fn contains_marker(bytes: &[u8]) -> bool {
    let text = String::from_utf8_lossy(bytes);
    text.contains(MANAGED_HOOK_MARKER)
}

fn previous_sidecar_name(hook: &str) -> String {
    format!("{hook}{PREVIOUS_HOOK_SUFFIX}")
}

/// Builds the managed delegating script for one hook.
///
/// The script delegates to the previous-hook sidecar with the same
/// arguments and captured stdin, propagates a non-zero exit status
/// as a veto, skips both delegation and recording in a hosted
/// process, delegates without recording under the bypass
/// environment variable, and otherwise appends one local minimized
/// v4 event line (HDB-107) carrying a freshly minted occurrence
/// identity beside the semantic idempotency-key digest of hook,
/// HEAD, arguments, stdin and captured checkout (HDB-106); the
/// full arguments and stdin feed only that digest and the
/// delegation above, never the diary line. Re-recording is decided by one
/// receipt file per occurrence identity, never by scanning the
/// event log, and an empty `pre-push` records nothing. The
/// `prepare-commit-msg` and `commit-msg` scripts
/// additionally run the HDB-83 trailer step after delegation (the
/// previous hook's edits and veto are preserved) and before event
/// recording; every other hook keeps the generic script byte for
/// byte, and `pre-commit` adds no Boards-imposed check.
#[must_use]
pub fn managed_hook_script(hook: &str) -> String {
    let previous = previous_sidecar_name(hook);
    let trailer_step = match hook {
        "prepare-commit-msg" => {
            r#"if [ -n "${1:-}" ]; then
  trailer_status=0
  if command -v hodei-boards >/dev/null 2>&1; then
    hodei-boards hooks commit-msg prepare "$1" || trailer_status=$?
  else
    trailer_mode="$(git config --get hodei-boards.commit-trailer-mode 2>/dev/null || printf '')"
    if [ "$trailer_mode" = "strict" ]; then
      printf 'hodei-boards hook: strict commit-trailer mode requires the hodei-boards binary on PATH to prepare the commit message (HDB-83); refusing to commit without the authority check\n' >&2
      trailer_status=1
    fi
  fi
  if [ "$trailer_status" -ne 0 ]; then
    if [ -n "$tmp" ]; then rm -f "$tmp"; fi
    exit "$trailer_status"
  fi
fi
"#
        }
        "commit-msg" => {
            r#"if [ -n "${1:-}" ]; then
  trailer_status=0
  if command -v hodei-boards >/dev/null 2>&1; then
    hodei-boards hooks commit-msg validate "$1" || trailer_status=$?
  else
    trailer_mode="$(git config --get hodei-boards.commit-trailer-mode 2>/dev/null || printf '')"
    if [ "$trailer_mode" = "strict" ]; then
      printf 'hodei-boards hook: strict commit-trailer mode requires the hodei-boards binary on PATH to validate the commit message (HDB-83); refusing to commit without the authority check\n' >&2
      trailer_status=1
    fi
  fi
  if [ "$trailer_status" -ne 0 ]; then
    if [ -n "$tmp" ]; then rm -f "$tmp"; fi
    exit "$trailer_status"
  fi
fi
"#
        }
        _ => "",
    };
    format!(
        r#"#!/bin/sh
# {marker}
# Generated by `hodei-boards hooks install`; remove with `hodei-boards hooks uninstall`.
# Delegates to the previous hook with the same arguments and stdin, preserves its exit status (veto), then records one brief local occurrence event. No network access.
if [ -n "${{{hosted_env}:-}}" ] && [ "${{{hosted_env}}}" != "0" ]; then
  exit 0
fi
hook_name="{hook}"
prev="$(dirname "$0")/{previous}"
tmp="$(mktemp "${{TMPDIR:-/tmp}}/hodei-boards-hook.XXXXXX" 2>/dev/null)" || tmp=""
status=0
if [ -n "$tmp" ]; then
  cat > "$tmp"
  if [ -x "$prev" ]; then
    "$prev" "$@" < "$tmp" || status=$?
  fi
else
  if [ -x "$prev" ]; then
    "$prev" "$@" || status=$?
  fi
fi
if [ "$status" -ne 0 ]; then
  if [ -n "$tmp" ]; then rm -f "$tmp"; fi
  exit "$status"
fi
if [ "${{{bypass_env}:-}}" = "1" ]; then
  if [ -n "$tmp" ]; then rm -f "$tmp"; fi
  exit 0
fi
{trailer_step}git_common="$(git rev-parse --git-common-dir 2>/dev/null)" || git_common=""
head="$(git rev-parse HEAD 2>/dev/null || printf 'none')"
branch="$(git symbolic-ref --short -q HEAD 2>/dev/null || printf '')"
detached=0
if ! git symbolic-ref -q HEAD >/dev/null 2>&1; then detached=1; fi
root="$(git rev-parse --show-toplevel 2>/dev/null || printf '')"
gitdir="$(git rev-parse --absolute-git-dir 2>/dev/null || printf '')"
case "$root" in
  /*) ;;
  "") ;;
  *) root="$(pwd)/$root" ;;
esac
case "$gitdir" in
  /*) ;;
  "") ;;
  *) gitdir="$(pwd)/$gitdir" ;;
esac
case "$git_common" in
  /*) ;;
  "") git_common=".git" ;;
  *) git_common="$(pwd)/$git_common" ;;
esac
branch_flat="$(printf '%s' "$branch" | tr '\t\n\r' '   ')"
root_flat="$(printf '%s' "$root" | tr '\t\n\r' '   ')"
gitdir_flat="$(printf '%s' "$gitdir" | tr '\t\n\r' '   ')"
common_flat="$(printf '%s' "$git_common" | tr '\t\n\r' '   ')"
digest_tmp="$(mktemp "${{TMPDIR:-/tmp}}/hodei-boards-hook.XXXXXX" 2>/dev/null)" || digest_tmp=""
if [ -n "$digest_tmp" ]; then
  {{
    printf '%s\n%s\n' "$hook_name" "$head"
    for arg in "$@"; do printf '%s\n' "$arg"; done
    if [ -n "$tmp" ]; then cat "$tmp"; fi
    printf '%s\n' "$branch_flat"
    printf '%s\n' "$root_flat"
    printf '%s\n' "$gitdir_flat"
    printf '%s\n' "$common_flat"
    printf '%s\n' "$detached"
  }} > "$digest_tmp"
  if command -v sha256sum >/dev/null 2>&1; then
    digest="$(sha256sum "$digest_tmp" | awk '{{print $1}}')"
  elif command -v shasum >/dev/null 2>&1; then
    digest="$(shasum -a 256 "$digest_tmp" | awk '{{print $1}}')"
  elif command -v openssl >/dev/null 2>&1; then
    digest="$(openssl dgst -sha256 "$digest_tmp" | awk '{{print $NF}}')"
  else
    digest="$(cksum "$digest_tmp" | awk '{{print $1"-"$2}}')"
  fi
  rm -f "$digest_tmp"
else
  digest="$head"
fi
stdin_flat=""
have_stdin=0
stdin_empty=1
if [ -n "$tmp" ]; then
  have_stdin=1
  if [ -s "$tmp" ]; then stdin_empty=0; fi
  stdin_flat="$(tr '\n' ';' < "$tmp" | tr '\t' ' ')"
  rm -f "$tmp"
fi
if [ "$hook_name" = "pre-push" ] && [ "$have_stdin" = "1" ] && [ "$stdin_empty" = "1" ]; then
  exit 0
fi
event_id=""
if [ -r /proc/sys/kernel/random/uuid ]; then
  event_id="$(cat /proc/sys/kernel/random/uuid 2>/dev/null)"
fi
if [ -z "$event_id" ] && command -v uuidgen >/dev/null 2>&1; then
  event_id="$(uuidgen 2>/dev/null | tr -d '\n')"
fi
rand_suffix=""
if command -v od >/dev/null 2>&1; then
  rand_suffix="$(od -An -tx1 -N8 /dev/urandom 2>/dev/null | tr -d ' \n')"
fi
if [ -z "$event_id" ]; then
  event_id="evt-$(date +%s 2>/dev/null)-$$-${{RANDOM:-0}}-$rand_suffix"
else
  event_id="evt-$event_id-$rand_suffix"
fi
case "$event_id" in
  *[!A-Za-z0-9._-]*) event_id="evt-$(date +%s 2>/dev/null)-$$-$rand_suffix" ;;
esac
payload=""
if [ "$hook_name" = "pre-push" ]; then
  remote_name=""
  locator_material=""
  if [ "$#" -ge 2 ]; then
    remote_name="$1"
    locator_material="$2"
  elif [ "$#" -eq 1 ]; then
    locator_material="$1"
    case "$1" in
      *://*|/*|.*|*.git) ;;
      *@*:*) ;;
      *) remote_name="$1" ;;
    esac
  fi
  remote_name_flat="$(printf '%s' "$remote_name" | tr '\t\n\r' '   ')"
  if command -v sha256sum >/dev/null 2>&1; then
    locator_digest="$(printf '%s' "$locator_material" | sha256sum | awk '{{print $1}}')"
  elif command -v shasum >/dev/null 2>&1; then
    locator_digest="$(printf '%s' "$locator_material" | shasum -a 256 | awk '{{print $1}}')"
  elif command -v openssl >/dev/null 2>&1; then
    locator_digest="$(printf '%s' "$locator_material" | openssl dgst -sha256 | awk '{{print $NF}}')"
  else
    locator_digest="$(printf '%s' "$locator_material" | cksum | awk '{{print $1"-"$2}}')"
  fi
  payload="$(printf '\tremoteName=%s\tlocatorDigest=%s\trefs=%s' "$remote_name_flat" "$locator_digest" "$stdin_flat")"
elif [ "$hook_name" = "post-checkout" ]; then
  new_head_flat="$(printf '%s' "${{2:-}}" | tr '\t\n\r' '   ')"
  file_only=0
  if [ "${{3:-}}" = "0" ]; then file_only=1; fi
  payload="$(printf '\tnewHead=%s\tfileOnly=%s' "$new_head_flat" "$file_only")"
elif [ "$hook_name" = "post-rewrite" ]; then
  command_flat="$(printf '%s' "${{1:-}}" | tr '\t\n\r' '   ')"
  payload="$(printf '\tcommand=%s\trewrites=%s' "$command_flat" "$stdin_flat")"
fi
event="$(printf 'v4\t%s\t%s\t%s\thead=%s%s\tbranch=%s\troot=%s\tgitdir=%s\tcommon=%s\tdetached=%s' "$hook_name" "$event_id" "$digest" "$head" "$payload" "$branch_flat" "$root_flat" "$gitdir_flat" "$common_flat" "$detached")"
if ! mkdir -p "$git_common/hodei-boards/hook-event-receipts" 2>/dev/null; then
  printf 'hodei-boards hook: could not create local hook state for %s event %s; run `hodei-boards hooks reconcile` after fixing the local hook state\n' "$hook_name" "$event_id" >&2
  exit 0
fi
log="$git_common/hodei-boards/hook-events.log"
failures="$git_common/hodei-boards/hook-failures.log"
receipt="$git_common/hodei-boards/hook-event-receipts/$event_id"
if [ -e "$receipt" ]; then
  exit 0
fi
if printf '%s\n' "$event" >> "$log" 2>/dev/null; then
  printf '%s\t%s\t%s\n' "$hook_name" "$event_id" "$digest" > "$receipt" 2>/dev/null || :
else
  printf 'v1\t%s\t%s\thead=%s\tbranch=%s\treason=event-log-append-failed\n' "$hook_name" "$digest" "$head" "$branch_flat" >> "$failures" 2>/dev/null || printf 'hodei-boards hook: could not record %s event %s; run `hodei-boards hooks reconcile` after fixing the local hook state\n' "$hook_name" "$event_id" >&2
fi
exit 0
"#,
        marker = MANAGED_HOOK_MARKER,
        hosted_env = HOSTED_MODE_ENV,
        bypass_env = BYPASS_HOOKS_ENV,
        trailer_step = trailer_step,
    )
}

/// Identity of one concrete hook occurrence (HDB-106).
///
/// Every managed-hook invocation mints a fresh `EventId`, so two
/// genuine occurrences with equal content stay distinguishable.
/// Re-recording the same occurrence (a Rust twin or a retry)
/// presents the same `EventId` again and collapses onto the
/// receipt already stored for it. Values are restricted to a
/// filesystem-safe alphabet because the identity doubles as the
/// receipt file name.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EventId(String);

impl EventId {
    /// Validates and wraps an occurrence identity supplied by a
    /// caller (for example one read back from a v4 event line).
    ///
    /// # Errors
    ///
    /// Returns a typed error when the value is empty, longer than
    /// 128 characters, a `.`/`..` path component, or holds any
    /// character outside ASCII alphanumerics, `-`, `.` and `_`.
    pub fn new(value: impl Into<String>) -> Result<Self, GitHooksError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= 128
            && value != "."
            && value != ".."
            && value
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.' | '_'));
        if !valid {
            return Err(GitHooksError::Message(format!(
                "invalid hook event id {value:?}: expected 1-128 characters of ASCII letters, digits, '-', '.' or '_', and not '.' or '..'"
            )));
        }
        Ok(Self(value))
    }

    /// Mints a fresh occurrence identity from system randomness,
    /// time and process identity. Uniqueness does not depend on
    /// the event content.
    #[must_use]
    pub fn mint() -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let counter = COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let random_hex = {
            use std::io::Read as _;
            fs::File::open("/dev/urandom")
                .ok()
                .and_then(|mut file| {
                    let mut bytes = [0u8; 16];
                    file.read_exact(&mut bytes).ok().map(|()| {
                        bytes
                            .iter()
                            .map(|byte| format!("{byte:02x}"))
                            .collect::<String>()
                    })
                })
                .unwrap_or_else(|| format!("{counter:016x}"))
        };
        Self(format!("evt-{secs}-{}-{random_hex}", std::process::id()))
    }

    /// The identity as written in a v4 event line and receipt file.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EventId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Semantic identity of a hook operation (HDB-106).
///
/// The digest of hook, HEAD, arguments, stdin and, for v2/v3/v4
/// captures, the checkout destination. Two genuine occurrences
/// with equal content share one `IdempotencyKey` while carrying
/// different `EventId`s; the key correlates equal operations, it
/// never collapses distinct occurrences into one effect. The
/// digest material is unchanged from the v1/v2 formats, so a v4
/// key equals the digest the same content carried as v2 (HDB-107
/// minimizes only the stored fields, never this material).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct IdempotencyKey(String);

impl IdempotencyKey {
    /// The key as written in an event line.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for IdempotencyKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Confirmation of one occurrence-recording attempt (HDB-106).
///
/// `recorded` is true only when this call appended the event
/// line; `duplicate` is true when the occurrence already held a
/// receipt and therefore produced no second effect. An empty
/// `pre-push` records nothing and reports both false.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookEventReceipt {
    /// Occurrence identity that was recorded or found recorded.
    pub event_id: EventId,
    /// Semantic key of the occurrence content.
    pub idempotency_key: IdempotencyKey,
    /// Whether this call appended the event line.
    pub recorded: bool,
    /// Whether the occurrence was already recorded (its receipt
    /// existed) before this call.
    pub duplicate: bool,
}

/// Checkout destination captured by a managed hook at occurrence
/// time (HDB-80).
///
/// The shell script fills the same fields from `git rev-parse` and
/// `git symbolic-ref` while the hook runs, so a later consumer can
/// revalidate the destination the event actually happened in. Empty
/// string fields mean Git could not resolve that piece; consumers
/// treat them as unknown, never as a match.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookCheckoutCapture {
    /// Short branch name at occurrence time; empty when detached.
    pub branch: String,
    /// Worktree top level at occurrence time.
    pub worktree_root: String,
    /// Per-worktree Git directory at occurrence time.
    pub git_dir: String,
    /// Clone-common Git directory at occurrence time.
    pub common_dir: String,
    /// Whether HEAD was detached at occurrence time.
    pub detached: bool,
}

impl HookCheckoutCapture {
    /// Captures the destination of `directory` through the CTX3
    /// checkout identity (HDB-69), or an empty capture when the
    /// directory does not resolve through Git.
    #[must_use]
    pub fn capture_at(directory: &Path) -> Self {
        crate::project::CheckoutIdentity::capture_at(directory).map_or_else(Self::default, |id| {
            Self {
                branch: id.branch.unwrap_or_default(),
                worktree_root: id
                    .worktree_root
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
                git_dir: id
                    .git_dir
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
                common_dir: id
                    .common_dir
                    .map(|path| path.display().to_string())
                    .unwrap_or_default(),
                detached: id.detached,
            }
        })
    }

    /// Flat field value as written in a v2 event line.
    fn flat(value: &str) -> String {
        value
            .chars()
            .map(|ch| {
                if matches!(ch, '\t' | '\n' | '\r') {
                    ' '
                } else {
                    ch
                }
            })
            .collect()
    }
}

fn event_digest(hook: &str, head: &str, args: &[String], stdin: &[u8]) -> String {
    let mut material = Vec::new();
    material.extend_from_slice(hook.as_bytes());
    material.push(b'\n');
    material.extend_from_slice(head.as_bytes());
    material.push(b'\n');
    for arg in args {
        material.extend_from_slice(arg.as_bytes());
        material.push(b'\n');
    }
    material.extend_from_slice(stdin);
    sha256_hex(&material)
}

fn event_digest_v2(
    hook: &str,
    head: &str,
    args: &[String],
    stdin: &[u8],
    capture: &HookCheckoutCapture,
) -> String {
    let mut material = Vec::new();
    material.extend_from_slice(hook.as_bytes());
    material.push(b'\n');
    material.extend_from_slice(head.as_bytes());
    material.push(b'\n');
    for arg in args {
        material.extend_from_slice(arg.as_bytes());
        material.push(b'\n');
    }
    material.extend_from_slice(stdin);
    for value in [
        HookCheckoutCapture::flat(&capture.branch),
        HookCheckoutCapture::flat(&capture.worktree_root),
        HookCheckoutCapture::flat(&capture.git_dir),
        HookCheckoutCapture::flat(&capture.common_dir),
        if capture.detached {
            "1".to_string()
        } else {
            "0".to_string()
        },
    ] {
        material.extend_from_slice(value.as_bytes());
        material.push(b'\n');
    }
    sha256_hex(&material)
}

/// Whether a `pre-push` argument spells a locator (URL or path)
/// rather than a configured remote name. Shared by the v4 emitter
/// here, the managed shell script's twin logic and the legacy
/// reader in [`crate::git_events`] (HDB-107 minimized contract).
pub(crate) fn locator_argument_looks_like_value(value: &str) -> bool {
    value.contains("://")
        || value.starts_with('/')
        || value.starts_with('.')
        || value.ends_with(".git")
        || (value.contains('@') && value.contains(':'))
}

/// Raw locator material of a `pre-push` invocation: the URL
/// argument when present, otherwise the single argument, exactly
/// as the legacy reader derived it (HDB-81).
pub(crate) fn remote_locator_material(args: &[String]) -> &str {
    args.get(1).map_or_else(
        || args.first().map(String::as_str).unwrap_or_default(),
        String::as_str,
    )
}

/// Configured remote name of a `pre-push` invocation, when the
/// first argument is a name rather than a locator (HDB-81/107).
pub(crate) fn remote_name_of(args: &[String]) -> Option<String> {
    match (args.first().map(String::as_str), args.get(1)) {
        (Some(value), Some(_)) => Some(value.to_string()),
        (Some(value), None) if !locator_argument_looks_like_value(value) => Some(value.to_string()),
        _ => None,
    }
}

/// Digest identifying a remote locator without persisting it
/// (HDB-81/107). The v4 diary stores only this digest, never the
/// raw locator, so a credential-bearing URL cannot leak into it.
pub(crate) fn remote_locator_digest_of(material: &str) -> String {
    sha256_hex(material.as_bytes())
}

/// Minimized diary payload of one hook occurrence (HDB-107):
/// only the fields the consumer in [`crate::git_events`] needs,
/// never the full arguments or stdin. The managed shell script
/// writes the same fields; both emitters share this contract
/// under the v4 line version, while legacy v1/v2/v3 lines keep
/// their full `args=`/`stdin=` fields readable by the consumer.
fn minimized_payload_fields(
    hook: &str,
    args: &[String],
    stdin_flat: &str,
) -> Vec<(&'static str, String)> {
    match hook {
        "pre-push" => vec![
            (
                "remoteName",
                HookCheckoutCapture::flat(&remote_name_of(args).unwrap_or_default()),
            ),
            (
                "locatorDigest",
                remote_locator_digest_of(remote_locator_material(args)),
            ),
            ("refs", stdin_flat.to_string()),
        ],
        "post-checkout" => vec![
            (
                "newHead",
                HookCheckoutCapture::flat(args.get(1).map(String::as_str).unwrap_or_default()),
            ),
            (
                "fileOnly",
                if args.get(2).map(String::as_str) == Some("0") {
                    "1".to_string()
                } else {
                    "0".to_string()
                },
            ),
        ],
        "post-rewrite" => vec![
            (
                "command",
                HookCheckoutCapture::flat(args.first().map(String::as_str).unwrap_or_default()),
            ),
            ("rewrites", stdin_flat.to_string()),
        ],
        _ => Vec::new(),
    }
}

/// Records one brief event for a new occurrence in the local
/// hook event log (a minimized v4 line without checkout capture,
/// HDB-107).
///
/// Each call is a new occurrence: it mints a fresh `EventId`, so
/// calling again with identical content appends a second,
/// distinguishable line (HDB-106). Returns whether the event was
/// appended; an empty `pre-push` stdin appends nothing. To
/// re-record one known occurrence idempotently, use
/// [`record_hook_event_occurrence`] with its `EventId`.
pub fn record_hook_event(
    git_common_dir: &Path,
    hook: &str,
    head: &str,
    args: &[String],
    stdin: &[u8],
) -> Result<bool, GitHooksError> {
    Ok(record_hook_event_inner(
        git_common_dir,
        hook,
        head,
        args,
        stdin,
        None,
        &EventId::mint(),
    )?
    .recorded)
}

/// Records one brief minimized v4 event for a new occurrence
/// carrying the checkout destination captured at occurrence time
/// (HDB-80, HDB-106, HDB-107).
///
/// Each call mints a fresh `EventId`: the same commit or branch
/// switch in two linked worktrees, and two genuine occurrences
/// of equal content in one checkout, each record their own
/// occurrence line while sharing the semantic idempotency key.
/// This is the Rust twin of the managed shell script for a new
/// occurrence; to collapse a re-recording of an occurrence the
/// shell already wrote, pass its `EventId` to
/// [`record_hook_event_occurrence`].
pub fn record_hook_event_with_checkout(
    git_common_dir: &Path,
    hook: &str,
    head: &str,
    args: &[String],
    stdin: &[u8],
    capture: &HookCheckoutCapture,
) -> Result<bool, GitHooksError> {
    Ok(record_hook_event_inner(
        git_common_dir,
        hook,
        head,
        args,
        stdin,
        Some(capture),
        &EventId::mint(),
    )?
    .recorded)
}

/// Records one occurrence, or confirms it was already recorded.
///
/// The occurrence identity decides idempotency (HDB-106): when a
/// receipt for `event_id` already exists in the hook state, the
/// receipt reports `duplicate` and no second line is appended,
/// whatever the content now presented. The check is one receipt
/// lookup, never a scan of the event log, so recording stays
/// bounded as the log grows. The line is always the minimized
/// v4 shape (the managed-script shape, with or without a checkout
/// capture; HDB-107). An empty
/// `pre-push` stdin records nothing, mirroring the shell script:
/// a push that moves no ref is not a publication.
pub fn record_hook_event_occurrence(
    git_common_dir: &Path,
    hook: &str,
    head: &str,
    args: &[String],
    stdin: &[u8],
    capture: Option<&HookCheckoutCapture>,
    event_id: &EventId,
) -> Result<HookEventReceipt, GitHooksError> {
    record_hook_event_inner(git_common_dir, hook, head, args, stdin, capture, event_id)
}

fn record_hook_event_inner(
    git_common_dir: &Path,
    hook: &str,
    head: &str,
    args: &[String],
    stdin: &[u8],
    capture: Option<&HookCheckoutCapture>,
    event_id: &EventId,
) -> Result<HookEventReceipt, GitHooksError> {
    let idempotency_key = IdempotencyKey(match capture {
        None => event_digest(hook, head, args, stdin),
        Some(capture) => event_digest_v2(hook, head, args, stdin, capture),
    });
    let receipt = |recorded: bool, duplicate: bool| HookEventReceipt {
        event_id: event_id.clone(),
        idempotency_key: idempotency_key.clone(),
        recorded,
        duplicate,
    };
    if hook == "pre-push" && stdin.is_empty() {
        return Ok(receipt(false, false));
    }
    let dir = git_common_dir.join(HOOKS_STATE_DIR);
    create_dir(&dir)?;
    let receipts_dir = dir.join(HOOK_RECEIPTS_DIR);
    create_dir(&receipts_dir)?;
    let receipt_path = receipts_dir.join(event_id.as_str());
    if receipt_path.exists() {
        return Ok(receipt(false, true));
    }
    let stdin_flat = String::from_utf8_lossy(stdin)
        .replace('\n', ";")
        .replace(['\t', '\r'], " ");
    // Minimized v4 diary line (HDB-107): the full arguments and
    // stdin fed only the idempotency-key digest above; the line
    // itself carries just the fields the consumer needs.
    let mut line = format!(
        "v4\t{hook}\t{}\t{}\thead={head}",
        event_id.as_str(),
        idempotency_key.as_str()
    );
    for (key, value) in minimized_payload_fields(hook, args, &stdin_flat) {
        line.push_str(&format!("\t{key}={value}"));
    }
    if let Some(capture) = capture {
        line.push_str(&format!(
            "\tbranch={}\troot={}\tgitdir={}\tcommon={}\tdetached={}",
            HookCheckoutCapture::flat(&capture.branch),
            HookCheckoutCapture::flat(&capture.worktree_root),
            HookCheckoutCapture::flat(&capture.git_dir),
            HookCheckoutCapture::flat(&capture.common_dir),
            if capture.detached { "1" } else { "0" },
        ));
    }
    let log_path = dir.join(HOOK_EVENTS_FILE);
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|error| {
            GitHooksError::Message(format!(
                "cannot open hook event log {}: {error}",
                log_path.display()
            ))
        })?;
    file.write_all(format!("{line}\n").as_bytes())
        .map_err(|error| {
            GitHooksError::Message(format!(
                "cannot write hook event log {}: {error}",
                log_path.display()
            ))
        })?;
    drop(file);
    // The line is appended; the receipt is its bounded proof for
    // the next recording attempt. A racing recorder of the same
    // occurrence may already have claimed it: the duplicate line
    // that can then exist is collapsed again by consumers, which
    // key their effects by occurrence identity.
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&receipt_path)
    {
        Ok(mut receipt_file) => {
            receipt_file
                .write_all(
                    format!(
                        "{hook}\t{}\t{}\n",
                        event_id.as_str(),
                        idempotency_key.as_str()
                    )
                    .as_bytes(),
                )
                .map_err(|error| {
                    GitHooksError::Message(format!(
                        "cannot write hook event receipt {}: {error}",
                        receipt_path.display()
                    ))
                })?;
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(GitHooksError::Message(format!(
                "cannot create hook event receipt {}: {error}",
                receipt_path.display()
            )));
        }
    }
    Ok(receipt(true, false))
}

fn inspect_layout(layout: &RepoLayout, options: &HooksOptions) -> HooksStatus {
    let manifest = load_manifest(&manifest_path(layout));
    let hooks: Vec<HookStatus> = MANAGED_HOOKS
        .iter()
        .map(|name| {
            let target = layout.hooks_dir.join(name);
            let sidecar = layout.hooks_dir.join(previous_sidecar_name(name));
            let entry = manifest.hooks.get(*name);
            let previous_hook = entry.and_then(|value| value.previous.clone());
            let previous_present = symlink_present(&sidecar);
            let previous_missing = previous_hook.is_some() && !previous_present;
            let bytes = file_bytes(&target);
            let template = managed_hook_script(name).into_bytes();
            let state = match &bytes {
                None => {
                    if entry.is_some() {
                        HookState::ChangedSinceInstall
                    } else {
                        HookState::NotInstalled
                    }
                }
                Some(content) if *content == template => HookState::Installed,
                Some(content) => {
                    if entry.is_some() || contains_marker(content) {
                        HookState::ChangedSinceInstall
                    } else {
                        HookState::Foreign
                    }
                }
            };
            HookStatus {
                name: (*name).to_string(),
                path: target.display().to_string(),
                state,
                previous_hook,
                previous_present,
                previous_missing,
                changed_since_install: state == HookState::ChangedSinceInstall,
                executable: is_executable_file(&target),
            }
        })
        .collect();
    let log_path = event_log_path(layout);
    let event_count = fs::read_to_string(&log_path)
        .map(|content| {
            content
                .lines()
                .filter(|line| !line.trim().is_empty())
                .count()
        })
        .unwrap_or(0);
    HooksStatus {
        repository_root: layout.root.display().to_string(),
        hooks_dir: layout.hooks_dir.display().to_string(),
        core_hooks_path: layout.core_hooks_path.clone(),
        manager: layout.manager.kind,
        manager_detail: layout.manager.detail.clone(),
        integration_hint: layout.manager.integration_hint.clone(),
        bypass_git_hooks: options.bypass_git_hooks,
        hosted: options.hosted,
        hooks,
        manifest_path: if manifest_path(layout).is_file() {
            Some(manifest_path(layout).display().to_string())
        } else {
            None
        },
        event_log: log_path.display().to_string(),
        event_count,
    }
}

fn symlink_present(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Inspects the local hook chain without executing or writing hooks.
pub fn inspect_hooks(start: &Path, options: &HooksOptions) -> Result<HooksStatus, GitHooksError> {
    let layout = repo_layout(start)?;
    Ok(inspect_layout(&layout, options))
}

fn incompatible(layout: &RepoLayout) -> GitHooksError {
    GitHooksError::IncompatibleManager {
        manager: layout.manager.kind.to_string(),
        detail: layout.manager.detail.clone(),
        hint: layout.manager.integration_hint.clone(),
    }
}

/// Installs the delegating hook chain idempotently.
///
/// A second installation changes nothing: already-installed hooks are
/// reported as such, no second previous-hook sidecar is created, and
/// Git therefore invokes the chain (and any previous hook) only once
/// per operation. Installation refuses in the hosted profile, while
/// `bypass_git_hooks` is on, and under a detected manager unless
/// `options.integrate` explicitly opts into integration.
pub fn install_hooks(
    start: &Path,
    options: &HooksOptions,
) -> Result<HookInstallOutcome, GitHooksError> {
    if options.hosted {
        return Err(GitHooksError::HostedProfile);
    }
    if options.bypass_git_hooks {
        return Err(GitHooksError::Bypassed);
    }
    let layout = repo_layout(start)?;
    if layout.manager.kind != HookManagerKind::None && !options.integrate {
        return Err(incompatible(&layout));
    }
    let integrated = layout.manager.kind != HookManagerKind::None;
    let mut manifest = load_manifest(&manifest_path(&layout));
    manifest.version = 1;

    enum Plan {
        Fresh { preserve_previous: bool },
    }
    let mut plans: Vec<(&str, Plan)> = Vec::new();
    for name in MANAGED_HOOKS {
        let target = layout.hooks_dir.join(name);
        let sidecar = layout.hooks_dir.join(previous_sidecar_name(name));
        let template = managed_hook_script(name).into_bytes();
        if symlink_present(&target) {
            let content = file_bytes(&target).ok_or_else(|| GitHooksError::Conflict {
                path: target.display().to_string(),
                message: "hook file exists but cannot be read".to_string(),
            })?;
            if content == template {
                continue;
            }
            if contains_marker(&content) {
                return Err(GitHooksError::ChangedSinceInstall {
                    hook: name.to_string(),
                    path: target.display().to_string(),
                });
            }
            if symlink_present(&sidecar) {
                return Err(GitHooksError::Conflict {
                    path: sidecar.display().to_string(),
                    message: format!(
                        "previous-hook sidecar already exists while {name} is not installed; refusing to overwrite either file"
                    ),
                });
            }
            plans.push((
                name,
                Plan::Fresh {
                    preserve_previous: true,
                },
            ));
        } else {
            if symlink_present(&sidecar) {
                return Err(GitHooksError::Conflict {
                    path: sidecar.display().to_string(),
                    message: format!(
                        "orphan previous-hook sidecar exists without {name}; refusing to guess which file is current"
                    ),
                });
            }
            plans.push((
                name,
                Plan::Fresh {
                    preserve_previous: false,
                },
            ));
        }
    }
    // Include already-installed hooks in the report by re-checking.
    let status_before = inspect_layout(&layout, options);
    let mut outcome = HookInstallOutcome {
        hooks_dir: layout.hooks_dir.display().to_string(),
        manager: layout.manager.kind,
        integrated,
        installed: Vec::new(),
        already_installed: status_before
            .hooks
            .iter()
            .filter(|hook| hook.state == HookState::Installed)
            .map(|hook| hook.name.clone())
            .collect(),
        previous_preserved: Vec::new(),
    };
    create_dir(&layout.hooks_dir)?;
    for hook in status_before
        .hooks
        .iter()
        .filter(|hook| hook.state == HookState::Installed)
    {
        let previous = if hook.previous_present {
            Some(previous_sidecar_name(&hook.name))
        } else {
            hook.previous_hook.clone()
        };
        manifest.hooks.insert(
            hook.name.clone(),
            ManifestEntry {
                hash: sha256_hex(&managed_hook_script(&hook.name).into_bytes()),
                previous_hash: previous.as_deref().and_then(|sidecar| {
                    file_bytes(&layout.hooks_dir.join(sidecar)).map(|bytes| sha256_hex(&bytes))
                }),
                previous,
            },
        );
    }
    for (name, plan) in plans {
        let Plan::Fresh { preserve_previous } = plan;
        let target = layout.hooks_dir.join(name);
        let sidecar = layout.hooks_dir.join(previous_sidecar_name(name));
        let mut previous_name = None;
        let mut previous_hash = None;
        if preserve_previous {
            let bytes = file_bytes(&target);
            previous_hash = bytes.as_deref().map(sha256_hex);
            fs::rename(&target, &sidecar).map_err(|error| {
                GitHooksError::Message(format!(
                    "cannot preserve previous hook {} as {}: {error}",
                    target.display(),
                    sidecar.display()
                ))
            })?;
            previous_name = Some(previous_sidecar_name(name));
            outcome.previous_preserved.push(name.to_string());
        }
        let script = managed_hook_script(name);
        fs::write(&target, &script).map_err(|error| {
            GitHooksError::Message(format!("cannot write hook {}: {error}", target.display()))
        })?;
        make_executable(&target)?;
        manifest.hooks.insert(
            name.to_string(),
            ManifestEntry {
                hash: sha256_hex(script.as_bytes()),
                previous: previous_name,
                previous_hash,
            },
        );
        outcome.installed.push(name.to_string());
    }
    save_manifest(&manifest_path(&layout), &manifest)?;
    // Second installations must observe one chain: fold freshly
    // installed hooks out of already_installed duplicates.
    outcome
        .already_installed
        .retain(|name| !outcome.installed.contains(name));
    Ok(outcome)
}

/// Removes the managed chain, preserving everything foreign.
///
/// A hook whose content changed since installation is left byte-for-
/// byte untouched (sidecar included) and reported in `changed`; a
/// foreign hook that was never managed is reported in
/// `preserved_foreign`. Unchanged managed hooks are removed and
/// their previous hook, when one was preserved, is restored into
/// place. The local event log is retained as history.
pub fn uninstall_hooks(
    start: &Path,
    options: &HooksOptions,
) -> Result<HookUninstallOutcome, GitHooksError> {
    if options.hosted {
        return Err(GitHooksError::HostedProfile);
    }
    let layout = repo_layout(start)?;
    let mut manifest = load_manifest(&manifest_path(&layout));
    let mut outcome = HookUninstallOutcome {
        removed: Vec::new(),
        restored_previous: Vec::new(),
        preserved_foreign: Vec::new(),
        changed: Vec::new(),
        missing_previous: Vec::new(),
    };
    for name in MANAGED_HOOKS {
        let target = layout.hooks_dir.join(name);
        let sidecar = layout.hooks_dir.join(previous_sidecar_name(name));
        let entry = manifest.hooks.get(name).cloned();
        if !symlink_present(&target) {
            if entry.is_some() {
                let recorded_previous = entry.as_ref().and_then(|value| value.previous.clone());
                if recorded_previous.is_some() {
                    if symlink_present(&sidecar) {
                        fs::rename(&sidecar, &target).map_err(|error| {
                            GitHooksError::Message(format!(
                                "cannot restore previous hook {}: {error}",
                                target.display()
                            ))
                        })?;
                        outcome.restored_previous.push(name.to_string());
                    } else {
                        outcome.missing_previous.push(name.to_string());
                    }
                }
                manifest.hooks.remove(name);
                outcome.removed.push(name.to_string());
            }
            continue;
        }
        let content = file_bytes(&target).unwrap_or_default();
        let template = managed_hook_script(name).into_bytes();
        let managed = content == template;
        let looks_managed = managed || contains_marker(&content);
        if entry.is_some() && !managed {
            outcome.changed.push(name.to_string());
            continue;
        }
        if !looks_managed {
            outcome.preserved_foreign.push(name.to_string());
            continue;
        }
        if !managed {
            outcome.changed.push(name.to_string());
            continue;
        }
        fs::remove_file(&target).map_err(|error| {
            GitHooksError::Message(format!(
                "cannot remove managed hook {}: {error}",
                target.display()
            ))
        })?;
        let recorded_previous = entry
            .as_ref()
            .and_then(|value| value.previous.clone())
            .or_else(|| {
                if symlink_present(&sidecar) {
                    Some(previous_sidecar_name(name))
                } else {
                    None
                }
            });
        if recorded_previous.is_some() {
            if symlink_present(&sidecar) {
                fs::rename(&sidecar, &target).map_err(|error| {
                    GitHooksError::Message(format!(
                        "cannot restore previous hook {}: {error}",
                        target.display()
                    ))
                })?;
                outcome.restored_previous.push(name.to_string());
            } else {
                outcome.missing_previous.push(name.to_string());
            }
        }
        manifest.hooks.remove(name);
        outcome.removed.push(name.to_string());
    }
    let path = manifest_path(&layout);
    if manifest.hooks.is_empty() {
        let _ = fs::remove_file(&path);
    } else {
        save_manifest(&path, &manifest)?;
    }
    Ok(outcome)
}

/// Diagnoses the local hook chain without modifying it.
pub fn diagnose_hooks(
    start: &Path,
    options: &HooksOptions,
) -> Result<HookDoctorReport, GitHooksError> {
    let layout = repo_layout(start)?;
    let status = inspect_layout(&layout, options);
    let mut findings = Vec::new();
    let any_installed = status
        .hooks
        .iter()
        .any(|hook| hook.state == HookState::Installed);
    if status.manager != HookManagerKind::None && !any_installed {
        findings.push(HookFinding {
            code: "incompatible-manager".to_string(),
            hook: None,
            message: format!(
                "{} detected ({}). {}",
                status.manager, status.manager_detail, status.integration_hint
            ),
        });
    }
    if status.bypass_git_hooks && any_installed {
        findings.push(HookFinding {
            code: "bypass-mismatch".to_string(),
            hook: None,
            message: "bypass_git_hooks is enabled but managed hooks are installed; run `hodei-boards hooks uninstall` or turn the bypass policy off".to_string(),
        });
    }
    if status.hosted && any_installed {
        findings.push(HookFinding {
            code: "hosted-hooks-present".to_string(),
            hook: None,
            message: "managed hooks are present in a hosted profile; a hosted checkout must never execute tenant hook content".to_string(),
        });
    }
    for hook in &status.hooks {
        if hook.changed_since_install {
            findings.push(HookFinding {
                code: "changed-since-install".to_string(),
                hook: Some(hook.name.clone()),
                message: format!(
                    "hook {} at {} changed since installation and is preserved untouched; review it before reinstalling or uninstalling",
                    hook.name, hook.path
                ),
            });
        }
        if hook.previous_missing {
            findings.push(HookFinding {
                code: "missing-previous".to_string(),
                hook: Some(hook.name.clone()),
                message: format!(
                    "previous hook for {} ({}) is missing; uninstall cannot restore it",
                    hook.name,
                    hook.previous_hook.as_deref().unwrap_or_default()
                ),
            });
        }
        if hook.state == HookState::Installed && !hook.executable {
            findings.push(HookFinding {
                code: "not-executable".to_string(),
                hook: Some(hook.name.clone()),
                message: format!(
                    "managed hook {} at {} is not executable; Git will skip it",
                    hook.name, hook.path
                ),
            });
        }
    }
    // HDB-80: surface registry state that needs reconciliation
    // without running it here; doctor stays read-only.
    match crate::git_events::load_git_registry(&layout.common_dir) {
        Ok(links) => {
            let pending: Vec<&crate::git_events::GitLink> =
                links.iter().filter(|link| link.pending).collect();
            if !pending.is_empty() {
                findings.push(HookFinding {
                    code: "git-events-pending".to_string(),
                    hook: None,
                    message: format!(
                        "{} Git link(s) carry recoverable diagnostics (checkout drift or an unresolved merge); run `hodei-boards hooks reconcile` to revalidate them",
                        pending.len()
                    ),
                });
            }
        }
        Err(error) => findings.push(HookFinding {
            code: "git-events-corrupt".to_string(),
            hook: None,
            message: format!(
                "Git registry cannot be loaded ({error}); fix or remove it and run `hodei-boards hooks reconcile`"
            ),
        }),
    }
    Ok(HookDoctorReport { status, findings })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn managed_script_delegates_and_guards_hosted_and_bypass() {
        let script = managed_hook_script("pre-push");
        assert!(script.contains(MANAGED_HOOK_MARKER));
        assert!(script.contains("pre-push.hodei-boards-prev"));
        assert!(script.contains(HOSTED_MODE_ENV));
        assert!(script.contains(BYPASS_HOOKS_ENV));
        assert!(script.contains("\"$prev\" \"$@\""));
        assert!(script.contains("cat > \"$tmp\""));
    }

    #[test]
    fn managed_script_captures_checkout_destination_without_network() {
        let script = managed_hook_script("post-commit");
        for needle in [
            "symbolic-ref --short -q HEAD",
            "rev-parse --show-toplevel",
            "rev-parse --absolute-git-dir",
            "branch=%s",
            "root=%s",
            "gitdir=%s",
            "common=%s",
            "detached=%s",
            HOOK_FAILURES_FILE,
            "event-log-append-failed",
            HOOK_RECEIPTS_DIR,
            "v4\\t%s\\t%s\\t%s\\thead=%s%s\\tbranch=%s",
            "remoteName=%s",
            "locatorDigest=%s",
            "refs=%s",
            "newHead=%s",
            "fileOnly=%s",
            "command=%s",
            "rewrites=%s",
        ] {
            assert!(script.contains(needle), "script misses {needle}");
        }
        for forbidden in [
            "curl", "wget", "fetch", "pull", "git push", "clone", "nc ", "args=%s", "stdin=%s",
        ] {
            assert!(
                !script.contains(forbidden),
                "hook script must never wait on the network ({forbidden})"
            );
        }
        assert!(
            !script.contains("grep"),
            "recording must never scan the event log (HDB-106)"
        );
    }

    #[test]
    fn record_event_with_checkout_distinguishes_occurrences_and_collapses_replays() {
        let dir =
            std::env::temp_dir().join(format!("hodei-boards-hooks-v3-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let capture = HookCheckoutCapture {
            branch: "feature/task-1".to_string(),
            worktree_root: "/wt-a".to_string(),
            git_dir: "/clone/.git/worktrees/a".to_string(),
            common_dir: "/clone/.git".to_string(),
            detached: false,
        };
        let args: Vec<String> = Vec::new();
        // Two calls with identical content are two genuine
        // occurrences: two lines, distinct EventIds, one shared
        // semantic IdempotencyKey (HDB-106).
        assert!(record_hook_event_with_checkout(
            &dir,
            "post-commit",
            "head1",
            &args,
            b"",
            &capture
        )
        .expect("record"));
        assert!(record_hook_event_with_checkout(
            &dir,
            "post-commit",
            "head1",
            &args,
            b"",
            &capture
        )
        .expect("record again"));
        // The same commit in another linked worktree of the clone
        // is a different captured destination and records a third
        // occurrence with a different semantic key.
        let other = HookCheckoutCapture {
            worktree_root: "/wt-b".to_string(),
            git_dir: "/clone/.git/worktrees/b".to_string(),
            ..capture.clone()
        };
        assert!(
            record_hook_event_with_checkout(&dir, "post-commit", "head1", &args, b"", &other)
                .expect("record other checkout")
        );
        let log = fs::read_to_string(dir.join(HOOKS_STATE_DIR).join(HOOK_EVENTS_FILE))
            .expect("event log");
        assert_eq!(log.lines().count(), 3, "log: {log}");
        assert!(
            log.lines().all(|line| line.starts_with("v4\t")),
            "log: {log}"
        );
        assert!(
            log.lines()
                .all(|line| line.contains("\tbranch=feature/task-1\t")),
            "log: {log}"
        );
        let fields: Vec<Vec<&str>> = log.lines().map(|line| line.split('\t').collect()).collect();
        let event_ids: Vec<&str> = fields.iter().map(|line| line[2]).collect();
        let keys: Vec<&str> = fields.iter().map(|line| line[3]).collect();
        assert_ne!(
            event_ids[0], event_ids[1],
            "occurrences stay distinct: {log}"
        );
        assert_eq!(
            keys[0], keys[1],
            "equal content shares the semantic key: {log}"
        );
        assert_ne!(keys[0], keys[2], "another checkout keys differently: {log}");
        // Re-recording the first occurrence under its own EventId
        // collapses onto its receipt: no fourth line.
        let first = EventId::new(event_ids[0]).expect("valid recorded id");
        let replay = record_hook_event_occurrence(
            &dir,
            "post-commit",
            "head1",
            &args,
            b"",
            Some(&capture),
            &first,
        )
        .expect("replay occurrence");
        assert!(!replay.recorded && replay.duplicate, "receipt: {replay:?}");
        assert_eq!(replay.idempotency_key.as_str(), keys[0]);
        let after = fs::read_to_string(dir.join(HOOKS_STATE_DIR).join(HOOK_EVENTS_FILE))
            .expect("event log after replay");
        assert_eq!(after.lines().count(), 3, "log after replay: {after}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_event_appends_per_occurrence_and_skips_empty_pre_push() {
        let dir =
            std::env::temp_dir().join(format!("hodei-boards-hooks-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let args = vec!["origin".to_string()];
        let stdin = b"refs/heads/main abc refs/heads/main 000\n";
        assert!(record_hook_event(&dir, "pre-push", "head1", &args, stdin).expect("record"));
        // Identical content again is a new occurrence (HDB-106),
        // not a replay of the first one.
        assert!(record_hook_event(&dir, "pre-push", "head1", &args, stdin).expect("record again"));
        assert!(
            record_hook_event(&dir, "pre-push", "head2", &args, stdin).expect("record new head")
        );
        // An empty pre-push moves no ref and records nothing.
        assert!(!record_hook_event(&dir, "pre-push", "head2", &args, b"").expect("record empty"));
        let log = fs::read_to_string(dir.join(HOOKS_STATE_DIR).join(HOOK_EVENTS_FILE))
            .expect("event log");
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 3, "log: {log}");
        assert!(
            lines.iter().all(|line| line.starts_with("v4\tpre-push\t")),
            "log: {log}"
        );
        let event_of = |line: &str| line.split('\t').nth(2).expect("event id").to_string();
        assert_ne!(event_of(lines[0]), event_of(lines[1]), "log: {log}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_event_minimizes_pre_push_without_credential_url() {
        let dir =
            std::env::temp_dir().join(format!("hodei-boards-hooks-v4-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let capture = HookCheckoutCapture {
            branch: "feature/task-1".to_string(),
            worktree_root: "/wt-a".to_string(),
            git_dir: "/clone/.git/worktrees/a".to_string(),
            common_dir: "/clone/.git".to_string(),
            detached: false,
        };
        let url = "https://user:s3cr3tpass@host.invalid/private/repo.git";
        let args = vec!["origin".to_string(), url.to_string()];
        let stdin = b"refs/heads/main abc123 refs/heads/main 000;\n";
        assert!(
            record_hook_event_with_checkout(&dir, "pre-push", "head1", &args, stdin, &capture)
                .expect("record")
        );
        let log = fs::read_to_string(dir.join(HOOKS_STATE_DIR).join(HOOK_EVENTS_FILE))
            .expect("event log");
        let line = log.lines().next().expect("one line");
        assert!(line.starts_with("v4\tpre-push\t"), "log: {log}");
        assert!(line.contains("\tremoteName=origin\t"), "log: {log}");
        assert!(line.contains("refs/heads/main"), "log: {log}");
        for forbidden in [
            "s3cr3tpass",
            "host.invalid",
            "private/repo",
            "args=",
            "stdin=",
        ] {
            assert!(!line.contains(forbidden), "diary leaks {forbidden}: {log}");
        }
        // The semantic key is unchanged: it still digests the full
        // arguments and stdin, exactly as a v2 line for the same
        // content would (HDB-107 keeps the HDB-106 key material).
        let expected_key = event_digest_v2("pre-push", "head1", &args, stdin, &capture);
        let fields: Vec<&str> = line.split('\t').collect();
        assert_eq!(fields[3], expected_key, "log: {log}");
        assert!(
            line.contains(&format!("locatorDigest={}", sha256_hex(url.as_bytes()))),
            "log: {log}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn record_event_minimizes_checkout_and_rewrite_payloads() {
        let dir = std::env::temp_dir().join(format!(
            "hodei-boards-hooks-v4b-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let capture = HookCheckoutCapture {
            branch: "feature/task-1".to_string(),
            worktree_root: "/wt-a".to_string(),
            git_dir: "/clone/.git/worktrees/a".to_string(),
            common_dir: "/clone/.git".to_string(),
            detached: false,
        };
        let checkout_args = vec!["prev000".to_string(), "new111".to_string(), "1".to_string()];
        assert!(record_hook_event_with_checkout(
            &dir,
            "post-checkout",
            "new111",
            &checkout_args,
            b"",
            &capture
        )
        .expect("record checkout"));
        let rewrite_args = vec!["rebase".to_string()];
        assert!(record_hook_event_with_checkout(
            &dir,
            "post-rewrite",
            "head9",
            &rewrite_args,
            b"old1 new1\n",
            &capture
        )
        .expect("record rewrite"));
        let log = fs::read_to_string(dir.join(HOOKS_STATE_DIR).join(HOOK_EVENTS_FILE))
            .expect("event log");
        let lines: Vec<&str> = log.lines().collect();
        assert_eq!(lines.len(), 2, "log: {log}");
        assert!(lines[0].starts_with("v4\tpost-checkout\t"), "log: {log}");
        assert!(lines[0].contains("\tnewHead=new111\t"), "log: {log}");
        assert!(lines[0].contains("\tfileOnly=0"), "log: {log}");
        assert!(!lines[0].contains("prev000"), "log: {log}");
        assert!(lines[1].starts_with("v4\tpost-rewrite\t"), "log: {log}");
        assert!(lines[1].contains("\tcommand=rebase\t"), "log: {log}");
        assert!(lines[1].contains("\trewrites=old1 new1"), "log: {log}");
        for line in &lines {
            assert!(!line.contains("args="), "log: {log}");
            assert!(!line.contains("stdin="), "log: {log}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn event_id_validation_rejects_unsafe_values() {
        for invalid in ["", ".", "..", "a/b", "a\\b", "a b", "a\tb"] {
            assert!(EventId::new(invalid).is_err(), "must reject {invalid:?}");
        }
        assert!(EventId::new("evt-123-abc_DEF.1").is_ok());
        assert_ne!(EventId::mint(), EventId::mint(), "mints never repeat");
    }
}
