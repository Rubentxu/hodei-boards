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

/// Default recipe runtime image (must already exist locally; the
/// executor never pulls).
pub const DEFAULT_IMAGE: &str = "docker.io/library/python:3.12-slim";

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
    /// so detection failures stay testable.
    #[must_use]
    pub fn with_runtime(podman: impl Into<PathBuf>, image: impl Into<String>) -> Self {
        Self {
            podman: podman.into(),
            image: image.into(),
            sequence: AtomicU64::new(0),
            last_label: Mutex::new(None),
        }
    }

    /// Detects the default executor: podman on PATH and the default
    /// image present locally (never pulled).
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

impl SandboxExecutor for PodmanExecutor {
    fn name(&self) -> &'static str {
        "podman"
    }

    fn available(&self) -> bool {
        self.binary_present() && self.image_present()
    }

    fn run(
        &self,
        program: &str,
        input: &[u8],
        limits: &SandboxLimits,
        cancel: &CancellationFlag,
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
        let label = self.next_label();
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
    let tasks: Vec<Value> = filtered
        .tasks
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
