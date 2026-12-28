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
//!
//! The implementation is split by reason to change into private
//! submodules: `template` (the managed delegating scripts),
//! `chain` (repository layout, manifest and chain inspection),
//! `installation` (reversible install and uninstall) and
//! `diagnostics` (status and doctor findings). This module keeps
//! the public facade: constants, shared types and errors, the
//! occurrence identity and recorder (HDB-106/107, unchanged),
//! and the re-exports the submodules coordinate through.

mod chain;
mod diagnostics;
mod installation;
mod template;

#[cfg(test)]
mod tests;

pub use diagnostics::{diagnose_hooks, inspect_hooks};
pub use installation::{install_hooks, uninstall_hooks};
pub use template::managed_hook_script;

use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::locks::sha256_hex;

use chain::create_dir;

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
