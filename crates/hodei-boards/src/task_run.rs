//! Local verification runs (R12-RUN): execute a declared command in
//! the project root and turn its exit code into attributed criterion
//! evidence plus a durable run receipt.
//!
//! Commands arrive as untrusted data (they may come from synced task
//! documents). Nothing here executes without an explicit local
//! authorization, nothing opens a network connection, and no command
//! can close or reopen a task: acceptance stays an explicit separate
//! decision. A run is bounded by a declared time limit and a declared
//! output-byte limit; exceeding either kills the process group and
//! fails closed. The receipt is kept in the durable operational
//! outbox (the same journal the execution service uses) and the
//! evidence record is kept in the file evidence store; both are bound
//! by one idempotent receipt identity so repeating the same key never
//! duplicates a receipt or its evidence.

use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hodei_boards_backlog::claims::task_revision;
use hodei_boards_backlog::evidence::EvidenceStoreError;
use hodei_boards_backlog::project::ProjectContext;
use hodei_boards_backlog::task::Task;
use hodei_boards_core::{
    is_sha256_hex, sha256_hex, EvidenceRecord, ExecutionResult, RunTermination,
};
use hodei_boards_store::{
    payload_hash, OperationStore, OperationalReceiptInput, SqliteOperationStore,
};
use serde::{Deserialize, Serialize};

use crate::task_evidence::{self, CriterionSelector, ObservedRunSupport};
use crate::task_execution;

/// Schema identifier of the versioned run receipt document.
pub const RUN_RECEIPT_SCHEMA_VERSION: &str = "hodei-boards/run-receipt@1";
/// Operational receipt kind of a run receipt in the durable journal.
pub const RUN_RECEIPT_KIND: &str = "run-receipt";
/// Declared default time limit of one verification command, in milliseconds.
pub const RUN_DEFAULT_TIMEOUT_MS: u64 = 30_000;
/// Declared maximum time limit a caller may request, in milliseconds.
pub const RUN_TIMEOUT_LIMIT_MS: u64 = 300_000;
/// Declared maximum output bytes captured across stdout and stderr.
pub const RUN_OUTPUT_LIMIT_BYTES: usize = 65_536;
/// Exit code reported when the time limit elapses and the run is killed.
pub const RUN_EXIT_TIMEOUT: i32 = 124;
/// Exit code reported when the output limit is exceeded and the run is killed.
pub const RUN_EXIT_OUTPUT_LIMIT: i32 = 125;
/// Exit code reported when the command cannot be spawned at all.
pub const RUN_EXIT_SPAWN_FAILED: i32 = 126;
/// Producer recorded when the caller does not declare one.
pub const RUN_DEFAULT_PRODUCER: &str = "local-run";
/// Method recorded when the caller does not declare one.
pub const RUN_DEFAULT_METHOD: &str = "command";
/// Extra wait beyond the declared time limit that a concurrent
/// invocation of the same idempotency key waits for the running one
/// to finish and release its receipt lock, before failing closed with
/// a typed contention error (it never executes a duplicate).
pub const RUN_LOCK_WAIT_MARGIN_MS: u64 = 5_000;

const MAX_COMMAND_LEN: usize = 4096;
const MAX_NOTE_LEN: usize = 2048;
const MAX_ARTIFACT_LEN: usize = 4096;
const CAPTURE_CHUNK: usize = 8192;
const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// Grace period to join one output capture thread after the process
/// group is killed. It bounds runs whose descendants escaped the
/// group; stdout and stderr are joined sequentially, so the declared
/// worst case is twice this value (about 2 s).
const CAPTURE_JOIN_GRACE: Duration = Duration::from_millis(1000);
/// Retry interval while waiting for a concurrent run's receipt lock.
const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(20);

/// Failure of a verification run. Every path is a typed value; no
/// command text or secret is echoed in an error message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunError {
    /// No explicit local authorization was granted; nothing executed.
    Unauthorized,
    /// A caller-supplied field failed validation.
    InvalidField(&'static str),
    /// Same idempotency key already names a different execution.
    Conflict {
        /// Receipt identity already stored for the key.
        receipt_id: String,
    },
    /// Another local run still holds the idempotency key lock past
    /// the declared wait bound; nothing executed here.
    Contended {
        /// Receipt identity whose lock is held elsewhere.
        receipt_id: String,
    },
    /// Evidence store failure.
    Evidence(EvidenceStoreError),
    /// Durable journal failure (fail closed).
    Storage(String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unauthorized => formatter.write_str(
                "local execution is not authorized: pass --authorize-local to run the command",
            ),
            Self::InvalidField(field) => write!(formatter, "invalid run field {field}"),
            Self::Conflict { receipt_id } => write!(
                formatter,
                "idempotency key already names a different execution (receipt {receipt_id})"
            ),
            Self::Contended { receipt_id } => write!(
                formatter,
                "another run is executing the same idempotency key (receipt {receipt_id})"
            ),
            Self::Evidence(error) => write!(formatter, "{error}"),
            Self::Storage(message) => write!(formatter, "run receipt journal error: {message}"),
        }
    }
}

impl std::error::Error for RunError {}

impl From<EvidenceStoreError> for RunError {
    fn from(error: EvidenceStoreError) -> Self {
        Self::Evidence(error)
    }
}

/// Durable receipt of one local verification execution. It records
/// the redacted command, the exit code, the elapsed duration, the
/// code revision the run observed and the SHA-256 fingerprint of the
/// captured output; it never stores raw output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunReceipt {
    /// Schema identifier; only [`RUN_RECEIPT_SCHEMA_VERSION`].
    pub schema_version: String,
    /// Deterministic receipt identity derived from task and key.
    pub receipt_id: String,
    /// Caller-supplied idempotency key (or the derived default).
    pub idempotency_key: String,
    /// Task the receipt belongs to.
    pub task_id: String,
    /// Stable criterion identity the run speaks about.
    pub criterion_hash: String,
    /// Criterion text snapshot observed at execution time.
    pub criterion_text: String,
    /// Presentation number observed at execution time.
    pub criterion_index: Option<u32>,
    /// Redacted command actually executed.
    pub command: String,
    /// SHA-256 hex of the original command before redaction, so two
    /// commands that differ only in a redacted secret never collide
    /// under one idempotency key. The raw secret is never stored.
    pub command_digest: String,
    /// Exit code (or the declared fail-closed code for timeout/output/spawn).
    pub exit_code: i32,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: u64,
    /// Code revision observed for this run (git HEAD, explicit or `unknown`).
    pub code_revision: String,
    /// SHA-256 hex of the captured output bytes (stdout followed by stderr).
    pub output_digest: String,
    /// Derived execution result (`pass` or `fail`).
    pub result: ExecutionResult,
    /// How the process terminated.
    pub termination: RunTermination,
    /// Producer identity recorded on the receipt and its evidence.
    pub producer: String,
    /// Method recorded on the receipt and its evidence.
    pub method: String,
    /// Task-file revision observed when the run executed.
    pub task_revision: Option<String>,
    /// Declared time limit applied, in milliseconds.
    pub timeout_ms: u64,
    /// Declared output limit applied, in bytes.
    pub max_output_bytes: usize,
    /// Artifact locators attached to the evidence record.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<String>,
    /// Optional producer note attached to the evidence record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Recording instant, Unix seconds.
    pub recorded_at: i64,
}

impl RunReceipt {
    /// Canonical compact JSON bytes stored in the durable journal.
    #[must_use]
    pub fn canonical_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }

    fn validate(&self) -> Result<(), RunError> {
        if self.schema_version != RUN_RECEIPT_SCHEMA_VERSION {
            return Err(RunError::InvalidField("schemaVersion"));
        }
        if !is_clean_token(&self.receipt_id, 512) || !is_clean_token(&self.idempotency_key, 512) {
            return Err(RunError::InvalidField("receiptId"));
        }
        if !is_clean_token(&self.task_id, 512) {
            return Err(RunError::InvalidField("taskId"));
        }
        if !is_sha256_hex(&self.criterion_hash) || !is_sha256_hex(&self.output_digest) {
            return Err(RunError::InvalidField("outputDigest"));
        }
        if !is_sha256_hex(&self.command_digest) {
            return Err(RunError::InvalidField("commandDigest"));
        }
        if self.code_revision.is_empty()
            || self.code_revision.len() > 2048
            || self.code_revision.chars().any(char::is_control)
        {
            return Err(RunError::InvalidField("codeRevision"));
        }
        if self.command.is_empty()
            || self.command.len() > MAX_COMMAND_LEN
            || self.command.chars().any(char::is_control)
        {
            return Err(RunError::InvalidField("command"));
        }
        if !is_clean_token(&self.producer, MAX_NOTE_LEN) {
            return Err(RunError::InvalidField("producer"));
        }
        if !is_clean_token(&self.method, MAX_NOTE_LEN) {
            return Err(RunError::InvalidField("method"));
        }
        if let Some(note) = &self.note {
            if !is_clean_token(note, MAX_NOTE_LEN) {
                return Err(RunError::InvalidField("note"));
            }
        }
        for artifact in &self.artifacts {
            if !is_clean_token(artifact, MAX_ARTIFACT_LEN) {
                return Err(RunError::InvalidField("artifacts"));
            }
        }
        Ok(())
    }
}

/// Inputs of one verification run.
#[derive(Debug, Clone)]
pub struct RunInput {
    /// Explicit idempotency key; when absent, one is derived from the
    /// task, criterion, code revision and command.
    pub key: Option<String>,
    /// Criterion selector resolved against the current task text.
    pub criterion: CriterionSelector,
    /// Command to execute in the project root.
    pub command: String,
    /// Explicit code revision; when absent, the project's git HEAD is
    /// observed (or `unknown` when no revision can be observed).
    pub code_revision: Option<String>,
    /// Producer identity recorded with the receipt and evidence.
    pub producer: String,
    /// Method recorded with the receipt and evidence.
    pub method: String,
    /// Declared time limit applied to the execution.
    pub timeout_ms: u64,
    /// Declared output byte limit applied to the execution.
    pub max_output_bytes: usize,
    /// Artifact locators attached to the evidence record.
    pub artifacts: Vec<String>,
    /// Optional producer note attached to the evidence record.
    pub note: Option<String>,
    /// Explicit local authorization; without it nothing executes.
    pub authorize_local: bool,
    /// Recording instant, Unix seconds.
    pub recorded_at: i64,
}

/// Result of one verification run: the durable receipt, the evidence
/// record attached to the criterion and whether this call replayed an
/// already stored run instead of executing again.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunOutcome {
    /// Durable receipt of the run.
    pub receipt: RunReceipt,
    /// Evidence record attached to the selected criterion.
    pub evidence: EvidenceRecord,
    /// Whether the receipt and evidence already existed for this key.
    pub replayed: bool,
}

/// Process exit code the CLI returns for a finished run. A `pass`
/// exits zero; a `fail` always exits non-zero (a negative or zero
/// observed code can never turn a failed run into a successful exit).
#[must_use]
pub fn run_cli_exit_code(exit_code: i32, result: ExecutionResult) -> u8 {
    if result == ExecutionResult::Pass {
        exit_code.clamp(0, 255) as u8
    } else {
        exit_code.clamp(1, 255) as u8
    }
}

/// Read model of one recorded run receipt as exposed by query
/// surfaces (dossier, local API and MCP read the shared evidence
/// plane). It is built from the observed support record bound to a
/// receipt identity; it carries no raw output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunReceiptSummary {
    /// Idempotent receipt identity.
    pub receipt_id: String,
    /// Evidence record identity that carries the receipt fields.
    pub evidence_record_id: String,
    /// Task the receipt belongs to.
    pub task_id: String,
    /// Stable criterion identity the run spoke about.
    pub criterion_hash: String,
    /// Redacted command actually executed.
    pub command: Option<String>,
    /// Exit code observed (or declared fail-closed code).
    pub exit_code: Option<i32>,
    /// Wall-clock duration in milliseconds.
    pub duration_ms: Option<u64>,
    /// Code revision the run observed.
    pub code_revision: Option<String>,
    /// SHA-256 hex of the captured output.
    pub output_digest: Option<String>,
    /// Derived result (`pass` or `fail`).
    pub result: Option<ExecutionResult>,
    /// How the command terminated.
    pub termination: Option<RunTermination>,
    /// Recording instant, Unix seconds.
    pub recorded_at: i64,
}

/// Lists the run receipts recorded for `task` by reading its evidence
/// store. Records without a receipt identity are skipped; the order
/// is recording order.
pub fn list_run_receipts(
    project: &ProjectContext,
    task: &Task,
) -> Result<Vec<RunReceiptSummary>, EvidenceStoreError> {
    let store = hodei_boards_backlog::evidence::FileEvidenceStore::for_project(project);
    let records = store.load(&task.id)?;
    let receipts = records
        .into_iter()
        .filter_map(|record| {
            let receipt_id = record.receipt_id.clone()?;
            Some(RunReceiptSummary {
                receipt_id,
                evidence_record_id: record.id.clone(),
                task_id: record.task_id.clone(),
                criterion_hash: record.criterion_hash.clone(),
                command: record.command.clone(),
                exit_code: record.exit_code,
                duration_ms: record.duration_ms,
                code_revision: record.code_revision.clone(),
                output_digest: record.output_digest.clone(),
                result: record.result,
                termination: record.termination,
                recorded_at: record.recorded_at,
            })
        })
        .collect();
    Ok(receipts)
}

/// Runs one verification command under explicit local authorization
/// and records its receipt and criterion evidence. Returns the typed
/// outcome including the receipt exit code; the caller propagates
/// that code as the command exit status.
pub fn run_verification(
    project: &ProjectContext,
    task: &Task,
    input: RunInput,
) -> Result<RunOutcome, RunError> {
    if !input.authorize_local {
        return Err(RunError::Unauthorized);
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| RunError::Storage(error.to_string()))?;
    runtime.block_on(run_verification_async(project, task, input))
}

async fn run_verification_async(
    project: &ProjectContext,
    task: &Task,
    input: RunInput,
) -> Result<RunOutcome, RunError> {
    if input.timeout_ms == 0 || input.timeout_ms > RUN_TIMEOUT_LIMIT_MS {
        return Err(RunError::InvalidField("timeoutMs"));
    }
    if input.max_output_bytes == 0 || input.max_output_bytes > RUN_OUTPUT_LIMIT_BYTES {
        return Err(RunError::InvalidField("maxOutputBytes"));
    }
    let raw_command = input.command.trim().to_string();
    if raw_command.is_empty()
        || raw_command.len() > MAX_COMMAND_LEN
        || raw_command.chars().any(char::is_control)
    {
        return Err(RunError::InvalidField("command"));
    }
    let producer = input.producer.trim().to_string();
    let method = input.method.trim().to_string();
    if producer.is_empty() || method.is_empty() {
        return Err(RunError::InvalidField("producer"));
    }
    let (criterion_hash, criterion_text, criterion_index) =
        crate::task_evidence::resolve_criterion(task, &input.criterion)?;
    let code_revision = observe_code_revision(project, input.code_revision.as_deref())?;
    let key = resolve_key(
        &input.key,
        &task.id,
        &criterion_hash,
        &code_revision,
        &raw_command,
    )?;
    let receipt_id = receipt_identity(&task.id, &key);
    let command_digest = sha256_hex(raw_command.as_bytes());
    let redacted_command = redact_secrets(&raw_command);
    let redacted_note = input.note.as_deref().map(redact_secrets);
    let redacted_artifacts: Vec<String> = input
        .artifacts
        .iter()
        .map(|artifact| redact_secrets(artifact))
        .collect();

    // Every evidence-bearing field is validated with the same rules
    // the store enforces BEFORE the command executes and before any
    // durable receipt exists: invalid input fails closed with no side
    // effects, and the same key stays reusable afterwards.
    let preflight_support = ObservedRunSupport {
        criterion: CriterionSelector::Hash(criterion_hash.clone()),
        producer: producer.clone(),
        method: method.clone(),
        command: redacted_command.clone(),
        exit_code: 0,
        duration_ms: 0,
        output_digest: sha256_hex(b""),
        receipt_id: receipt_id.clone(),
        code_revision: Some(code_revision.clone()),
        result: ExecutionResult::Pass,
        termination: RunTermination::Exited,
        artifacts: redacted_artifacts.clone(),
        note: redacted_note.clone(),
        recorded_at: input.recorded_at,
    };
    crate::task_evidence::validate_observed_run_support(task, &preflight_support)?;

    let service = task_execution::open_local(project)
        .map_err(|error| RunError::Storage(error.to_string()))?;
    let source_key = service.source_key().to_string();
    let store = SqliteOperationStore::open_local(&task_execution::local_store_path(project))
        .map_err(|error| RunError::Storage(error.to_string()))?;

    // Serialize concurrent invocations of one idempotency key so only
    // one executes and the rest replay the stored receipt.
    let _receipt_lock = acquire_receipt_lock(project, &receipt_id, input.timeout_ms)?;

    if let Some(existing) = read_stored_receipt(&store, &receipt_id).await? {
        if existing.task_id != task.id
            || existing.criterion_hash != criterion_hash
            || existing.command != redacted_command
            || existing.command_digest != command_digest
            || existing.code_revision != code_revision
        {
            return Err(RunError::Conflict { receipt_id });
        }
        let evidence = ensure_evidence(project, task, &existing)?;
        return Ok(RunOutcome {
            receipt: existing,
            evidence,
            replayed: true,
        });
    }

    let execution = execute_bounded(
        &project.root,
        &raw_command,
        input.timeout_ms,
        input.max_output_bytes,
    );
    let receipt = RunReceipt {
        schema_version: RUN_RECEIPT_SCHEMA_VERSION.to_string(),
        receipt_id: receipt_id.clone(),
        idempotency_key: key,
        task_id: task.id.clone(),
        criterion_hash,
        criterion_text,
        criterion_index: Some(criterion_index),
        command: redacted_command,
        command_digest,
        exit_code: execution.exit_code,
        duration_ms: execution.duration_ms,
        code_revision,
        output_digest: execution.output_digest,
        result: execution.result,
        termination: execution.termination,
        producer,
        method,
        task_revision: task_revision(task),
        timeout_ms: input.timeout_ms,
        max_output_bytes: input.max_output_bytes,
        artifacts: redacted_artifacts,
        note: redacted_note,
        recorded_at: input.recorded_at,
    };
    receipt.validate()?;
    // Consistency gate: the complete evidence record is validated with
    // the final observed fields before the receipt becomes durable, so
    // a stored receipt never exists without its writable evidence.
    crate::task_evidence::validate_observed_run_support(task, &support_from_receipt(&receipt))?;
    write_stored_receipt(&store, &source_key, &receipt).await?;
    let evidence = ensure_evidence(project, task, &receipt)?;
    Ok(RunOutcome {
        receipt,
        evidence,
        replayed: false,
    })
}

fn is_clean_token(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && !value.chars().any(char::is_control)
        && value.trim() == value
}

fn resolve_key(
    explicit: &Option<String>,
    task_id: &str,
    criterion_hash: &str,
    code_revision: &str,
    raw_command: &str,
) -> Result<String, RunError> {
    if let Some(key) = explicit {
        let trimmed = key.trim().to_string();
        if trimmed.is_empty() || trimmed.len() > 512 || trimmed.chars().any(char::is_control) {
            return Err(RunError::InvalidField("key"));
        }
        return Ok(trimmed);
    }
    let seed = format!("{task_id}|{criterion_hash}|{code_revision}|{raw_command}");
    Ok(format!("auto-{}", &sha256_hex(seed.as_bytes())[..24]))
}

fn receipt_identity(task_id: &str, key: &str) -> String {
    let seed = format!("{task_id}|{key}");
    format!("run-{}", &sha256_hex(seed.as_bytes())[..24])
}

fn receipt_journal_key(receipt_id: &str) -> String {
    format!("{RUN_RECEIPT_KIND}:{receipt_id}")
}

async fn read_stored_receipt(
    store: &SqliteOperationStore,
    receipt_id: &str,
) -> Result<Option<RunReceipt>, RunError> {
    let key = receipt_journal_key(receipt_id);
    let Some(stored) = store
        .operational_receipt(&key)
        .await
        .map_err(|error| RunError::Storage(error.to_string()))?
    else {
        return Ok(None);
    };
    if stored.kind != RUN_RECEIPT_KIND {
        return Err(RunError::Storage(
            "stored run receipt has an unexpected kind".to_string(),
        ));
    }
    let parsed: RunReceipt = serde_json::from_str(&stored.detail)
        .map_err(|_| RunError::Storage("stored run receipt is corrupt".to_string()))?;
    let canonical = parsed.canonical_json();
    if canonical != stored.detail.as_bytes()
        || payload_hash(&canonical) != stored.payload_hash
        || parsed.validate().is_err()
    {
        return Err(RunError::Storage(
            "stored run receipt failed integrity validation".to_string(),
        ));
    }
    Ok(Some(parsed))
}

async fn write_stored_receipt(
    store: &SqliteOperationStore,
    source_key: &str,
    receipt: &RunReceipt,
) -> Result<(), RunError> {
    let payload = receipt.canonical_json();
    let detail = String::from_utf8(payload.clone())
        .map_err(|_| RunError::Storage("run receipt is not valid UTF-8".to_string()))?;
    let key = receipt_journal_key(&receipt.receipt_id);
    store
        .record_operational_receipt(OperationalReceiptInput {
            idempotency_key: key.clone(),
            source_key: source_key.to_string(),
            ref_name: key,
            kind: RUN_RECEIPT_KIND.to_string(),
            payload,
            detail,
        })
        .await
        .map_err(|error| RunError::Storage(error.to_string()))?;
    Ok(())
}

fn support_from_receipt(receipt: &RunReceipt) -> ObservedRunSupport {
    ObservedRunSupport {
        criterion: CriterionSelector::Hash(receipt.criterion_hash.clone()),
        producer: receipt.producer.clone(),
        method: receipt.method.clone(),
        command: receipt.command.clone(),
        exit_code: receipt.exit_code,
        duration_ms: receipt.duration_ms,
        output_digest: receipt.output_digest.clone(),
        receipt_id: receipt.receipt_id.clone(),
        code_revision: Some(receipt.code_revision.clone()),
        result: receipt.result,
        termination: receipt.termination,
        artifacts: receipt.artifacts.clone(),
        note: receipt.note.clone(),
        recorded_at: receipt.recorded_at,
    }
}

fn ensure_evidence(
    project: &ProjectContext,
    task: &Task,
    receipt: &RunReceipt,
) -> Result<EvidenceRecord, RunError> {
    Ok(task_evidence::add_observed_run(
        project,
        task,
        support_from_receipt(receipt),
    )?)
}

/// Acquires the exclusive per-receipt lock so two concurrent
/// invocations of the same idempotency key serialize: one executes
/// and writes the receipt, the other waits (bounded by its own time
/// limit plus the declared margin) and replays it. Giving up never
/// executes a duplicate.
fn acquire_receipt_lock(
    project: &ProjectContext,
    receipt_id: &str,
    timeout_ms: u64,
) -> Result<hodei_boards_backlog::locks::ContentRecordLockGuard, RunError> {
    let wait = Duration::from_millis(timeout_ms.saturating_add(RUN_LOCK_WAIT_MARGIN_MS));
    let deadline = Instant::now() + wait;
    loop {
        match hodei_boards_backlog::locks::acquire_content_record_lock(
            &project.backlog_path,
            RUN_RECEIPT_KIND,
            receipt_id,
        ) {
            Ok(guard) => return Ok(guard),
            Err(hodei_boards_backlog::locks::LockError::TaskContended { .. }) => {
                if Instant::now() >= deadline {
                    return Err(RunError::Contended {
                        receipt_id: receipt_id.to_string(),
                    });
                }
                std::thread::sleep(LOCK_RETRY_INTERVAL);
            }
            Err(error) => return Err(RunError::Storage(error.to_string())),
        }
    }
}

fn observe_code_revision(
    project: &ProjectContext,
    explicit: Option<&str>,
) -> Result<String, RunError> {
    if let Some(revision) = explicit {
        let trimmed = revision.trim().to_string();
        if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
            return Err(RunError::InvalidField("codeRevision"));
        }
        return Ok(trimmed);
    }
    let observed = Command::new("git")
        .args(["rev-parse", "--verify", "HEAD"])
        .current_dir(&project.root)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string())
        .filter(|revision| !revision.is_empty());
    Ok(observed.unwrap_or_else(|| "unknown".to_string()))
}

struct RunExecution {
    exit_code: i32,
    result: ExecutionResult,
    termination: RunTermination,
    duration_ms: u64,
    output_digest: String,
}

struct CaptureState {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    exceeded: bool,
    limit: usize,
}

fn capture_stream<R: Read + Send + 'static>(
    mut reader: R,
    is_stdout: bool,
    state: Arc<Mutex<CaptureState>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut chunk = [0u8; CAPTURE_CHUNK];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) => break,
                Ok(read) => {
                    let Ok(mut capture) = state.lock() else {
                        break;
                    };
                    if capture.exceeded {
                        break;
                    }
                    let total = capture.stdout.len() + capture.stderr.len();
                    let remaining = capture.limit.saturating_sub(total);
                    let take = read.min(remaining);
                    if take > 0 {
                        if is_stdout {
                            capture.stdout.extend_from_slice(&chunk[..take]);
                        } else {
                            capture.stderr.extend_from_slice(&chunk[..take]);
                        }
                    }
                    if read > take {
                        capture.exceeded = true;
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    })
}

fn kill_group(child: &mut Child) {
    kill_process_group(child.id() as i32);
    let _ = child.kill();
    let _ = child.wait();
}

/// Kills every remaining member of the process group led by `pgid`.
/// Descendants that did not start a new session stay in the group and
/// are terminated even after the direct child already exited.
fn kill_process_group(pgid: i32) {
    #[cfg(unix)]
    {
        let _ = nix::sys::signal::killpg(
            nix::unistd::Pid::from_raw(pgid),
            nix::sys::signal::Signal::SIGKILL,
        );
    }
    #[cfg(not(unix))]
    {
        let _ = pgid;
    }
}

/// Joins one output capture thread with a declared grace bound. A
/// descendant that escaped the process group (new session) can keep
/// the pipe open; the reader is detached so the run still returns
/// within a bounded time instead of blocking on the join.
fn join_capture(handle: Option<std::thread::JoinHandle<()>>) {
    let Some(handle) = handle else {
        return;
    };
    let deadline = Instant::now() + CAPTURE_JOIN_GRACE;
    while !handle.is_finished() {
        if Instant::now() >= deadline {
            return;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    let _ = handle.join();
}

fn digest_capture(state: &CaptureState) -> String {
    let mut combined = Vec::with_capacity(state.stdout.len() + state.stderr.len());
    combined.extend_from_slice(&state.stdout);
    combined.extend_from_slice(&state.stderr);
    sha256_hex(&combined)
}

fn execute_bounded(
    cwd: &Path,
    command: &str,
    timeout_ms: u64,
    max_output_bytes: usize,
) -> RunExecution {
    let mut process = Command::new("sh");
    process
        .arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        process.process_group(0);
    }
    let started = Instant::now();
    let mut child = match process.spawn() {
        Ok(child) => child,
        Err(_) => {
            return RunExecution {
                exit_code: RUN_EXIT_SPAWN_FAILED,
                result: ExecutionResult::Fail,
                termination: RunTermination::SpawnFailed,
                duration_ms: 0,
                output_digest: sha256_hex(b""),
            };
        }
    };
    let process_group = child.id() as i32;
    let state = Arc::new(Mutex::new(CaptureState {
        stdout: Vec::new(),
        stderr: Vec::new(),
        exceeded: false,
        limit: max_output_bytes,
    }));
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let stdout_thread = stdout.map(|reader| capture_stream(reader, true, Arc::clone(&state)));
    let stderr_thread = stderr.map(|reader| capture_stream(reader, false, Arc::clone(&state)));
    let deadline = Duration::from_millis(timeout_ms);
    let mut exit_status = None;
    let mut timed_out = false;
    loop {
        let exceeded = state.lock().map(|capture| capture.exceeded).unwrap_or(true);
        if exceeded {
            kill_group(&mut child);
            break;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_status = Some(status);
                break;
            }
            Ok(None) => {
                if started.elapsed() >= deadline {
                    timed_out = true;
                    kill_group(&mut child);
                    break;
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(_) => {
                kill_group(&mut child);
                break;
            }
        }
    }
    // The declared command is over (exited, timed out or over its
    // output limit): terminate every remaining member of its process
    // group so background descendants neither survive as orphans nor
    // keep the capture pipes open past the declared bound.
    kill_process_group(process_group);
    join_capture(stdout_thread);
    join_capture(stderr_thread);
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let capture = state.lock().ok();
    let exceeded = capture.as_ref().is_some_and(|capture| capture.exceeded);
    let output_digest = capture
        .as_ref()
        .map_or_else(|| sha256_hex(b""), |capture| digest_capture(capture));
    if exceeded {
        return RunExecution {
            exit_code: RUN_EXIT_OUTPUT_LIMIT,
            result: ExecutionResult::Fail,
            termination: RunTermination::OutputLimitExceeded,
            duration_ms,
            output_digest,
        };
    }
    if timed_out {
        return RunExecution {
            exit_code: RUN_EXIT_TIMEOUT,
            result: ExecutionResult::Fail,
            termination: RunTermination::TimedOut,
            duration_ms,
            output_digest,
        };
    }
    let exit_code = exit_status.map_or(-1, |status| exit_code_of(&status));
    let result = if exit_code == 0 {
        ExecutionResult::Pass
    } else {
        ExecutionResult::Fail
    };
    RunExecution {
        exit_code,
        result,
        termination: RunTermination::Exited,
        duration_ms,
        output_digest,
    }
}

fn exit_code_of(status: &std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        return status.signal().map_or(1, |signal| 128 + signal);
    }
    #[cfg(not(unix))]
    {
        -1
    }
}

/// Redacts secrets from a command or note before it is stored or
/// printed. Recognizes bearer tokens, URL userinfo, credential flags
/// and environment assignments whose name looks secret.
#[must_use]
pub fn redact_secrets(input: &str) -> String {
    let without_url = redact_url_userinfo(input);
    let without_bearer = redact_bearer(&without_url);
    let without_flags = redact_flag_values(&without_bearer);
    redact_assignments(&without_flags)
}

fn redact_url_userinfo(input: &str) -> String {
    let mut out = String::new();
    let mut rest = input;
    while let Some(at) = rest.find("://") {
        let scheme_end = at + 3;
        out.push_str(&rest[..scheme_end]);
        let after = &rest[scheme_end..];
        let segment_end = after
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '"' | '\'' | '/')
            })
            .unwrap_or(after.len());
        let segment = &after[..segment_end];
        if let Some(credential) = segment.find('@') {
            out.push_str("***@");
            rest = &after[credential + 1..];
        } else {
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn redact_bearer(input: &str) -> String {
    let mut out = String::new();
    let mut rest = input;
    loop {
        let lowered = rest.to_ascii_lowercase();
        let Some(position) = lowered.find("bearer ") else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..position + "bearer ".len()]);
        let after = &rest[position + "bearer ".len()..];
        let end = after
            .find(|character: char| {
                character.is_whitespace() || matches!(character, '"' | '\'' | ';')
            })
            .unwrap_or(after.len());
        out.push_str("***");
        rest = &after[end..];
    }
    out
}

const SECRET_FLAGS: &[&str] = &[
    "--token",
    "--password",
    "--passwd",
    "--secret",
    "--api-key",
    "--apikey",
    "--access-token",
    "--auth-token",
    "--authorization",
    "--credential",
    "--credentials",
];

fn redact_flag_values(input: &str) -> String {
    let mut tokens = Vec::new();
    let mut current = String::new();
    for character in input.chars() {
        if character.is_whitespace() {
            tokens.push(current.clone());
            tokens.push(character.to_string());
            current.clear();
        } else {
            current.push(character);
        }
    }
    tokens.push(current);
    let mut redact_next = false;
    let mut out = String::new();
    for token in tokens {
        if token.trim().is_empty() || token.chars().all(char::is_whitespace) {
            out.push_str(&token);
            continue;
        }
        if redact_next && !token.starts_with('-') {
            out.push_str("***");
            redact_next = false;
            continue;
        }
        redact_next = false;
        let lowered = token.to_ascii_lowercase();
        if let Some((flag, value)) = lowered.split_once('=') {
            if SECRET_FLAGS.contains(&flag) || is_secret_name(&flag.trim_start_matches('-')) {
                if !value.is_empty() {
                    let original_flag = token.split_once('=').map_or(flag, |(left, _)| left);
                    out.push_str(original_flag);
                    out.push_str("=***");
                    continue;
                }
            }
        }
        if SECRET_FLAGS.contains(&lowered.as_str()) {
            redact_next = true;
        }
        out.push_str(&token);
    }
    out
}

fn is_secret_name(name: &str) -> bool {
    let lowered = name.to_ascii_lowercase();
    [
        "token",
        "secret",
        "password",
        "passwd",
        "api-key",
        "api_key",
        "apikey",
        "credential",
        "authorization",
    ]
    .iter()
    .any(|needle| lowered.contains(needle))
}

fn redact_assignments(input: &str) -> String {
    let mut out = String::new();
    let mut current = String::new();
    let push_token = |out: &mut String, token: &str| {
        if let Some((name, value)) = token.split_once('=') {
            let trimmed_name = name.trim_matches(|character| matches!(character, '"' | '\'' | '-'));
            if is_secret_name(trimmed_name) && !value.is_empty() && value != "***" {
                out.push_str(name);
                out.push_str("=***");
                return;
            }
        }
        out.push_str(token);
    };
    for character in input.chars() {
        if character.is_whitespace() {
            push_token(&mut out, &current);
            current.clear();
            out.push(character);
        } else {
            current.push(character);
        }
    }
    push_token(&mut out, &current);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_bearer_url_and_assignments() {
        let redacted = redact_secrets(
            "curl https://alice:hunter2@example.test/x -H 'Authorization: Bearer abc123' API_TOKEN=supersecret",
        );
        assert!(!redacted.contains("hunter2"), "{redacted}");
        assert!(!redacted.contains("abc123"), "{redacted}");
        assert!(!redacted.contains("supersecret"), "{redacted}");
        assert!(
            redacted.contains("https://***@example.test/x"),
            "{redacted}"
        );
    }

    #[test]
    fn fail_exit_code_is_never_zero() {
        assert_eq!(run_cli_exit_code(-1, ExecutionResult::Fail), 1);
        assert_eq!(run_cli_exit_code(0, ExecutionResult::Fail), 1);
        assert_eq!(run_cli_exit_code(3, ExecutionResult::Fail), 3);
        assert_eq!(run_cli_exit_code(124, ExecutionResult::Fail), 124);
        assert_eq!(run_cli_exit_code(300, ExecutionResult::Fail), 255);
        assert_eq!(run_cli_exit_code(0, ExecutionResult::Pass), 0);
    }

    #[test]
    fn redacts_artifact_locators() {
        let redacted = redact_secrets("https://alice:hunter2@example.test/report.json");
        assert!(!redacted.contains("hunter2"), "{redacted}");
        assert!(
            redacted.contains("https://***@example.test/report.json"),
            "{redacted}"
        );
    }

    #[test]
    fn redacts_credential_flags() {
        let redacted = redact_secrets("tool --token=abc123 --password hunter2 --api-key k1");
        assert!(!redacted.contains("abc123"), "{redacted}");
        assert!(!redacted.contains("hunter2"), "{redacted}");
        assert!(!redacted.contains("k1"), "{redacted}");
        assert!(redacted.contains("--token=***"), "{redacted}");
    }
}
