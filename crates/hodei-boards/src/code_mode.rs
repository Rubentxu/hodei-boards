//! Isolated Code Mode execution over authorized hosted queries
//! (HDB-91 / DIST-API3).
//!
//! A Code Mode recipe is a small program that composes authorized
//! read operations over an already-authorized snapshot and returns
//! only the final result, so a caller pays the context cost of the
//! answer instead of every intermediate payload. The recipe never
//! re-decides permissions: the trusted loader and
//! [`crate::hosted::HostedQueryService`] apply the CLA filter
//! (`filter_owned`) on the host first, and only the visible records
//! cross into the sandbox as data.
//!
//! Execution is delegated to a [`crate::code_mode::SandboxExecutor`] port compatible
//! with OpenSandbox-style isolated runtimes. The composed adapter
//! here runs the recipe in an ephemeral Podman container with no
//! network, a read-only root filesystem, dropped capabilities, a
//! nobody user, no host environment and no project checkout mounted,
//! bounded by hard CPU, wall-time, memory and output limits. When
//! no executor is composed or available, the service reports
//! [`crate::code_mode::CodeModeError::ExecutorUnavailable`]; it never falls back to
//! executing recipe code in the host process.
//!
//! Writes never happen inside the sandbox: the container holds no
//! writable path to any store, the prelude exposes read helpers
//! only, and task changes keep flowing through the separate
//! preview/apply proposal path of [`crate::task_changes`]. A
//! cancelled run kills and reaps its container before returning.
//!
//! The default executor image is pinned by manifest digest
//! (HDB-282 / KUBE-27), never by mutable tag alone, and the
//! executor only reports availability when the local image
//! digest verifies against the pin, the podman version meets
//! [`MIN_PODMAN_VERSION`] and podman runs rootless. A missing
//! runtime or an unverified image fails closed through
//! [`PodmanExecutor::check_environment`]: the recipe is not run
//! anywhere, least of all in the host process, and support is
//! not announced. The distributable offline declaration of the
//! same pins lives in `deploy/code-mode/manifest.json` and is
//! cross-checked against these constants by tests.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::hosted::{filter_owned, HostedAuthorizer, HostedCorpus, HostedError, HostedReadiness};
use crate::hosted_isolation::CancellationFlag;
use hodei_authz::VerifiedContext;
use hodei_boards_backlog::task::Task;

/// Default simultaneous recipe runs admitted by the hosted
/// service (HDB-307 AC5). Matches the team worker default so the
/// service bound is the effective outer bound, not only the
/// worker's inner one; excess runs fail with
/// [`SandboxError::QuotaExceeded`] before any load or spawn.
pub const MAX_CONCURRENT_CODE_MODE_RUNS: usize = 2;

/// Counting semaphore for Code Mode runs at the service seam
/// (HDB-307 AC5). [`CodeModeRunLimiter::try_acquire`] grants a
/// permit while fewer than the limit runs are in flight; the
/// permit releases its slot on drop, including cancellation.
#[derive(Debug)]
pub struct CodeModeRunLimiter {
    in_flight: Mutex<usize>,
    limit: usize,
}

/// One admitted Code Mode run slot (HDB-307 AC5).
#[derive(Debug)]
pub struct CodeModeRunPermit {
    limiter: Arc<CodeModeRunLimiter>,
}

impl CodeModeRunLimiter {
    /// Builds a limiter admitting at most `limit` simultaneous
    /// runs (clamped to at least one).
    #[must_use]
    pub fn new(limit: usize) -> Self {
        Self {
            in_flight: Mutex::new(0),
            limit: limit.max(1),
        }
    }

    /// Simultaneous-run bound currently enforced.
    #[must_use]
    pub fn limit(&self) -> usize {
        self.limit
    }

    /// Runs currently admitted.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        *self.in_flight.lock().expect("code mode limiter lock")
    }

    /// Takes one run slot, or `None` when the bound is reached.
    /// Never blocks: excess is a typed rejection, not a queue.
    pub fn try_acquire(self: &Arc<Self>) -> Option<CodeModeRunPermit> {
        let mut in_flight = self.in_flight.lock().expect("code mode limiter lock");
        if *in_flight >= self.limit {
            return None;
        }
        *in_flight += 1;
        Some(CodeModeRunPermit {
            limiter: Arc::clone(self),
        })
    }
}

impl Drop for CodeModeRunPermit {
    fn drop(&mut self) {
        if let Ok(mut in_flight) = self.limiter.in_flight.lock() {
            *in_flight = in_flight.saturating_sub(1);
        }
    }
}

/// Hard bounds of one sandboxed recipe run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxLimits {
    /// Wall-clock bound; exceeding it kills the run.
    pub wall: Duration,
    /// CPU bound in millicores (1000 = one full core).
    pub cpu_millicores: u32,
    /// Memory bound in bytes; swap is disabled at the same value.
    pub memory_bytes: u64,
    /// Maximum captured stdout bytes; exceeding it kills the run.
    pub max_output_bytes: u64,
    /// Maximum recipe-input bytes admitted before spawning.
    pub max_input_bytes: u64,
}

impl Default for SandboxLimits {
    fn default() -> Self {
        Self {
            wall: Duration::from_secs(10),
            cpu_millicores: 500,
            memory_bytes: 256 * 1024 * 1024,
            max_output_bytes: 1024 * 1024,
            max_input_bytes: 8 * 1024 * 1024,
        }
    }
}

impl SandboxLimits {
    /// Small bounds for tests that exercise exhaustion quickly.
    #[must_use]
    pub fn for_tests() -> Self {
        Self {
            wall: Duration::from_secs(5),
            cpu_millicores: 500,
            memory_bytes: 128 * 1024 * 1024,
            max_output_bytes: 64 * 1024,
            max_input_bytes: 4 * 1024 * 1024,
        }
    }

    /// Overrides the wall-clock bound.
    #[must_use]
    pub fn with_wall(mut self, wall: Duration) -> Self {
        self.wall = wall;
        self
    }

    /// Overrides the memory bound in bytes.
    #[must_use]
    pub fn with_memory_bytes(mut self, value: u64) -> Self {
        self.memory_bytes = value;
        self
    }

    /// Overrides the captured-output bound in bytes.
    #[must_use]
    pub fn with_max_output_bytes(mut self, value: u64) -> Self {
        self.max_output_bytes = value;
        self
    }

    /// Observable JSON form of the limits (safe to expose and log).
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "wallSeconds": self.wall.as_secs(),
            "cpuMillicores": self.cpu_millicores,
            "memoryBytes": self.memory_bytes,
            "maxOutputBytes": self.max_output_bytes,
            "maxInputBytes": self.max_input_bytes,
        })
    }
}

/// Failure of one sandboxed run. Variants carry no recipe output, no
/// environment values and no record content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxError {
    /// No executor is composed, or the configured runtime or image
    /// is absent. The caller must report unavailability, never run
    /// the recipe in-process.
    ExecutorUnavailable,
    /// The recipe text itself is rejected before any spawn.
    InvalidRecipe,
    /// The input snapshot exceeds the admitted input bound.
    InputTooLarge,
    /// Captured output exceeded the output bound; the run was killed.
    OutputTooLarge,
    /// The wall-clock bound elapsed; the run was killed and reaped.
    WallTimeExceeded,
    /// The owner cancelled; the run was killed and reaped.
    Cancelled,
    /// The container runtime could not be spawned.
    SpawnFailed,
    /// The recipe exited with a failure status.
    ExecutionFailed,
    /// The requested limits exceed the executor's admitted quotas
    /// (team worker profile, HDB-289); nothing was spawned.
    QuotaExceeded,
}

impl std::fmt::Display for SandboxError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::ExecutorUnavailable => "sandbox executor unavailable",
            Self::InvalidRecipe => "invalid code mode recipe",
            Self::InputTooLarge => "code mode input exceeds limit",
            Self::OutputTooLarge => "code mode output exceeds limit",
            Self::WallTimeExceeded => "code mode wall time exceeded",
            Self::Cancelled => "code mode run cancelled",
            Self::SpawnFailed => "sandbox executor spawn failed",
            Self::ExecutionFailed => "code mode execution failed",
            Self::QuotaExceeded => "code mode quota exceeded",
        })
    }
}

impl std::error::Error for SandboxError {}

/// Failure of a Code Mode recipe run at the service seam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeModeError {
    /// No sandbox executor is composed or available. Reported
    /// explicitly; no in-process fallback ever runs the recipe.
    ExecutorUnavailable,
    /// The recipe text is rejected before execution.
    InvalidRecipe,
    /// The sandbox rejected the run (limits, cancellation, exit).
    Sandbox(SandboxError),
    /// The authorized snapshot could not be produced.
    Hosted(HostedError),
    /// The recipe finished but its output is not one JSON value.
    OutputNotJson,
}

impl std::fmt::Display for CodeModeError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExecutorUnavailable => formatter.write_str("code mode executor unavailable"),
            Self::InvalidRecipe => formatter.write_str("invalid code mode recipe"),
            Self::Sandbox(error) => write!(formatter, "{error}"),
            Self::Hosted(error) => write!(formatter, "{error}"),
            Self::OutputNotJson => formatter.write_str("code mode output is not JSON"),
        }
    }
}

impl std::error::Error for CodeModeError {}

impl From<SandboxError> for CodeModeError {
    fn from(error: SandboxError) -> Self {
        match error {
            SandboxError::ExecutorUnavailable => Self::ExecutorUnavailable,
            other => Self::Sandbox(other),
        }
    }
}

impl From<HostedError> for CodeModeError {
    fn from(error: HostedError) -> Self {
        Self::Hosted(error)
    }
}

/// Captured result of one successful sandboxed run.
#[derive(Debug, Clone)]
pub struct SandboxRun {
    /// Raw stdout bytes, within the output bound.
    pub stdout: Vec<u8>,
    /// Composed-operation invocations observed by the prelude.
    pub calls: u64,
}

/// Isolated recipe executor port (OpenSandbox-compatible shape):
/// ephemeral, resource-bounded, no ambient access. Implementations
/// must never execute recipe code in the host process.
pub trait SandboxExecutor: Send + Sync {
    /// Stable diagnostic name of this executor.
    fn name(&self) -> &'static str;

    /// Whether the runtime this executor needs is actually present.
    fn available(&self) -> bool;

    /// Runs `program` with `input` on stdin under `limits`. The
    /// program's stdout is captured up to the output bound. When
    /// `cancel` is set, the run is killed and reaped and
    /// [`SandboxError::Cancelled`] is returned.
    fn run(
        &self,
        program: &str,
        input: &[u8],
        limits: &SandboxLimits,
        cancel: &CancellationFlag,
    ) -> Result<SandboxRun, SandboxError>;
}

/// Executor that always reports unavailability. Composed adapters
/// use it as the explicit no-executor default.
#[derive(Debug, Default)]
pub struct UnavailableExecutor;

impl SandboxExecutor for UnavailableExecutor {
    fn name(&self) -> &'static str {
        "unavailable"
    }

    fn available(&self) -> bool {
        false
    }

    fn run(
        &self,
        _program: &str,
        _input: &[u8],
        _limits: &SandboxLimits,
        _cancel: &CancellationFlag,
    ) -> Result<SandboxRun, SandboxError> {
        Err(SandboxError::ExecutorUnavailable)
    }
}

/// Fixed Python prelude prepended to every recipe. It loads the
/// authorized snapshot from stdin and exposes read-only composed
/// helpers; there is deliberately no write, network or environment
/// helper. The epilogue reports the helper invocation count on
/// stderr for measurement.
const PRELUDE: &str = r#"import json as _json, sys as _sys
_data = _json.load(_sys.stdin)
_calls = [0]
def tasks():
    _calls[0] += 1
    return _data.get('tasks') or []
def task_count():
    _calls[0] += 1
    return len(_data.get('tasks') or [])
def get_task(task_id):
    _calls[0] += 1
    for _t in (_data.get('tasks') or []):
        if _t.get('id') == task_id:
            return _t
    return None
def public_task(t):
    return {'id': t['id'], 'title': t['title'], 'status': t['status'], 'priority': t.get('priority'), 'readiness': t['readiness']}
def emit(value):
    print(_json.dumps(value, separators=(',', ':')))
"#;

/// Epilogue appended after the recipe program.
const EPILOGUE: &str = "\nprint('HDB91_CALLS=' + str(_calls[0]), file=_sys.stderr)\n";

/// Upper bound on the combined prelude+recipe argv payload.
const MAX_PROGRAM_BYTES: usize = 1024 * 1024;

/// Container label key identifying Code Mode sessions.
pub const SESSION_LABEL_KEY: &str = "hdb91-session";

/// Manifest digest pinned for the recipe runtime image
/// (HDB-282 / KUBE-27). This is the digest `podman images
/// --digests` reports for `python:3.12-slim` (the manifest list
/// digest, portable across architectures); the per-architecture
/// manifest digest also appears in the local image RepoDigests
/// and is accepted by verification. Rotating the pin means
/// recording the new digest here and in
/// `deploy/code-mode/manifest.json` together.
pub const PINNED_IMAGE_DIGEST: &str =
    "sha256:d348349087e79cfc52b4a3eda389c62ff9cee8f71f01cafb9e0f4e3e7eb70c14";

/// CPython version observed inside the pinned image
/// (`python3 --version` by digest). Recorded for the offline
/// package inventory; the digest above is the identity, this
/// is only its human-readable consequence.
pub const PINNED_PYTHON_VERSION: &str = "3.12.16";

/// Minimum podman version for Code Mode execution. The floor
/// covers the flags and inspect fields the executor relies on
/// (`--pull=never`, `--pids-limit`, `--security-opt`, image
/// inspect `RepoDigests`); older runtimes fail closed.
pub const MIN_PODMAN_VERSION: (u32, u32, u32) = (4, 0, 0);

/// Default recipe runtime image, pinned by digest (must already
/// exist locally with a matching digest; the executor never
/// pulls). A tag-only reference is unverified by construction
/// and reports [`SandboxError::ExecutorUnavailable`].
pub const DEFAULT_IMAGE: &str =
    "docker.io/library/python:3.12-slim@sha256:d348349087e79cfc52b4a3eda389c62ff9cee8f71f01cafb9e0f4e3e7eb70c14";

/// Stable reason codes reported by
/// [`PodmanExecutor::check_environment`] when the environment is
/// not ready. The offline checker in `deploy/code-mode/check.py`
/// emits the same codes.
pub mod environment_reasons {
    /// The podman binary is not on PATH (or not at the configured path).
    pub const PODMAN_MISSING: &str = "podman_missing";
    /// `podman --version` output could not be parsed.
    pub const PODMAN_VERSION_UNKNOWN: &str = "podman_version_unknown";
    /// The podman version is below [`crate::code_mode::MIN_PODMAN_VERSION`].
    pub const PODMAN_TOO_OLD: &str = "podman_too_old";
    /// Podman reports a rootful daemon (`Security.Rootless` is false).
    pub const NOT_ROOTLESS: &str = "not_rootless";
    /// Rootless detection itself failed or was unparseable.
    pub const ROOTLESS_UNKNOWN: &str = "rootless_unknown";
    /// No local image matches the configured reference.
    pub const IMAGE_MISSING: &str = "image_missing";
    /// The configured reference carries no `sha256:` digest pin.
    pub const IMAGE_UNPINNED: &str = "image_unpinned";
    /// A local image exists but its digest does not match the pin.
    pub const IMAGE_DIGEST_MISMATCH: &str = "image_digest_mismatch";
}

/// Outcome of the Code Mode environment check (HDB-282). The
/// check only probes the runtime (version, rootless mode, image
/// presence and digest); it never runs a recipe. `ready` is true
/// only when every requirement holds, so an unverified
/// environment is reported without announcing support.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeModeEnvironment {
    /// Configured podman binary path or name.
    pub podman: String,
    /// Whether the podman binary is present.
    pub binary_present: bool,
    /// Parsed podman version, when detection succeeded.
    pub podman_version: Option<(u32, u32, u32)>,
    /// Whether podman reports rootless mode, when detected.
    pub rootless: Option<bool>,
    /// Configured image reference.
    pub image: String,
    /// Whether a local image matches the configured reference.
    pub image_present: bool,
    /// Whether the local image digest matches the pin.
    pub image_verified: bool,
    /// Whether every requirement holds.
    pub ready: bool,
    /// Stable reason codes explaining a not-ready environment.
    pub reasons: Vec<String>,
}

impl CodeModeEnvironment {
    /// Observable JSON form of the environment report (no recipe
    /// output, no environment values, no secrets).
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "podman": self.podman,
            "binaryPresent": self.binary_present,
            "podmanVersion": self.podman_version.map(|(major, minor, patch)| {
                format!("{major}.{minor}.{patch}")
            }),
            "minimumPodmanVersion": format!(
                "{}.{}.{}",
                MIN_PODMAN_VERSION.0, MIN_PODMAN_VERSION.1, MIN_PODMAN_VERSION.2
            ),
            "rootless": self.rootless,
            "image": self.image,
            "pinnedDigest": pinned_digest_of(&self.image).map(|hex| format!("sha256:{hex}")),
            "imagePresent": self.image_present,
            "imageVerified": self.image_verified,
            "ready": self.ready,
            "reasons": self.reasons,
        })
    }
}

/// Extracts the pinned `sha256:` hex digest (64 lowercase hex
/// chars, without prefix) from an image reference, when present
/// and well formed. Tag-only references and other algorithms
/// return `None` (unpinned).
#[must_use]
pub fn pinned_digest_of(image: &str) -> Option<String> {
    let (_, digest) = image.rsplit_once('@')?;
    let hex = digest.strip_prefix("sha256:")?;
    if hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

/// Parses a podman version triple from `podman --version`
/// output such as `podman version 6.2.1`. Missing minor/patch
/// components pad to zero; unparseable output returns `None`.
#[must_use]
pub fn parse_podman_version(output: &str) -> Option<(u32, u32, u32)> {
    for token in output.split_whitespace() {
        let candidate = token.trim_matches(|c: char| c == '"' || c == ',');
        let candidate = candidate.strip_prefix('v').unwrap_or(candidate);
        if !candidate.starts_with(|c: char| c.is_ascii_digit()) {
            continue;
        }
        let mut parts: Vec<u32> = Vec::new();
        let mut well_formed = true;
        for part in candidate.split('.') {
            let digits: String = part.chars().take_while(char::is_ascii_digit).collect();
            if digits.is_empty() {
                well_formed = false;
                break;
            }
            match digits.parse::<u32>() {
                Ok(value) => parts.push(value),
                Err(_) => {
                    well_formed = false;
                    break;
                }
            }
        }
        if well_formed && !parts.is_empty() {
            return Some((
                parts.first().copied().unwrap_or(0),
                parts.get(1).copied().unwrap_or(0),
                parts.get(2).copied().unwrap_or(0),
            ));
        }
    }
    None
}

/// Whether a `podman image inspect` JSON document (array of one
/// image object, as printed without `--format`) carries the
/// pinned digest in its `RepoDigests` or `Digest` fields.
#[must_use]
pub fn inspect_digest_matches(inspect_json: &Value, pinned_hex: &str) -> bool {
    fn digest_hex(value: &str) -> Option<String> {
        value
            .rsplit_once('@')
            .map_or(
                Some(value.strip_prefix("sha256:").unwrap_or(value)),
                |(head, tail)| {
                    let _ = head;
                    Some(tail.strip_prefix("sha256:").unwrap_or(tail))
                },
            )
            .map(|hex| hex.to_ascii_lowercase())
    }
    let objects: Vec<&Value> = match inspect_json {
        Value::Array(items) => items.iter().collect(),
        single => vec![single],
    };
    objects.iter().any(|object| {
        let in_repodigests = object
            .get("RepoDigests")
            .and_then(Value::as_array)
            .is_some_and(|entries| {
                entries
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|entry| digest_hex(entry).is_some_and(|hex| hex == pinned_hex))
            });
        let in_digest = object
            .get("Digest")
            .and_then(Value::as_str)
            .and_then(digest_hex)
            .is_some_and(|hex| hex == pinned_hex);
        in_repodigests || in_digest
    })
}

/// Podman-backed [`SandboxExecutor`]: one ephemeral container per
/// run, no network, read-only rootfs, dropped capabilities, nobody
/// user, tmpfs scratch, no host environment, no checkout mount, and
/// hard memory/CPU/pids bounds. The image is never pulled; a missing
/// runtime or image reports [`SandboxError::ExecutorUnavailable`].
pub struct PodmanExecutor {
    podman: PathBuf,
    image: String,
    sequence: AtomicU64,
    last_label: Mutex<Option<String>>,
}

impl std::fmt::Debug for PodmanExecutor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PodmanExecutor")
            .field("podman", &self.podman)
            .field("image", &self.image)
            .finish_non_exhaustive()
    }
}

impl Default for PodmanExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl PodmanExecutor {
    /// Builds an executor over the `podman` binary on PATH and the
    /// default local image.
    #[must_use]
    pub fn new() -> Self {
        Self {
            podman: PathBuf::from("podman"),
            image: DEFAULT_IMAGE.to_string(),
            sequence: AtomicU64::new(0),
            last_label: Mutex::new(None),
        }
    }

    /// Builds an executor for an explicit podman binary and image,
    /// so detection failures stay testable. The image reference
    /// must carry a `sha256:` digest pin to ever become
    /// available; a tag-only reference reports
    /// [`environment_reasons::IMAGE_UNPINNED`] and fails closed.
    #[must_use]
    pub fn with_runtime(podman: impl Into<PathBuf>, image: impl Into<String>) -> Self {
        Self {
            podman: podman.into(),
            image: image.into(),
            sequence: AtomicU64::new(0),
            last_label: Mutex::new(None),
        }
    }

    /// Detects the default executor: podman on PATH, the pinned
    /// default image present locally with a matching digest
    /// (never pulled), a supported podman version and rootless
    /// mode. See [`PodmanExecutor::check_environment`].
    #[must_use]
    pub fn detect() -> Self {
        Self::new()
    }

    /// Label value of the most recent run, for diagnostics and for
    /// proving that no session container survives a cancellation.
    #[must_use]
    pub fn last_session_label(&self) -> Option<String> {
        self.last_label.lock().ok().and_then(|label| label.clone())
    }

    fn binary_present(&self) -> bool {
        if self.podman.is_absolute() {
            return self.podman.is_file();
        }
        std::env::var_os("PATH").is_some_and(|paths| {
            std::env::split_paths(&paths).any(|dir| dir.join(&self.podman).is_file())
        })
    }

    fn image_present(&self) -> bool {
        Command::new(&self.podman)
            .args(["image", "exists", &self.image])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn podman_version(&self) -> Option<(u32, u32, u32)> {
        let output = Command::new(&self.podman)
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        parse_podman_version(&String::from_utf8_lossy(&output.stdout))
    }

    fn rootless(&self) -> Option<bool> {
        let output = Command::new(&self.podman)
            .args(["info", "--format", "{{.Host.Security.Rootless}}"])
            .stdin(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        match String::from_utf8_lossy(&output.stdout).trim() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        }
    }

    fn image_verified(&self) -> bool {
        let Some(pinned_hex) = pinned_digest_of(&self.image) else {
            return false;
        };
        let output = Command::new(&self.podman)
            .args(["image", "inspect", &self.image])
            .stdin(Stdio::null())
            .output();
        let Ok(output) = output else {
            return false;
        };
        if !output.status.success() {
            return false;
        }
        serde_json::from_slice::<Value>(&output.stdout)
            .is_ok_and(|document| inspect_digest_matches(&document, &pinned_hex))
    }

    /// Probes the local environment without running any recipe:
    /// podman presence, version floor, rootless mode, image
    /// presence and digest verification against the configured
    /// pin. The report is `ready` only when every requirement
    /// holds; otherwise it carries stable reason codes so the
    /// caller can report unavailability honestly instead of
    /// announcing support or executing on the host.
    #[must_use]
    pub fn check_environment(&self) -> CodeModeEnvironment {
        let binary_present = self.binary_present();
        let mut reasons: Vec<String> = Vec::new();
        let podman_version = if binary_present {
            let version = self.podman_version();
            match version {
                Some(found) if found >= MIN_PODMAN_VERSION => {}
                Some(_) => reasons.push(environment_reasons::PODMAN_TOO_OLD.to_string()),
                None => reasons.push(environment_reasons::PODMAN_VERSION_UNKNOWN.to_string()),
            }
            version
        } else {
            reasons.push(environment_reasons::PODMAN_MISSING.to_string());
            None
        };
        let rootless = if binary_present {
            let detected = self.rootless();
            match detected {
                Some(true) => {}
                Some(false) => reasons.push(environment_reasons::NOT_ROOTLESS.to_string()),
                None => reasons.push(environment_reasons::ROOTLESS_UNKNOWN.to_string()),
            }
            detected
        } else {
            None
        };
        let pinned = pinned_digest_of(&self.image);
        let image_present = binary_present && self.image_present();
        let image_verified = binary_present && image_present && self.image_verified();
        if binary_present {
            if !image_present {
                reasons.push(environment_reasons::IMAGE_MISSING.to_string());
            } else if pinned.is_none() {
                reasons.push(environment_reasons::IMAGE_UNPINNED.to_string());
            } else if !image_verified {
                reasons.push(environment_reasons::IMAGE_DIGEST_MISMATCH.to_string());
            }
        }
        CodeModeEnvironment {
            podman: self.podman.to_string_lossy().into_owned(),
            binary_present,
            podman_version,
            rootless,
            image: self.image.clone(),
            image_present,
            image_verified,
            ready: reasons.is_empty(),
            reasons,
        }
    }

    fn next_label(&self) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let sequence = self.sequence.fetch_add(1, Ordering::SeqCst);
        format!("{nanos}-{sequence}-{}", std::process::id())
    }

    /// Stops and removes every container of one session label.
    /// Killing the `podman run` client alone can leave the
    /// container alive, so the label lookup is the guarantee that
    /// a cancelled run leaves nothing behind. SIGKILL is used
    /// directly: container PID 1 ignores SIGTERM unless the
    /// workload installs a handler, which would burn the full
    /// stop grace on every cancellation.
    fn cleanup_session(&self, label: &str) {
        let filter = format!("label={SESSION_LABEL_KEY}={label}");
        let listed = Command::new(&self.podman)
            .args(["ps", "-a", "-q", "--filter", &filter])
            .stdin(Stdio::null())
            .output();
        let Ok(listed) = listed else {
            return;
        };
        let text = String::from_utf8_lossy(&listed.stdout);
        let ids: Vec<&str> = text
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        if ids.is_empty() {
            return;
        }
        let _ = Command::new(&self.podman)
            .args(["kill", "-s", "KILL"])
            .args(&ids)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = Command::new(&self.podman)
            .args(["rm", "-f"])
            .args(&ids)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    /// Terminates the podman client, reaps it, then removes the
    /// session container by label.
    fn terminate(&self, child: &mut std::process::Child, label: &str) {
        let _ = child.kill();
        let _ = child.wait();
        self.cleanup_session(label);
    }
}

impl PodmanExecutor {
    /// Runs one recipe under a caller-chosen session label
    /// (HDB-289): the separate team worker assigns the label before
    /// the run so the parent process can observe the container
    /// (`podman ps --filter label=…`) and sweep it by label if the
    /// worker dies mid-run. Labels must be non-empty, at most 128
    /// characters and use `[A-Za-z0-9._-]`; anything else is
    /// rejected as an invalid recipe before any spawn. The trait
    /// [`SandboxExecutor::run`] delegates here with a generated
    /// label, so both paths share exactly one hardened spawn.
    pub fn run_with_session_label(
        &self,
        program: &str,
        input: &[u8],
        limits: &SandboxLimits,
        cancel: &CancellationFlag,
        session_label: &str,
    ) -> Result<SandboxRun, SandboxError> {
        if !valid_session_label(session_label) {
            return Err(SandboxError::InvalidRecipe);
        }
        self.run_labeled(program, input, limits, cancel, session_label)
    }

    fn run_labeled(
        &self,
        program: &str,
        input: &[u8],
        limits: &SandboxLimits,
        cancel: &CancellationFlag,
        label: &str,
    ) -> Result<SandboxRun, SandboxError> {
        if program.trim().is_empty() {
            return Err(SandboxError::InvalidRecipe);
        }
        let full_program = format!("{PRELUDE}{program}{EPILOGUE}");
        if full_program.len() > MAX_PROGRAM_BYTES {
            return Err(SandboxError::InvalidRecipe);
        }
        if input.len() as u64 > limits.max_input_bytes {
            return Err(SandboxError::InputTooLarge);
        }
        if !self.available() {
            return Err(SandboxError::ExecutorUnavailable);
        }
        if cancel.is_cancelled() {
            return Err(SandboxError::Cancelled);
        }
        let label = label.to_string();
        if let Ok(mut slot) = self.last_label.lock() {
            *slot = Some(label.clone());
        }
        let memory = limits.memory_bytes.to_string();
        let cpus = format!("{:.2}", f64::from(limits.cpu_millicores) / 1000.0);
        let mut command = Command::new(&self.podman);
        command
            .args([
                "run",
                "--rm",
                "-i",
                "--pull=never",
                "--network=none",
                "--read-only",
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--pids-limit=64",
                "--user=65534:65534",
                "--tmpfs",
                "/tmp:rw,noexec,nosuid,size=16m",
                "-e",
                "HOME=/tmp",
                "-e",
                "PYTHONDONTWRITEBYTECODE=1",
                "-e",
                "PYTHONNOUSERSITE=1",
            ])
            .arg(format!("--memory={memory}"))
            .arg(format!("--memory-swap={memory}"))
            .arg(format!("--cpus={cpus}"))
            .arg(format!("--label={SESSION_LABEL_KEY}={label}"))
            .arg(&self.image)
            .args(["python3", "-c", &full_program])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|_| SandboxError::SpawnFailed)?;
        let mut stdin = child.stdin.take().ok_or(SandboxError::SpawnFailed)?;
        let mut stdout = child.stdout.take().ok_or(SandboxError::SpawnFailed)?;
        let mut stderr = child.stderr.take().ok_or(SandboxError::SpawnFailed)?;
        let input_owned = input.to_vec();
        let writer = std::thread::spawn(move || {
            let _ = stdin.write_all(&input_owned);
            let _ = stdin.flush();
        });
        let overflow = Arc::new(AtomicBool::new(false));
        let reader_overflow = Arc::clone(&overflow);
        let output_cap = limits.max_output_bytes as usize;
        let reader = std::thread::spawn(move || {
            let mut captured: Vec<u8> = Vec::new();
            let mut buffer = [0u8; 8192];
            loop {
                match stdout.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        let chunk = &buffer[..read];
                        if captured.len() + chunk.len() > output_cap {
                            reader_overflow.store(true, Ordering::SeqCst);
                        } else {
                            captured.extend_from_slice(chunk);
                        }
                    }
                }
            }
            captured
        });
        let stderr_reader = std::thread::spawn(move || {
            let mut captured: Vec<u8> = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                match stderr.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        if captured.len() < 64 * 1024 {
                            captured
                                .extend_from_slice(&buffer[..read.min(64 * 1024 - captured.len())]);
                        }
                    }
                }
            }
            String::from_utf8_lossy(&captured).into_owned()
        });
        let deadline = Instant::now() + limits.wall;
        let mut kill_reason: Option<SandboxError> = None;
        let mut exit_status: Option<std::process::ExitStatus> = None;
        loop {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit_status = Some(status);
                    break;
                }
                Ok(None) => {
                    let reason = if cancel.is_cancelled() {
                        Some(SandboxError::Cancelled)
                    } else if overflow.load(Ordering::SeqCst) {
                        Some(SandboxError::OutputTooLarge)
                    } else if Instant::now() >= deadline {
                        Some(SandboxError::WallTimeExceeded)
                    } else {
                        None
                    };
                    match reason {
                        Some(reason) => {
                            kill_reason = Some(reason);
                            self.terminate(&mut child, &label);
                            break;
                        }
                        None => std::thread::sleep(Duration::from_millis(10)),
                    }
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(SandboxError::SpawnFailed);
                }
            }
        }
        let captured = reader.join().unwrap_or_default();
        let stderr_text = stderr_reader.join().unwrap_or_default();
        let _ = writer.join();
        if let Some(reason) = kill_reason {
            return Err(reason);
        }
        if overflow.load(Ordering::SeqCst) {
            return Err(SandboxError::OutputTooLarge);
        }
        if cancel.is_cancelled() {
            return Err(SandboxError::Cancelled);
        }
        if !exit_status.is_some_and(|status| status.success()) {
            return Err(SandboxError::ExecutionFailed);
        }
        Ok(SandboxRun {
            stdout: captured,
            calls: parse_call_count(&stderr_text),
        })
    }
}

impl SandboxExecutor for PodmanExecutor {
    fn name(&self) -> &'static str {
        "podman"
    }

    fn available(&self) -> bool {
        // Fail closed (HDB-282): availability requires the full
        // environment check — podman present, version floor,
        // rootless mode and a digest-verified local image.
        self.check_environment().ready
    }

    fn run(
        &self,
        program: &str,
        input: &[u8],
        limits: &SandboxLimits,
        cancel: &CancellationFlag,
    ) -> Result<SandboxRun, SandboxError> {
        let label = self.next_label();
        self.run_labeled(program, input, limits, cancel, &label)
    }
}

/// Whether a caller-chosen session label is safe to embed in a
/// podman `--label` argument and a `label=` filter (HDB-289).
#[must_use]
pub fn valid_session_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 128
        && label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Extracts the last `HDB91_CALLS=<n>` marker from captured stderr.
fn parse_call_count(stderr_text: &str) -> u64 {
    stderr_text
        .lines()
        .rev()
        .filter_map(|line| line.trim().strip_prefix("HDB91_CALLS="))
        .find_map(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(0)
}

/// Reference read recipe: the first five unlockable (ready) tasks
/// in public projection form. Ready means the hosted readiness
/// verdict over the visible corpus (`is_ready`); selection and
/// projection run inside the sandbox, authorization before it.
pub const UNLOCKABLE_RECIPE: &str = "\
ready = [public_task(t) for t in tasks() if t['readiness']['isReady']]\n\
emit(ready[:5])\n";

/// Cost accounting of one Code Mode run, measured on the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeModeMeasurement {
    /// Executor that ran the recipe.
    pub executor: String,
    /// Composed-operation invocations observed by the prelude.
    pub calls: u64,
    /// Authorized snapshot bytes sent to the sandbox.
    pub input_bytes: u64,
    /// Result bytes returned by the sandbox.
    pub output_bytes: u64,
    /// Bytes the equivalent direct queries would have returned: the
    /// full visible records of the returned tasks.
    pub direct_bytes: u64,
    /// Context bytes saved against the direct equivalent.
    pub context_saved_bytes: u64,
}

impl CodeModeMeasurement {
    /// Observable JSON form of the measurement.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "executor": self.executor,
            "calls": self.calls,
            "inputBytes": self.input_bytes,
            "outputBytes": self.output_bytes,
            "directBytes": self.direct_bytes,
            "contextSavedBytes": self.context_saved_bytes,
        })
    }
}

/// Result of one Code Mode recipe run.
#[derive(Debug, Clone)]
pub struct CodeModeRun {
    /// The single JSON value the recipe emitted.
    pub results: Value,
    /// Host-measured cost of the run.
    pub measurement: CodeModeMeasurement,
}

/// Public projection of one task, shared by the sandbox prelude and
/// the host-side direct-query equivalent so both sides compare the
/// same shape.
#[must_use]
pub fn public_task_value(task: &Task, readiness: &HostedReadiness) -> Value {
    json!({
        "id": task.id,
        "title": task.title,
        "status": task.status,
        "priority": task.priority,
        "readiness": {
            "isReady": readiness.is_ready,
            "isBlocked": readiness.is_blocked,
            "visibleBlocking": readiness.visible_blocking,
            "hiddenOrMissingCount": readiness.hidden_or_missing_count,
            "explanation": readiness.explanation,
        },
    })
}

/// Full snapshot record of one visible task (public projection plus
/// the readable body fields a direct per-task query would return).
fn snapshot_task_value(task: &Task, readiness: &HostedReadiness) -> Value {
    let mut value = public_task_value(task, readiness);
    if let Value::Object(map) = &mut value {
        map.insert("description".to_string(), json!(task.description));
        map.insert("dependencies".to_string(), json!(task.dependencies));
        map.insert("assignee".to_string(), json!(task.assignee));
        // Additive archived mark (HDB-362 correction): the snapshot
        // input includes archived visible tasks, so each record
        // states its own archived state for the recipe to filter on.
        map.insert("archived".to_string(), json!(task.archived));
    }
    value
}

/// Builds the authorized snapshot JSON fed to the sandbox. Filtering
/// is the hosted CLA filter; nothing withheld crosses the boundary.
#[must_use]
pub fn build_code_mode_input(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &crate::hosted::TrustedScope,
    corpus: &HostedCorpus,
) -> Value {
    let filtered = filter_owned(authorizer, context, scope, corpus);
    // Parity (HDB-362): the sandbox input lists the visible tasks in
    // the shared core's global manual board order. The input is the
    // GLOBAL list, archived tasks included and marked with
    // `archived: true` on each record: filtering those marks out
    // yields exactly the GUI global board page-walk sequence, while
    // reading the input unfiltered observes archived rows the board
    // never shows. Code Mode stays a full-snapshot surface: no
    // cursor is ported here.
    let configured = crate::query_core::configured_statuses(&corpus.config);
    let mut ordered: Vec<Task> = filtered.tasks.clone();
    crate::query_core::sort_board_tasks(&mut ordered, &configured);
    let tasks: Vec<Value> = ordered
        .iter()
        .map(|task| {
            let readiness = crate::hosted::hosted_readiness(task, &filtered.tasks, &corpus.config);
            snapshot_task_value(task, &readiness)
        })
        .collect();
    json!({
        "tasks": tasks,
        "config": {
            "taskPrefix": corpus.config.task_prefix,
            "statuses": corpus.config.statuses,
        },
    })
}

/// Runs one recipe over the authorized snapshot of `corpus` through
/// `executor`. A missing or unavailable executor is an explicit
/// [`CodeModeError::ExecutorUnavailable`], never an in-process
/// fallback. The returned `direct_bytes` measurement serializes the
/// unlockable-recipe equivalent (first five ready projections) that
/// a direct query would have produced.
pub fn run_recipe(
    authorizer: &HostedAuthorizer,
    context: &VerifiedContext,
    scope: &crate::hosted::TrustedScope,
    corpus: &HostedCorpus,
    executor: Option<&dyn SandboxExecutor>,
    recipe: &str,
    limits: &SandboxLimits,
    cancel: &CancellationFlag,
) -> Result<CodeModeRun, CodeModeError> {
    let Some(executor) = executor else {
        return Err(CodeModeError::ExecutorUnavailable);
    };
    if !executor.available() {
        return Err(CodeModeError::ExecutorUnavailable);
    }
    if recipe.trim().is_empty() {
        return Err(CodeModeError::InvalidRecipe);
    }
    let input = build_code_mode_input(authorizer, context, scope, corpus);
    let input_bytes =
        serde_json::to_vec(&input).map_err(|_| CodeModeError::Hosted(HostedError::Storage))?;
    let run = executor
        .run(recipe, &input_bytes, limits, cancel)
        .map_err(CodeModeError::from)?;
    let results: Value =
        serde_json::from_slice(&run.stdout).map_err(|_| CodeModeError::OutputNotJson)?;
    // Direct-equivalent cost: the full visible records of the same
    // five ready tasks the reference recipe returns, serialized as
    // direct per-task queries would have returned them.
    let filtered = filter_owned(authorizer, context, scope, corpus);
    let direct: Vec<Value> = filtered
        .tasks
        .iter()
        .filter_map(|task| {
            let readiness = crate::hosted::hosted_readiness(task, &filtered.tasks, &corpus.config);
            readiness
                .is_ready
                .then(|| snapshot_task_value(task, &readiness))
        })
        .take(5)
        .collect();
    let direct_bytes = serde_json::to_vec(&direct).map_or(0, |bytes| bytes.len() as u64);
    let output_bytes = run.stdout.len() as u64;
    Ok(CodeModeRun {
        results,
        measurement: CodeModeMeasurement {
            executor: executor.name().to_string(),
            calls: run.calls,
            input_bytes: input_bytes.len() as u64,
            output_bytes,
            direct_bytes,
            context_saved_bytes: direct_bytes.saturating_sub(output_bytes),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pinned_digest_requires_well_formed_sha256() {
        assert_eq!(
            pinned_digest_of(DEFAULT_IMAGE).as_deref(),
            Some("d348349087e79cfc52b4a3eda389c62ff9cee8f71f01cafb9e0f4e3e7eb70c14")
        );
        assert_eq!(
            pinned_digest_of("docker.io/library/python:3.12-slim"),
            None,
            "tag-only references are unpinned"
        );
        assert_eq!(pinned_digest_of("img@sha256:abc"), None, "short digest");
        assert_eq!(
            pinned_digest_of(
                "img@sha512:d348349087e79cfc52b4a3eda389c62ff9cee8f71f01cafb9e0f4e3e7eb70c14"
            ),
            None,
            "only sha256 pins are accepted"
        );
        assert_eq!(
            pinned_digest_of(
                "img@sha256:D348349087E79CFC52B4A3EDA389C62FF9CEE8F71F01CAFB9E0F4E3E7EB70C14"
            )
            .as_deref(),
            Some("d348349087e79cfc52b4a3eda389c62ff9cee8f71f01cafb9e0f4e3e7eb70c14"),
            "hex case is normalized"
        );
    }

    #[test]
    fn podman_version_parsing_pads_and_rejects_garbage() {
        assert_eq!(
            parse_podman_version("podman version 6.2.1"),
            Some((6, 2, 1))
        );
        assert_eq!(parse_podman_version("podman version 4.0"), Some((4, 0, 0)));
        assert_eq!(
            parse_podman_version("podman version v5.1.2"),
            Some((5, 1, 2))
        );
        assert_eq!(parse_podman_version("no numbers here"), None);
        assert_eq!(parse_podman_version(""), None);
        assert!(parse_podman_version("podman version 6.2.1") > Some(MIN_PODMAN_VERSION));
        assert!(!(parse_podman_version("podman version 3.4.2") >= Some(MIN_PODMAN_VERSION)));
    }

    #[test]
    fn inspect_digest_matches_repodigests_and_digest_fields() {
        let pinned = "d348349087e79cfc52b4a3eda389c62ff9cee8f71f01cafb9e0f4e3e7eb70c14";
        let hit = json!([{
            "RepoDigests": [
                "docker.io/library/python@sha256:c0f2c86bffc717a7b42cb53ff6022ff5f51f25f355ef496fca4b06b316e78fcd",
                format!("docker.io/library/python@sha256:{pinned}"),
            ],
            "Digest": "sha256:c0f2c86bffc717a7b42cb53ff6022ff5f51f25f355ef496fca4b06b316e78fcd",
        }]);
        assert!(inspect_digest_matches(&hit, pinned));
        let digest_field_hit = json!([{
            "RepoDigests": ["docker.io/library/python@sha256:0000000000000000000000000000000000000000000000000000000000000000"],
            "Digest": format!("sha256:{pinned}"),
        }]);
        assert!(inspect_digest_matches(&digest_field_hit, pinned));
        let miss = json!([{
            "RepoDigests": ["docker.io/library/python@sha256:0000000000000000000000000000000000000000000000000000000000000000"],
            "Digest": "sha256:0000000000000000000000000000000000000000000000000000000000000000",
        }]);
        assert!(!inspect_digest_matches(&miss, pinned));
        assert!(!inspect_digest_matches(&json!([]), pinned));
        assert!(!inspect_digest_matches(&json!({}), pinned));
    }

    #[test]
    fn run_limiter_bounds_concurrency_and_releases_on_drop() {
        // HDB-307 AC5: the service semaphore admits at most the
        // bound, rejects excess without queueing, and frees the
        // slot when the permit drops.
        let limiter = Arc::new(CodeModeRunLimiter::new(MAX_CONCURRENT_CODE_MODE_RUNS));
        assert_eq!(limiter.limit(), MAX_CONCURRENT_CODE_MODE_RUNS);
        let mut permits = Vec::new();
        for _ in 0..MAX_CONCURRENT_CODE_MODE_RUNS {
            permits.push(limiter.try_acquire().expect("slot within bound"));
        }
        assert_eq!(limiter.in_flight(), MAX_CONCURRENT_CODE_MODE_RUNS);
        assert!(
            limiter.try_acquire().is_none(),
            "excess must be rejected, not queued"
        );
        drop(permits.pop());
        assert_eq!(limiter.in_flight(), MAX_CONCURRENT_CODE_MODE_RUNS - 1);
        assert!(limiter.try_acquire().is_some(), "slot reusable after drop");
        // Zero clamps to one so a misconfigured bound never wedges.
        let clamped = Arc::new(CodeModeRunLimiter::new(0));
        assert_eq!(clamped.limit(), 1);
        let _held = clamped.try_acquire().expect("clamped slot");
        assert!(clamped.try_acquire().is_none());
    }

    #[test]
    fn missing_runtime_environment_fails_closed_without_probing() {
        let executor = PodmanExecutor::with_runtime("/nonexistent-hdb282/podman", DEFAULT_IMAGE);
        let report = executor.check_environment();
        assert!(!report.ready);
        assert!(!report.binary_present);
        assert_eq!(report.reasons, vec!["podman_missing".to_string()]);
        assert!(!executor.available());
        assert_eq!(
            executor
                .run(
                    UNLOCKABLE_RECIPE,
                    b"{}",
                    &SandboxLimits::for_tests(),
                    &CancellationFlag::new(),
                )
                .unwrap_err(),
            SandboxError::ExecutorUnavailable
        );
    }
}
