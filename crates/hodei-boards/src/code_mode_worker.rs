//! Separate team Code Mode worker process (HDB-289 / KUBE-28).
//!
//! The team server (`serve-team`, HDB-281) never executes recipes
//! itself. When the operator enables the optional Code Mode profile
//! (`--code-mode`), the server composes a
//! [`WorkerSandboxExecutor`]: a [`SandboxExecutor`] adapter whose
//! runs execute in a *separate operating-system process* — the
//! `code-mode-worker` subcommand of this same binary, speaking
//! JSON-lines over stdio — which in turn drives the hardened
//! [`PodmanExecutor`](crate::code_mode::PodmanExecutor) of HDB-282.
//! The recipe contract is unchanged; only the process boundary
//! moves, so the server process holds no Podman runtime, no image
//! store access and no recipe code execution of its own.
//!
//! Isolation that crosses the boundary, and what never does:
//!
//! - The parent spawns the worker with a cleared environment
//!   (only `PATH`, `HOME`, `XDG_RUNTIME_DIR`, `USER` and `LANG`
//!   pass through), so server credentials in environment variables
//!   reach neither the worker nor — through the worker's executor,
//!   which never forwards host environment — the sandbox.
//! - The sandbox itself keeps every HDB-282 guarantee: pinned
//!   digest image, `--network=none`, read-only rootfs, dropped
//!   capabilities, `no-new-privileges`, a nobody user, bounded
//!   tmpfs, no checkout or PVC mount, hard CPU/memory/pids/output
//!   bounds and secrets outside the container environment. There
//!   is no host socket (Podman or Docker) inside the sandbox and
//!   no direct access to the project volume: the recipe arrives
//!   as one stdio frame and only its bounded JSON output returns.
//! - Cancellation travels as a `cancel` frame; the worker flags
//!   the run and its executor kills and reaps the container before
//!   reporting. Each run carries a caller-assigned session label,
//!   the worker verifies no container with that label survives
//!   (bounded poll), and the parent sweeps by label as a fallback
//!   if the worker dies mid-run. Deletion is therefore guaranteed
//!   on success, failure, wall-time, quota rejection and cancel.
//!
//! Fail-closed profile (AC2): the profile is enabled only when it
//! was requested *and* the worker's environment check
//! ([`PodmanExecutor::check_environment`](crate::code_mode::PodmanExecutor::check_environment))
//! reports `ready`. Otherwise [`TeamCodeModeProfile`] reports
//! `enabled: false` with the stable reason codes, the team server
//! composes no executor, and recipe runs answer
//! `ExecutorUnavailable` — never an in-process fallback.
//!
//! Quotas: the worker admits a run only when every requested
//! limit fits the configured [`WorkerQuotas`] ceilings and fewer
//! than `max_concurrent` runs are in flight; anything else is
//! rejected before spawn with [`SandboxError::QuotaExceeded`].
//!
//! Audit: the worker appends one JSON record per run to its audit
//! file (`--audit-file`, or the team server's audit file when
//! composed there) — stderr otherwise — carrying the recipe
//! SHA-256, input/output
//! byte counts, calls, limits, outcome, duration, session label
//! and cleanup verification — never recipe text, input records,
//! output content or credentials. The actor side of the trail
//! lives at the service seam (see
//! `HostedQueryService::with_code_mode_audit`), where the verified
//! principal is known.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use crate::code_mode::{
    valid_session_label, CodeModeEnvironment, PodmanExecutor, SandboxError, SandboxExecutor,
    SandboxLimits, SandboxRun, DEFAULT_IMAGE,
};
use crate::hosted_isolation::CancellationFlag;

/// CLI subcommand that runs the worker process.
pub const WORKER_SUBCOMMAND: &str = "code-mode-worker";

/// Version of the stdio JSON-lines worker protocol.
pub const WORKER_PROTOCOL_VERSION: u32 = 1;

/// Reason code when the profile was never requested.
pub const REASON_NOT_REQUESTED: &str = "not_requested";
/// Reason code when the worker process cannot be reached.
pub const REASON_WORKER_UNAVAILABLE: &str = "worker_unavailable";

/// Help text for `code-mode-worker`.
pub const WORKER_HELP: &str = "Usage: hodei-boards code-mode-worker [options]\n\nRun the separate team Code Mode worker (HDB-289): a distinct process that executes recipes through the pinned, hardened Podman backend (HDB-282) and speaks JSON-lines over stdio to the team server. The server never executes recipes itself.\n\nOptions:\n  --check                    Print the team profile JSON and exit 0 only when the execution environment verifies (ready); exit 1 otherwise\n  --podman <path>            Podman binary (default: podman)\n  --image <reference>        Recipe image reference; must carry the sha256 digest pin (default: pinned python image)\n  --audit-file <path>        Append one JSON audit record per run to this file\n  --quota-wall-seconds <n>   Maximum admitted wall seconds per run (default 10)\n  --quota-cpu-millicores <n> Maximum admitted CPU millicores (default 500)\n  --quota-memory-bytes <n>   Maximum admitted memory bytes (default 268435456)\n  --quota-output-bytes <n>   Maximum admitted captured output bytes (default 1048576)\n  --quota-input-bytes <n>    Maximum admitted input bytes (default 8388608)\n  --max-concurrent <n>       Maximum simultaneous runs in this worker (default 2)\n  -h, --help                 Display this help\n\nProtocol (one JSON object per line on stdin/stdout):\n  ping  -> pong with environment readiness, reasons and quotas\n  run   -> started frame, then one result frame (bounded stdout as hex)\n  cancel-> flags the run; its result frame reports the cancellation\n\nWithout --check the worker serves until stdin closes. Malformed\nframes answer an error frame and never kill the worker. No frame,\naudit record or log line carries recipe text, record content,\nrecipe output or credentials.\n";

/// Upper bounds the worker admits per run (HDB-289 quotas). A run
/// whose requested [`SandboxLimits`] exceed any ceiling is
/// rejected before spawn; the concurrency ceiling rejects excess
/// simultaneous runs immediately (no queue).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerQuotas {
    /// Maximum admitted wall-clock bound per run.
    pub max_wall: Duration,
    /// Maximum admitted CPU millicores per run.
    pub max_cpu_millicores: u32,
    /// Maximum admitted memory bytes per run.
    pub max_memory_bytes: u64,
    /// Maximum admitted captured-output bytes per run.
    pub max_output_bytes: u64,
    /// Maximum admitted input bytes per run.
    pub max_input_bytes: u64,
    /// Maximum simultaneous runs inside this worker process.
    pub max_concurrent: usize,
}

impl Default for WorkerQuotas {
    fn default() -> Self {
        let limits = SandboxLimits::default();
        Self {
            max_wall: limits.wall,
            max_cpu_millicores: limits.cpu_millicores,
            max_memory_bytes: limits.memory_bytes,
            max_output_bytes: limits.max_output_bytes,
            max_input_bytes: limits.max_input_bytes,
            max_concurrent: 2,
        }
    }
}

impl WorkerQuotas {
    /// Whether `limits` fits every per-run ceiling.
    #[must_use]
    pub fn admits(&self, limits: &SandboxLimits) -> bool {
        limits.wall <= self.max_wall
            && limits.cpu_millicores <= self.max_cpu_millicores
            && limits.memory_bytes <= self.max_memory_bytes
            && limits.max_output_bytes <= self.max_output_bytes
            && limits.max_input_bytes <= self.max_input_bytes
    }

    /// Observable JSON form of the quotas (safe to expose and log).
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "wallMillis": self.max_wall.as_millis(),
            "wallSeconds": self.max_wall.as_secs(),
            "cpuMillicores": self.max_cpu_millicores,
            "memoryBytes": self.max_memory_bytes,
            "maxOutputBytes": self.max_output_bytes,
            "maxInputBytes": self.max_input_bytes,
            "maxConcurrent": self.max_concurrent,
        })
    }
}

/// Team Code Mode profile verdict (HDB-289, AC2). `enabled` is
/// true only when the profile was requested and the execution
/// environment verified ready; the reason codes say exactly which
/// requirement failed otherwise, and support is never announced
/// for a disabled profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamCodeModeProfile {
    /// Whether the operator requested the team Code Mode profile.
    pub requested: bool,
    /// Whether the profile is actually enabled.
    pub enabled: bool,
    /// Whether the execution environment verified ready.
    pub ready: bool,
    /// Stable reason codes explaining a disabled profile.
    pub reasons: Vec<String>,
    /// Environment report JSON (no secrets), when probed.
    pub environment: Option<Value>,
    /// Worker quotas the profile admits runs under.
    pub quotas: WorkerQuotas,
}

impl TeamCodeModeProfile {
    /// Evaluates the profile over a probed environment.
    #[must_use]
    pub fn evaluate(
        requested: bool,
        environment: &CodeModeEnvironment,
        quotas: WorkerQuotas,
    ) -> Self {
        let ready = environment.ready;
        Self {
            requested,
            enabled: requested && ready,
            ready,
            reasons: environment.reasons.clone(),
            environment: Some(environment.to_json()),
            quotas,
        }
    }

    /// Profile for a deployment that never requested Code Mode:
    /// disabled by construction, no environment is probed.
    #[must_use]
    pub fn disabled_not_requested(quotas: WorkerQuotas) -> Self {
        Self {
            requested: false,
            enabled: false,
            ready: false,
            reasons: vec![REASON_NOT_REQUESTED.to_string()],
            environment: None,
            quotas,
        }
    }

    /// Observable JSON form of the profile (safe to expose).
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "surface": "code-mode-team",
            "protocol": WORKER_PROTOCOL_VERSION,
            "requested": self.requested,
            "enabled": self.enabled,
            "ready": self.ready,
            "reasons": self.reasons,
            "quotas": self.quotas.to_json(),
            "environment": self.environment,
        })
    }
}

/// Stable wire token for a [`SandboxError`] (worker protocol and
/// audit records). Tokens never carry recipe or record content.
#[must_use]
pub fn sandbox_error_token(error: &SandboxError) -> &'static str {
    match error {
        SandboxError::ExecutorUnavailable => "executor_unavailable",
        SandboxError::InvalidRecipe => "invalid_recipe",
        SandboxError::InputTooLarge => "input_too_large",
        SandboxError::OutputTooLarge => "output_too_large",
        SandboxError::WallTimeExceeded => "wall_time_exceeded",
        SandboxError::Cancelled => "cancelled",
        SandboxError::SpawnFailed => "spawn_failed",
        SandboxError::ExecutionFailed => "execution_failed",
        SandboxError::QuotaExceeded => "quota_exceeded",
    }
}

/// Inverse of [`sandbox_error_token`]; unknown tokens map to the
/// generic execution failure, never to a success-shaped error.
#[must_use]
pub fn sandbox_error_from_token(token: &str) -> SandboxError {
    match token {
        "executor_unavailable" => SandboxError::ExecutorUnavailable,
        "invalid_recipe" => SandboxError::InvalidRecipe,
        "input_too_large" => SandboxError::InputTooLarge,
        "output_too_large" => SandboxError::OutputTooLarge,
        "wall_time_exceeded" => SandboxError::WallTimeExceeded,
        "cancelled" => SandboxError::Cancelled,
        "spawn_failed" => SandboxError::SpawnFailed,
        "quota_exceeded" => SandboxError::QuotaExceeded,
        _ => SandboxError::ExecutionFailed,
    }
}

/// Lowercase hex encoding used for binary frame payloads.
#[must_use]
pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// Decodes lowercase/uppercase hex; odd lengths and non-hex
/// characters return `None`.
#[must_use]
pub fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let hi = (bytes[index] as char).to_digit(16)?;
        let lo = (bytes[index + 1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
        index += 2;
    }
    Some(out)
}

/// Wire form of [`SandboxLimits`] (millisecond wall precision).
#[must_use]
pub fn limits_to_json(limits: &SandboxLimits) -> Value {
    json!({
        "wallMillis": limits.wall.as_millis(),
        "cpuMillicores": limits.cpu_millicores,
        "memoryBytes": limits.memory_bytes,
        "maxOutputBytes": limits.max_output_bytes,
        "maxInputBytes": limits.max_input_bytes,
    })
}

/// Inverse of [`limits_to_json`]; any missing or mistyped field
/// returns `None` (the caller answers `invalid_recipe`).
#[must_use]
pub fn limits_from_json(value: &Value) -> Option<SandboxLimits> {
    Some(SandboxLimits {
        wall: Duration::from_millis(value.get("wallMillis")?.as_u64()?),
        cpu_millicores: u32::try_from(value.get("cpuMillicores")?.as_u64()?).ok()?,
        memory_bytes: value.get("memoryBytes")?.as_u64()?,
        max_output_bytes: value.get("maxOutputBytes")?.as_u64()?,
        max_input_bytes: value.get("maxInputBytes")?.as_u64()?,
    })
}

/// Ids of every container (running or stopped) carrying exactly
/// this session label. `None` means the listing itself failed, so
/// cleanup counts as unverified, never as verified.
#[must_use]
pub fn label_containers(podman: &Path, label: &str) -> Option<Vec<String>> {
    let filter = format!("label={}={label}", crate::code_mode::SESSION_LABEL_KEY);
    let output = Command::new(podman)
        .args(["ps", "-a", "-q", "--filter", &filter])
        .stdin(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(ToString::to_string)
            .collect(),
    )
}

/// Best-effort sweep of every container carrying `label`: SIGKILL
/// then forced removal. Used by the parent only on catastrophic
/// paths (worker death or unresponsive worker); the worker's own
/// executor cleanup is the primary guarantee.
pub fn cleanup_label_by_podman(podman: &Path, label: &str) {
    let Some(ids) = label_containers(podman, label) else {
        return;
    };
    if ids.is_empty() {
        return;
    }
    let _ = Command::new(podman)
        .args(["kill", "-s", "KILL"])
        .args(&ids)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    let _ = Command::new(podman)
        .args(["rm", "-f"])
        .args(&ids)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Bounded poll until no container carries `label` any more.
fn wait_label_gone(podman: &Path, label: &str, bound: Duration) -> bool {
    let started = Instant::now();
    loop {
        match label_containers(podman, label) {
            Some(ids) if ids.is_empty() => return true,
            _ => {}
        }
        if started.elapsed() >= bound {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Configuration of one worker process.
#[derive(Debug, Clone)]
pub struct CodeModeWorkerConfig {
    /// Podman binary the worker drives.
    pub podman: PathBuf,
    /// Pinned recipe image reference.
    pub image: String,
    /// Admitted per-run quotas and concurrency.
    pub quotas: WorkerQuotas,
    /// Optional audit JSON-lines file (weights: digests only).
    pub audit_file: Option<PathBuf>,
    /// `--check` mode: print the profile and exit.
    pub check_only: bool,
}

impl Default for CodeModeWorkerConfig {
    fn default() -> Self {
        Self {
            podman: PathBuf::from("podman"),
            image: DEFAULT_IMAGE.to_string(),
            quotas: WorkerQuotas::default(),
            audit_file: None,
            check_only: false,
        }
    }
}

/// Parses `code-mode-worker` arguments. Unknown options and
/// missing/invalid values are refusals.
pub fn parse_worker_args(args: &[String]) -> Result<CodeModeWorkerConfig, String> {
    let mut config = CodeModeWorkerConfig::default();
    let mut index = 0usize;
    while index < args.len() {
        let flag = args[index].as_str();
        let value = |index: &mut usize| -> Result<String, String> {
            *index += 1;
            args.get(*index)
                .cloned()
                .ok_or_else(|| format!("option '{flag}' requires a value"))
        };
        match flag {
            "--check" => config.check_only = true,
            "--podman" => config.podman = PathBuf::from(value(&mut index)?),
            "--image" => {
                config.image = value(&mut index)?;
                if config.image.trim().is_empty() {
                    return Err("--image must not be empty".to_string());
                }
            }
            "--audit-file" => config.audit_file = Some(PathBuf::from(value(&mut index)?)),
            "--quota-wall-seconds" => {
                config.quotas.max_wall = Duration::from_secs(parse_number(&value(&mut index)?, flag)?);
            }
            "--quota-cpu-millicores" => {
                config.quotas.max_cpu_millicores = u32::try_from(parse_number(&value(&mut index)?, flag)?)
                    .map_err(|_| format!("{flag} is out of range"))?;
            }
            "--quota-memory-bytes" => {
                config.quotas.max_memory_bytes = parse_number(&value(&mut index)?, flag)?;
            }
            "--quota-output-bytes" => {
                config.quotas.max_output_bytes = parse_number(&value(&mut index)?, flag)?;
            }
            "--quota-input-bytes" => {
                config.quotas.max_input_bytes = parse_number(&value(&mut index)?, flag)?;
            }
            "--max-concurrent" => {
                config.quotas.max_concurrent = usize::try_from(parse_number(&value(&mut index)?, flag)?)
                    .map_err(|_| format!("{flag} is out of range"))?;
                if config.quotas.max_concurrent == 0 {
                    return Err("--max-concurrent must be at least 1".to_string());
                }
            }
            other => return Err(format!("unknown option '{other}'")),
        }
        index += 1;
    }
    Ok(config)
}

fn parse_number(raw: &str, flag: &str) -> Result<u64, String> {
    raw.parse::<u64>()
        .map_err(|_| format!("{flag} requires a non-negative number"))
}

/// Shared worker state: the hardened executor, its quotas and the
/// optional audit sink file.
struct WorkerShared {
    executor: Arc<PodmanExecutor>,
    podman: PathBuf,
    quotas: WorkerQuotas,
    audit: Option<Mutex<std::fs::File>>,
}

fn write_frame(out: &Mutex<std::io::Stdout>, frame: &Value) {
    if let Ok(mut stdout) = out.lock() {
        let _ = writeln!(stdout, "{frame}");
        let _ = stdout.flush();
    }
}

/// Appends one audit record for a run. The record identifies the
/// recipe by SHA-256 and carries sizes, limits, outcome and the
/// cleanup verdict — never recipe text, record content, output or
/// credentials.
#[allow(clippy::too_many_arguments)]
fn audit_run(
    shared: &WorkerShared,
    run_id: &str,
    session_label: &str,
    program: &str,
    input_len: usize,
    limits: Option<&SandboxLimits>,
    outcome: &str,
    output_len: usize,
    calls: u64,
    duration: Duration,
    cleanup_verified: bool,
    spawned: bool,
) {
    let record = json!({
        "event": "code_mode_team_run",
        "protocol": WORKER_PROTOCOL_VERSION,
        "workerPid": std::process::id(),
        "runId": run_id,
        "sessionLabel": session_label,
        "recipeSha256": hodei_boards_core::evidence::sha256_hex(program.as_bytes()),
        "inputBytes": input_len as u64,
        "outputBytes": output_len as u64,
        "calls": calls,
        "outcome": outcome,
        "durationMillis": duration.as_millis(),
        "cleanupVerified": cleanup_verified,
        "spawned": spawned,
        "limits": limits.map(limits_to_json),
    });
    // Without an audit file the record goes to stderr (inherited
    // by the team server), mirroring the server audit default:
    // the limits side of the trail must exist either way.
    match &shared.audit {
        Some(audit) => {
            if let Ok(mut file) = audit.lock() {
                let _ = writeln!(file, "{record}");
                let _ = file.flush();
            }
        }
        None => eprintln!("{record}"),
    }
}

/// Emits a terminal `result` frame for one run.
#[allow(clippy::too_many_arguments)]
fn result_frame(
    run_id: &str,
    session_label: &str,
    outcome: Result<(Vec<u8>, u64), SandboxError>,
    duration: Duration,
    cleanup_verified: bool,
    spawned: bool,
) -> Value {
    match outcome {
        Ok((stdout, calls)) => json!({
            "op": "result",
            "runId": run_id,
            "sessionLabel": session_label,
            "ok": true,
            "stdoutHex": hex_encode(&stdout),
            "calls": calls,
            "durationMillis": duration.as_millis(),
            "cleanupVerified": cleanup_verified,
            "spawned": spawned,
        }),
        Err(error) => json!({
            "op": "result",
            "runId": run_id,
            "sessionLabel": session_label,
            "ok": false,
            "error": sandbox_error_token(&error),
            "durationMillis": duration.as_millis(),
            "cleanupVerified": cleanup_verified,
            "spawned": spawned,
        }),
    }
}

/// Serves the JSON-lines protocol until stdin closes. Runs execute
/// on worker threads over the shared hardened executor; `cancel`
/// frames flag the matching run, whose executor then kills and
/// reaps its container before the result frame is emitted.
fn serve_worker(config: &CodeModeWorkerConfig) -> ExitCode {
    let audit = match &config.audit_file {
        Some(path) => match std::fs::OpenOptions::new().create(true).append(true).open(path) {
            Ok(file) => Some(Mutex::new(file)),
            Err(error) => {
                eprintln!("error: cannot open worker audit file {}: {error}", path.display());
                return ExitCode::FAILURE;
            }
        },
        None => None,
    };
    let shared = Arc::new(WorkerShared {
        executor: Arc::new(PodmanExecutor::with_runtime(
            config.podman.clone(),
            config.image.clone(),
        )),
        podman: config.podman.clone(),
        quotas: config.quotas.clone(),
        audit,
    });
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let flags: Arc<Mutex<HashMap<String, CancellationFlag>>> = Arc::new(Mutex::new(HashMap::new()));
    let concurrent = Arc::new(AtomicUsize::new(0));
    let stdin = std::io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut raw_line: Vec<u8> = Vec::new();
    loop {
        raw_line.clear();
        // Byte-wise reads: a non-UTF-8 line answers an error frame
        // instead of ending the worker.
        match reader.read_until(b'\n', &mut raw_line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&raw_line);
        if line.trim().is_empty() {
            continue;
        }
        let frame: Value = match serde_json::from_str(&line) {
            Ok(frame) => frame,
            Err(_) => {
                write_frame(&out, &json!({"op": "error", "error": "invalid_request"}));
                continue;
            }
        };
        match frame.get("op").and_then(Value::as_str) {
            Some("ping") => {
                let environment = shared.executor.check_environment();
                write_frame(
                    &out,
                    &json!({
                        "op": "pong",
                        "runId": frame.get("runId").cloned().unwrap_or(Value::Null),
                        "protocol": WORKER_PROTOCOL_VERSION,
                        "workerPid": std::process::id(),
                        "ready": environment.ready,
                        "environment": environment.to_json(),
                        "quotas": shared.quotas.to_json(),
                    }),
                );
            }
            Some("cancel") => {
                let run_id = frame.get("runId").and_then(Value::as_str).unwrap_or("").to_string();
                let found = flags
                    .lock()
                    .ok()
                    .and_then(|map| map.get(&run_id).map(CancellationFlag::clone))
                    .map(|flag| {
                        flag.cancel();
                        true
                    })
                    .unwrap_or(false);
                write_frame(
                    &out,
                    &json!({"op": "cancel_ack", "runId": run_id, "found": found}),
                );
            }
            Some("run") => {
                handle_run_frame(&shared, &out, &flags, &concurrent, &frame);
            }
            _ => {
                write_frame(&out, &json!({"op": "error", "error": "invalid_request"}));
            }
        }
    }
    ExitCode::SUCCESS
}

/// Validates and dispatches one `run` frame. Rejections before
/// spawn (malformed, quota, unavailable environment, concurrency)
/// still emit a result frame and an audit record, so every
/// admitted execution attempt leaves exactly one trail entry.
fn handle_run_frame(
    shared: &Arc<WorkerShared>,
    out: &Arc<Mutex<std::io::Stdout>>,
    flags: &Arc<Mutex<HashMap<String, CancellationFlag>>>,
    concurrent: &Arc<AtomicUsize>,
    frame: &Value,
) {
    let run_id = frame.get("runId").and_then(Value::as_str).unwrap_or("");
    let session_label = frame.get("sessionLabel").and_then(Value::as_str).unwrap_or("");
    let program = frame.get("program").and_then(Value::as_str).unwrap_or("");
    let input_decoded = frame
        .get("inputHex")
        .and_then(Value::as_str)
        .and_then(hex_decode);
    let input = input_decoded.clone().unwrap_or_default();
    let limits = frame.get("limits").and_then(limits_from_json);
    let started = Instant::now();
    let reject = |shared: &WorkerShared,
                  out: &Arc<Mutex<std::io::Stdout>>,
                  error: SandboxError,
                  spawned: bool,
                  limits: Option<&SandboxLimits>,
                  input_len: usize| {
        let duration = started.elapsed();
        let token = sandbox_error_token(&error);
        write_frame(
            out,
            &result_frame(run_id, session_label, Err(error), duration, true, spawned),
        );
        audit_run(
            shared,
            run_id,
            session_label,
            program,
            input_len,
            limits,
            token,
            0,
            0,
            duration,
            true,
            spawned,
        );
    };
    if run_id.is_empty()
        || run_id.len() > 64
        || !valid_session_label(session_label)
        || program.trim().is_empty()
        || input_decoded.is_none()
        || limits.is_none()
    {
        reject(
            shared,
            out,
            SandboxError::InvalidRecipe,
            false,
            limits.as_ref(),
            input.len(),
        );
        return;
    }
    let limits = limits.expect("checked above");
    if !shared.quotas.admits(&limits) {
        reject(shared, out, SandboxError::QuotaExceeded, false, Some(&limits), input.len());
        return;
    }
    if !shared.executor.check_environment().ready {
        reject(
            shared,
            out,
            SandboxError::ExecutorUnavailable,
            false,
            Some(&limits),
            input.len(),
        );
        return;
    }
    if concurrent.fetch_add(1, Ordering::SeqCst) >= shared.quotas.max_concurrent {
        concurrent.fetch_sub(1, Ordering::SeqCst);
        reject(shared, out, SandboxError::QuotaExceeded, false, Some(&limits), input.len());
        return;
    }
    let flag = CancellationFlag::new();
    if let Ok(mut map) = flags.lock() {
        map.insert(run_id.to_string(), flag.clone());
    }
    let shared = Arc::clone(shared);
    let out = Arc::clone(out);
    let flags = Arc::clone(flags);
    let concurrent = Arc::clone(concurrent);
    let run_id = run_id.to_string();
    let session_label = session_label.to_string();
    let program = program.to_string();
    std::thread::spawn(move || {
        write_frame(
            &out,
            &json!({
                "op": "started",
                "runId": run_id,
                "sessionLabel": session_label,
                "workerPid": std::process::id(),
            }),
        );
        let outcome = shared
            .executor
            .run_with_session_label(&program, &input, &limits, &flag, &session_label);
        // Guaranteed deletion: the executor already killed/reaped
        // on cancel, wall-time and overflow paths and the
        // container runs with --rm; verify by label before the
        // result is reported, whatever the outcome was.
        let cleanup_verified = wait_label_gone(&shared.podman, &session_label, Duration::from_secs(5));
        let duration = started.elapsed();
        let (output_len, calls, token) = match &outcome {
            Ok(run) => (run.stdout.len(), run.calls, "succeeded"),
            Err(error) => (0, 0, sandbox_error_token(error)),
        };
        let frame = result_frame(
            &run_id,
            &session_label,
            outcome.map(|run| (run.stdout, run.calls)),
            duration,
            cleanup_verified,
            true,
        );
        write_frame(&out, &frame);
        audit_run(
            &shared,
            &run_id,
            &session_label,
            &program,
            input.len(),
            Some(&limits),
            token,
            output_len,
            calls,
            duration,
            cleanup_verified,
            true,
        );
        if let Ok(mut map) = flags.lock() {
            map.remove(&run_id);
        }
        concurrent.fetch_sub(1, Ordering::SeqCst);
    });
}

/// Entry point of the `code-mode-worker` subcommand. `--check`
/// prints the team profile JSON and exits 0 only when the
/// environment verifies ready; otherwise the worker serves the
/// stdio protocol until stdin closes.
pub fn run_worker_cli(args: &[String]) -> ExitCode {
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        print!("{WORKER_HELP}");
        return ExitCode::SUCCESS;
    }
    let config = match parse_worker_args(args) {
        Ok(config) => config,
        Err(message) => {
            eprintln!("error: {message}");
            return ExitCode::FAILURE;
        }
    };
    if config.check_only {
        let executor = PodmanExecutor::with_runtime(&config.podman, &config.image);
        let environment = executor.check_environment();
        let profile = TeamCodeModeProfile::evaluate(true, &environment, config.quotas.clone());
        println!("{}", profile.to_json());
        return if profile.enabled {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    serve_worker(&config)
}

/// One spawned worker process plus the frame routing table its
/// dispatcher thread feeds.
struct WorkerProcess {
    child: Child,
    pid: u32,
    stdin: Mutex<std::process::ChildStdin>,
    pending: Arc<Mutex<HashMap<String, mpsc::Sender<Value>>>>,
}

fn shutdown_process(mut process: WorkerProcess) {
    if let Ok(stdin) = process.stdin.into_inner() {
        drop(stdin);
    }
    let _ = process.child.kill();
    let _ = process.child.wait();
}

/// Parent-side [`SandboxExecutor`] (HDB-289): delegates every run
/// to the separate `code-mode-worker` process over stdio JSON-lines
/// and maps its frames back onto the [`SandboxRun`] contract. The
/// worker is spawned lazily, kept alive across runs, and shut down
/// (stdin closed, then killed and reaped) when this executor drops.
pub struct WorkerSandboxExecutor {
    /// Worker binary (normally this executable).
    program: PathBuf,
    /// Podman binary handed to the worker (and used here only for
    /// the catastrophic label sweep).
    podman: PathBuf,
    /// Image reference handed to the worker.
    image: String,
    /// Quotas handed to the worker at spawn.
    quotas: WorkerQuotas,
    /// Optional worker audit file handed to the worker at spawn.
    audit_file: Option<PathBuf>,
    sequence: AtomicUsize,
    last_label: Mutex<Option<String>>,
    process: Mutex<Option<WorkerProcess>>,
}

impl std::fmt::Debug for WorkerSandboxExecutor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WorkerSandboxExecutor")
            .field("program", &self.program)
            .field("podman", &self.podman)
            .field("image", &self.image)
            .field("quotas", &self.quotas)
            .finish_non_exhaustive()
    }
}

impl Default for WorkerSandboxExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WorkerSandboxExecutor {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.process.get_mut() {
            if let Some(process) = slot.take() {
                let label = self
                    .last_label
                    .get_mut()
                    .ok()
                    .and_then(|slot| slot.clone());
                shutdown_process(process);
                // A worker stopped mid-run by process teardown can
                // leave its container behind; sweep the last known
                // label so dropping the executor never leaks one.
                if let Some(label) = label {
                    cleanup_label_by_podman(&self.podman, &label);
                }
            }
        }
    }
}

impl WorkerSandboxExecutor {
    /// Executor over this executable as the worker, the default
    /// podman binary and the pinned default image.
    #[must_use]
    pub fn new() -> Self {
        let program = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("hodei-boards"));
        Self::with_runtime(program, "podman", DEFAULT_IMAGE)
    }

    /// Executor over an explicit worker binary (the built
    /// `hodei-boards` executable in integration tests, where
    /// `current_exe` is the test harness instead), podman binary
    /// and image reference. The image must carry the digest pin
    /// for the worker environment to ever verify ready.
    #[must_use]
    pub fn with_runtime(
        worker_binary: impl Into<PathBuf>,
        podman: impl Into<PathBuf>,
        image: impl Into<String>,
    ) -> Self {
        Self {
            program: worker_binary.into(),
            podman: podman.into(),
            image: image.into(),
            quotas: WorkerQuotas::default(),
            audit_file: None,
            sequence: AtomicUsize::new(0),
            last_label: Mutex::new(None),
            process: Mutex::new(None),
        }
    }

    /// Overrides the quotas handed to the worker at spawn.
    #[must_use]
    pub fn with_quotas(mut self, quotas: WorkerQuotas) -> Self {
        self.quotas = quotas;
        self
    }

    /// Asks the worker to append its run audit records to `path`.
    #[must_use]
    pub fn with_audit_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.audit_file = Some(path.into());
        self
    }

    /// Quotas this executor hands to its worker.
    #[must_use]
    pub fn quotas(&self) -> &WorkerQuotas {
        &self.quotas
    }

    /// Session label of the most recent run, for proving by
    /// `podman ps` that no container survives the run.
    #[must_use]
    pub fn last_session_label(&self) -> Option<String> {
        self.last_label.lock().ok().and_then(|label| label.clone())
    }

    /// PID of the worker process, when one is currently spawned.
    /// Tests use it to prove execution happened in a process
    /// distinct from the caller.
    #[must_use]
    pub fn worker_pid(&self) -> Option<u32> {
        self.process
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|process| process.pid))
    }

    fn worker_flags(&self) -> Vec<String> {
        let mut flags = vec![
            "--podman".to_string(),
            self.podman.to_string_lossy().into_owned(),
            "--image".to_string(),
            self.image.clone(),
            "--quota-wall-seconds".to_string(),
            self.quotas.max_wall.as_secs().to_string(),
            "--quota-cpu-millicores".to_string(),
            self.quotas.max_cpu_millicores.to_string(),
            "--quota-memory-bytes".to_string(),
            self.quotas.max_memory_bytes.to_string(),
            "--quota-output-bytes".to_string(),
            self.quotas.max_output_bytes.to_string(),
            "--quota-input-bytes".to_string(),
            self.quotas.max_input_bytes.to_string(),
            "--max-concurrent".to_string(),
            self.quotas.max_concurrent.to_string(),
        ];
        if let Some(path) = &self.audit_file {
            flags.push("--audit-file".to_string());
            flags.push(path.to_string_lossy().into_owned());
        }
        flags
    }

    /// Ensures the worker process exists and is alive.
    fn ensure_worker(&self) -> bool {
        let mut slot = match self.process.lock() {
            Ok(slot) => slot,
            Err(_) => return false,
        };
        if let Some(process) = slot.as_mut() {
            match process.child.try_wait() {
                Ok(None) => return true,
                Ok(Some(_)) | Err(_) => {
                    let dead = slot.take().expect("process present");
                    drop(slot);
                    shutdown_process(dead);
                    return self.ensure_worker();
                }
            }
        }
        let mut command = Command::new(&self.program);
        command
            .arg(WORKER_SUBCOMMAND)
            .args(self.worker_flags())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            // The worker receives no server credentials: cleared
            // environment except the handful of variables rootless
            // Podman needs to find its storage.
            .env_clear();
        for key in ["PATH", "HOME", "XDG_RUNTIME_DIR", "USER", "LANG"] {
            if let Ok(value) = std::env::var(key) {
                command.env(key, value);
            }
        }
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(_) => return false,
        };
        let Some(stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return false;
        };
        let pid = child.id();
        let pending: Arc<Mutex<HashMap<String, mpsc::Sender<Value>>>> =
            Arc::new(Mutex::new(HashMap::new()));
        let routing = Arc::clone(&pending);
        std::thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else {
                    break;
                };
                let Ok(frame) = serde_json::from_str::<Value>(&line) else {
                    continue;
                };
                let Some(run_id) = frame.get("runId").and_then(Value::as_str) else {
                    continue;
                };
                let sender = routing
                    .lock()
                    .ok()
                    .and_then(|map| map.get(run_id).cloned());
                if let Some(sender) = sender {
                    let _ = sender.send(frame);
                }
            }
        });
        *slot = Some(WorkerProcess {
            child,
            pid,
            stdin: Mutex::new(stdin),
            pending,
        });
        true
    }

    /// Writes one frame to the worker. Returns false when the
    /// worker is unreachable (the caller then reports the profile
    /// unavailable instead of executing anything locally).
    fn send_frame(&self, frame: &Value) -> bool {
        if !self.ensure_worker() {
            return false;
        }
        let slot = match self.process.lock() {
            Ok(slot) => slot,
            Err(_) => return false,
        };
        let Some(process) = slot.as_ref() else {
            return false;
        };
        let written = match process.stdin.lock() {
            Ok(mut stdin) => {
                stdin
                    .write_all(format!("{frame}\n").as_bytes())
                    .is_ok()
                    && stdin.flush().is_ok()
            }
            Err(_) => false,
        };
        written
    }

    fn register(&self, run_id: &str) -> Option<mpsc::Receiver<Value>> {
        let (sender, receiver) = mpsc::channel();
        let slot = self.process.lock().ok()?;
        let process = slot.as_ref()?;
        process
            .pending
            .lock()
            .ok()?
            .insert(run_id.to_string(), sender);
        Some(receiver)
    }

    fn unregister(&self, run_id: &str) {
        if let Ok(slot) = self.process.lock() {
            if let Some(process) = slot.as_ref() {
                if let Ok(mut map) = process.pending.lock() {
                    map.remove(run_id);
                }
            }
        }
    }

    fn next_run_id(&self) -> String {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let sequence = self.sequence.fetch_add(1, Ordering::SeqCst);
        format!("{nanos}-{sequence}-{}", std::process::id())
    }

    /// Kills the worker (if any) and sweeps `label`: the
    /// catastrophic fallback for a worker that died or stopped
    /// answering mid-run, where its own cleanup never ran.
    fn kill_worker_and_sweep(&self, label: &str) {
        if let Ok(mut slot) = self.process.lock() {
            if let Some(process) = slot.take() {
                drop(slot);
                shutdown_process(process);
            }
        }
        cleanup_label_by_podman(&self.podman, label);
    }

    /// One ping round-trip; returns the pong frame when the
    /// worker answered in time.
    fn ping(&self) -> Option<Value> {
        if !self.ensure_worker() {
            return None;
        }
        let run_id = format!("ping-{}", self.next_run_id());
        let receiver = self.register(&run_id)?;
        if !self.send_frame(&json!({"op": "ping", "runId": run_id})) {
            self.unregister(&run_id);
            return None;
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        let pong = loop {
            match receiver.recv_timeout(Duration::from_millis(10)) {
                Ok(frame) if frame.get("op").and_then(Value::as_str) == Some("pong") => {
                    break Some(frame);
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if Instant::now() >= deadline {
                        break None;
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => break None,
            }
        };
        self.unregister(&run_id);
        pong
    }

    /// Evaluates the team profile against the live worker
    /// (HDB-289, AC2): enabled only when requested and the worker
    /// environment verifies ready. An unreachable worker reports
    /// the profile disabled with [`REASON_WORKER_UNAVAILABLE`].
    #[must_use]
    pub fn team_profile(&self, requested: bool) -> TeamCodeModeProfile {
        if !requested {
            return TeamCodeModeProfile::disabled_not_requested(self.quotas.clone());
        }
        match self.ping() {
            Some(pong) => {
                let ready = pong.get("ready").and_then(Value::as_bool).unwrap_or(false);
                let reasons = pong
                    .get("environment")
                    .and_then(|env| env.get("reasons"))
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                TeamCodeModeProfile {
                    requested: true,
                    enabled: ready,
                    ready,
                    reasons,
                    environment: pong.get("environment").cloned(),
                    quotas: self.quotas.clone(),
                }
            }
            None => TeamCodeModeProfile {
                requested: true,
                enabled: false,
                ready: false,
                reasons: vec![REASON_WORKER_UNAVAILABLE.to_string()],
                environment: None,
                quotas: self.quotas.clone(),
            },
        }
    }
}

/// Grace the parent waits beyond the run wall bound for the
/// worker to report (its kill/cleanup path is bounded by the
/// executor plus a 5 s label poll) before declaring the worker
/// unresponsive and sweeping the run label itself.
const RUN_GRACE: Duration = Duration::from_secs(20);

impl SandboxExecutor for WorkerSandboxExecutor {
    fn name(&self) -> &'static str {
        "team-worker"
    }

    fn available(&self) -> bool {
        // Fail closed (AC2): availability is the worker's fresh
        // environment verdict, never a cached assumption.
        self.ping().is_some_and(|pong| {
            pong.get("ready").and_then(Value::as_bool).unwrap_or(false)
        })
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
        if input.len() as u64 > limits.max_input_bytes {
            return Err(SandboxError::InputTooLarge);
        }
        if cancel.is_cancelled() {
            return Err(SandboxError::Cancelled);
        }
        if !self.ensure_worker() {
            return Err(SandboxError::ExecutorUnavailable);
        }
        let run_id = self.next_run_id();
        let session_label = format!("hdb289-{run_id}");
        if let Ok(mut slot) = self.last_label.lock() {
            *slot = Some(session_label.clone());
        }
        let Some(receiver) = self.register(&run_id) else {
            return Err(SandboxError::ExecutorUnavailable);
        };
        let frame = json!({
            "op": "run",
            "runId": run_id,
            "sessionLabel": session_label,
            "program": program,
            "inputHex": hex_encode(input),
            "limits": limits_to_json(limits),
        });
        if !self.send_frame(&frame) {
            self.unregister(&run_id);
            self.kill_worker_and_sweep(&session_label);
            return Err(SandboxError::ExecutorUnavailable);
        }
        let deadline = limits
            .wall
            .checked_add(RUN_GRACE)
            .and_then(|span| Instant::now().checked_add(span))
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
        let mut cancel_sent = false;
        loop {
            match receiver.recv_timeout(Duration::from_millis(10)) {
                Ok(result) if result.get("op").and_then(Value::as_str) == Some("result") => {
                    self.unregister(&run_id);
                    let cleanup_verified = result
                        .get("cleanupVerified")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    if !cleanup_verified {
                        // The worker could not prove deletion:
                        // sweep by label here and report failure
                        // instead of a result from a run whose
                        // container may still exist.
                        cleanup_label_by_podman(&self.podman, &session_label);
                        return Err(SandboxError::ExecutionFailed);
                    }
                    if result.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                        let stdout = result
                            .get("stdoutHex")
                            .and_then(Value::as_str)
                            .and_then(hex_decode)
                            .ok_or(SandboxError::ExecutionFailed)?;
                        let calls = result.get("calls").and_then(Value::as_u64).unwrap_or(0);
                        return Ok(SandboxRun { stdout, calls });
                    }
                    let token = result
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("execution_failed");
                    return Err(sandbox_error_from_token(token));
                }
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if cancel.is_cancelled() && !cancel_sent {
                        cancel_sent = true;
                        let _ = self.send_frame(
                            &json!({"op": "cancel", "runId": run_id}),
                        );
                    }
                    if Instant::now() >= deadline {
                        self.unregister(&run_id);
                        self.kill_worker_and_sweep(&session_label);
                        return Err(if cancel.is_cancelled() {
                            SandboxError::Cancelled
                        } else {
                            SandboxError::WallTimeExceeded
                        });
                    }
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    // The dispatcher ended because the worker died
                    // or its stdout closed: sweep the label, since
                    // the worker's own cleanup cannot be trusted
                    // to have run.
                    self.unregister(&run_id);
                    self.kill_worker_and_sweep(&session_label);
                    return Err(if cancel.is_cancelled() {
                        SandboxError::Cancelled
                    } else {
                        SandboxError::ExecutorUnavailable
                    });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code_mode::environment_reasons;

    fn environment(ready: bool, reasons: &[&str]) -> CodeModeEnvironment {
        CodeModeEnvironment {
            podman: "podman".to_string(),
            binary_present: ready,
            podman_version: ready.then_some((6, 2, 1)),
            rootless: ready.then_some(true),
            image: DEFAULT_IMAGE.to_string(),
            image_present: ready,
            image_verified: ready,
            ready,
            reasons: reasons.iter().map(|r| r.to_string()).collect(),
        }
    }

    #[test]
    fn profile_is_enabled_only_when_requested_and_ready() {
        let quotas = WorkerQuotas::default();
        let ready = TeamCodeModeProfile::evaluate(
            true,
            &environment(true, &[]),
            quotas.clone(),
        );
        assert!(ready.enabled && ready.ready && ready.reasons.is_empty());
        let unrequested = TeamCodeModeProfile::evaluate(
            false,
            &environment(true, &[]),
            quotas.clone(),
        );
        assert!(!unrequested.enabled, "unrequested profile stays off");
        let unverified = TeamCodeModeProfile::evaluate(
            true,
            &environment(false, &[environment_reasons::PODMAN_MISSING]),
            quotas.clone(),
        );
        assert!(!unverified.enabled && !unverified.ready);
        assert_eq!(
            unverified.reasons,
            vec![environment_reasons::PODMAN_MISSING.to_string()]
        );
        let off = TeamCodeModeProfile::disabled_not_requested(quotas);
        assert!(!off.enabled);
        assert_eq!(off.reasons, vec![REASON_NOT_REQUESTED.to_string()]);
        assert!(off.environment.is_none());
    }

    #[test]
    fn quotas_admit_only_limits_within_every_ceiling() {
        let quotas = WorkerQuotas::default();
        assert!(quotas.admits(&SandboxLimits::default()));
        assert!(quotas.admits(&SandboxLimits::for_tests()));
        let over_wall = SandboxLimits::default().with_wall(Duration::from_secs(600));
        assert!(!quotas.admits(&over_wall));
        let over_memory = SandboxLimits::default().with_memory_bytes(u64::MAX);
        assert!(!quotas.admits(&over_memory));
        let over_output = SandboxLimits::default().with_max_output_bytes(u64::MAX);
        assert!(!quotas.admits(&over_output));
    }

    #[test]
    fn error_tokens_round_trip_and_unknown_is_failure() {
        for error in [
            SandboxError::ExecutorUnavailable,
            SandboxError::InvalidRecipe,
            SandboxError::InputTooLarge,
            SandboxError::OutputTooLarge,
            SandboxError::WallTimeExceeded,
            SandboxError::Cancelled,
            SandboxError::SpawnFailed,
            SandboxError::ExecutionFailed,
            SandboxError::QuotaExceeded,
        ] {
            assert_eq!(sandbox_error_from_token(sandbox_error_token(&error)), error);
        }
        assert_eq!(
            sandbox_error_from_token("anything-else"),
            SandboxError::ExecutionFailed
        );
    }

    #[test]
    fn hex_round_trip_rejects_malformed() {
        assert_eq!(hex_encode(b"\x00\xffabc"), "00ff616263");
        assert_eq!(hex_decode("00FF616263"), Some(b"\x00\xffabc".to_vec()));
        assert_eq!(hex_decode("0"), None);
        assert_eq!(hex_decode("zz"), None);
        assert_eq!(hex_decode(""), Some(Vec::new()));
    }

    #[test]
    fn limits_json_round_trip_keeps_subsecond_wall() {
        let limits = SandboxLimits::for_tests().with_wall(Duration::from_millis(300));
        assert_eq!(limits_from_json(&limits_to_json(&limits)), Some(limits));
        assert_eq!(limits_from_json(&json!({"wallMillis": 1})), None);
    }

    #[test]
    fn worker_args_parse_and_reject_garbage() {
        let config = parse_worker_args(&[
            "--check".to_string(),
            "--podman".to_string(),
            "/usr/bin/podman".to_string(),
            "--max-concurrent".to_string(),
            "3".to_string(),
        ])
        .expect("valid worker args");
        assert!(config.check_only);
        assert_eq!(config.quotas.max_concurrent, 3);
        assert!(parse_worker_args(&["--nope".to_string()]).is_err());
        assert!(parse_worker_args(&["--quota-wall-seconds".to_string()]).is_err());
        assert!(parse_worker_args(&[
            "--max-concurrent".to_string(),
            "0".to_string()
        ])
        .is_err());
    }
}
