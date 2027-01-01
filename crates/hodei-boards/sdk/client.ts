// Hand-written thin runtime for the generated Boards contracts
// (HDB-90 / DIST-API2). Types and constants come from
// ./generated/boards.ts; this file only marshals calls to the
// existing CLI handlers and translates their JSON documents and
// failures into typed BoardsError values. It implements no
// permission, merge or selection rule: discovery, eligibility,
// claims, context capsules, change previews and sync modes are
// all decided by the server binary.

import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { TextDecoder, TextEncoder } from "node:util";

import {
  BOARDS_ERROR_CODES,
  CAPABILITIES,
  CapabilitiesDescribeInput,
  CapabilitiesDiscoverInput,
  CapabilityManifestEntry,
  CATALOG_SCHEMA_VERSION,
  ChangeApplyDocument,
  ChangeEditInput,
  ChangePreviewDocument,
  PreviewItemRequestInput,
  SyncRunInput,
} from "./generated/boards.js";

/** Extra typed context carried by newer failures (remote
 * transport, HDB-294) without disturbing the historical shape:
 * HTTP status, the revision conflict pair, and whether the
 * refused mutation must never be retried automatically. */
export interface BoardsErrorDetails {
  httpStatus?: number;
  currentRevision?: string;
  expectedRevision?: string;
  taskId?: string;
  /** Configured response-size limit in bytes that a
   * `RESPONSE_TOO_LARGE` failure exceeded (HDB-348). */
  limitBytes?: number;
  /** Bytes actually received (or buffered) when the limit was
   * hit; for a killed overflow it is a lower bound of what the
   * CLI tried to emit. */
  receivedBytes?: number;
  /** True when the refused edit appends to state, so replaying
   * it after re-reading would duplicate the mutation. */
  nonIdempotent?: boolean;
  /** False for conflicts the caller must resolve deliberately;
   * the SDK never retries a mutation on its own. */
  retriable?: boolean;
}

/** Typed SDK failure: stable machine `code`, human message and,
 * for an ambiguous destination, every refused candidate root. */
export class BoardsError extends Error {
  readonly code: string;
  readonly candidates: ReadonlyArray<string>;
  readonly httpStatus?: number;
  readonly currentRevision?: string;
  readonly expectedRevision?: string;
  readonly taskId?: string;
  readonly limitBytes?: number;
  readonly receivedBytes?: number;
  readonly nonIdempotent?: boolean;
  readonly retriable?: boolean;

  constructor(
    code: string,
    message: string,
    candidates: ReadonlyArray<string> = [],
    details: BoardsErrorDetails = {},
  ) {
    super(message);
    this.name = "BoardsError";
    this.code = code;
    this.candidates = candidates;
    this.httpStatus = details.httpStatus;
    this.currentRevision = details.currentRevision;
    this.expectedRevision = details.expectedRevision;
    this.taskId = details.taskId;
    this.limitBytes = details.limitBytes;
    this.receivedBytes = details.receivedBytes;
    this.nonIdempotent = details.nonIdempotent;
    this.retriable = details.retriable;
  }
}

/** Stable code for caller cancellation (HDB-294). Distinct from
 * every server/CLI code so callers can tell "I stopped this"
 * apart from "the server refused this". */
export const BOARDS_CANCELLED_CODE = "CANCELLED";

/** Structural AbortSignal: compatible with the platform signal
 * without requiring the DOM lib, mirroring recipe.ts. */
export interface BoardsAbortSignal {
  readonly aborted: boolean;
  readonly reason?: unknown;
  addEventListener?(
    type: "abort",
    listener: () => void,
    options?: { once?: boolean },
  ): void;
  removeEventListener?(type: "abort", listener: () => void): void;
}

/** Stable code for a CLI response that exceeds the admitted
 * size limit (HDB-348). Distinct from `CLI_NOT_FOUND`: the
 * executable ran, its output simply did not fit. Callers must
 * never treat this as a missing installation, and the SDK
 * never repeats the operation after this failure. */
export const BOARDS_RESPONSE_TOO_LARGE_CODE = "RESPONSE_TOO_LARGE";

/** Stable code for a missing CLI executable (HDB-348). Kept as
 * its own value so "not installed / wrong path" is always
 * distinguishable from size, spawn and server failures. */
export const BOARDS_CLI_NOT_FOUND_CODE = "CLI_NOT_FOUND";

/** Default admitted CLI response size in bytes (stdout plus
 * stderr combined). 16 MiB admits the largest documents the
 * parity checks exercise (a 1,975,727-byte task list) with
 * wide margin, while still bounding memory per invocation. */
export const DEFAULT_MAX_RESPONSE_BYTES = 16 * 1024 * 1024;

/** Smallest admissible configured limit, in bytes. */
export const MIN_MAX_RESPONSE_BYTES = 1;

/** Largest admissible configured limit, in bytes: an explicit
 * upper bound so a misconfigured limit fails fast instead of
 * deferring to platform buffer caps. */
export const MAX_MAX_RESPONSE_BYTES = 1024 * 1024 * 1024;

function resolveMaxResponseBytes(value: number | undefined): number {
  if (value === undefined) {
    return DEFAULT_MAX_RESPONSE_BYTES;
  }
  if (
    !Number.isSafeInteger(value) ||
    value < MIN_MAX_RESPONSE_BYTES ||
    value > MAX_MAX_RESPONSE_BYTES
  ) {
    throw new BoardsError(
      "INVALID_INPUT",
      `maxResponseBytes must be an integer between ${MIN_MAX_RESPONSE_BYTES} and ${MAX_MAX_RESPONSE_BYTES}, got ${String(value)}`,
    );
  }
  return value;
}

function utf8ByteLength(text: string): number {
  return new TextEncoder().encode(text).length;
}

function responseTooLargeError(
  binary: string,
  limitBytes: number,
  receivedBytes: number,
): BoardsError {
  return new BoardsError(
    BOARDS_RESPONSE_TOO_LARGE_CODE,
    `hodei-boards CLI response exceeded the ${limitBytes} byte limit ` +
      `(${receivedBytes} bytes received): ${binary}; narrow the query or raise maxResponseBytes. ` +
      "The operation was executed at most once and is never repeated automatically; " +
      "if it writes state, re-read to confirm its effect before repeating it.",
    [],
    { limitBytes, receivedBytes },
  );
}

/** Per-call options accepted by client methods (HDB-294). */
export interface BoardsCallOptions {
  signal?: BoardsAbortSignal;
  /** Per-call response-size limit in bytes (stdout plus stderr
   * combined); overrides the transport default. A response of
   * exactly this size is admitted, anything larger fails with
   * `RESPONSE_TOO_LARGE` (HDB-348). */
  maxResponseBytes?: number;
}

/** Construction options for {@link CliTransport} (HDB-348). */
export interface CliTransportOptions {
  maxResponseBytes?: number;
}

/** Pagination options for task-list reads (HDB-348). They map to
 * the CLI window flags `--max-count`/`--skip`, applied after
 * filtering and sorting: `maxCount` prints at most that many
 * items, `skip` leaves out the first items. They are not
 * `--limit`, which truncates before the window and collapses
 * the reported total, so the SDK never uses it to paginate. */
export interface TaskListPageOptions extends BoardsCallOptions {
  /** `--max-count`: at most this many tasks; positive integer. */
  maxCount?: number;
  /** `--skip`: leave out this many tasks; non-negative integer. */
  skip?: number;
}

/** Filters accepted by {@link BoardsClient.listTasks}: the same
 * string filters the declarative `task.list` forwarding already
 * delegated to `task list`. */
export interface TaskListQuery {
  status?: string;
  priority?: string;
  type?: string;
  milestone?: string;
  assignee?: string;
  search?: string;
}

/** Throws the typed cancellation error when `signal` is already
 * aborted. Checked before any transport work starts, so a
 * pre-aborted call never reaches the CLI or the network. */
export function throwIfAborted(signal?: BoardsAbortSignal): void {
  if (signal?.aborted === true) {
    throw new BoardsError(
      BOARDS_CANCELLED_CODE,
      "operation cancelled by the caller before it started",
    );
  }
}

export interface RunResult {
  status: number;
  stdout: string;
  stderr: string;
}

/** Executes one CLI invocation and reports its raw outcome.
 * The optional third argument carries the caller's cancellation
 * signal (HDB-294); transports that cannot interrupt in-flight
 * work still honour it before starting. */
export interface BoardsTransport {
  run(args: string[], cwd: string, options?: BoardsCallOptions): RunResult;
  /** Bounded asynchronous execution (HDB-348): the only form
   * that can honour cancellation while a read is in flight and
   * that stops buffering the moment the size limit is crossed.
   * Optional so existing synchronous transports stay compatible;
   * transports without it cannot be interrupted mid-read. */
  runAsync?(
    args: string[],
    cwd: string,
    options?: BoardsCallOptions,
  ): Promise<RunResult>;
}

function isBufferOverflowCode(code: string): boolean {
  return code === "ENOBUFS" || code === "ERR_CHILD_PROCESS_STDIO_MAXBUFFER";
}

function concatChunks(chunks: Uint8Array[], total: number): Uint8Array {
  const joined = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    joined.set(chunk, offset);
    offset += chunk.length;
  }
  return joined;
}

/** Transport over the `hodei-boards` binary via child processes. */
export class CliTransport implements BoardsTransport {
  readonly binary: string;
  readonly maxResponseBytes: number;

  constructor(binary: string, options: CliTransportOptions = {}) {
    this.binary = binary;
    this.maxResponseBytes = resolveMaxResponseBytes(options.maxResponseBytes);
  }

  private resolveLimit(options?: BoardsCallOptions): number {
    return options?.maxResponseBytes === undefined
      ? this.maxResponseBytes
      : resolveMaxResponseBytes(options.maxResponseBytes);
  }

  run(args: string[], cwd: string, options?: BoardsCallOptions): RunResult {
    // spawnSync blocks the event loop and cannot be interrupted
    // once started, so the signal is honoured pre-flight here;
    // cancelling a read in flight requires runAsync.
    throwIfAborted(options?.signal);
    const limit = this.resolveLimit(options);
    // Node applies maxBuffer per stream; limit+1 per stream plus
    // the combined byte check below gives exact combined-limit
    // semantics: exactly `limit` bytes pass, more never do.
    const result = spawnSync(this.binary, args, {
      cwd,
      encoding: "utf8",
      maxBuffer: limit + 1,
    });
    if (result.error !== undefined) {
      const spawnCode = result.error.code ?? "";
      const hint =
        "install the hodei-boards CLI or set HODEI_BOARDS_BIN to its path";
      const detail = redactSensitiveText(result.error.message);
      if (spawnCode === "ENOENT") {
        throw new BoardsError(
          BOARDS_CLI_NOT_FOUND_CODE,
          `hodei-boards CLI not found: ${this.binary} (ENOENT: ${detail}); ${hint}`,
        );
      }
      if (isBufferOverflowCode(spawnCode)) {
        throw responseTooLargeError(
          this.binary,
          limit,
          utf8ByteLength(result.stdout ?? "") +
            utf8ByteLength(result.stderr ?? ""),
        );
      }
      throw new BoardsError(
        "CLI_ERROR",
        `failed to run hodei-boards CLI ${this.binary} (${spawnCode || "spawn error"}: ${detail}); ${hint}`,
      );
    }
    const stdout = result.stdout ?? "";
    const stderr = result.stderr ?? "";
    const received = utf8ByteLength(stdout) + utf8ByteLength(stderr);
    if (received > limit) {
      throw responseTooLargeError(this.binary, limit, received);
    }
    return {
      status: result.status ?? 1,
      stdout,
      stderr,
    };
  }

  /**
   * Bounded asynchronous execution (HDB-348). Buffers stdout and
   * stderr only up to the limit; crossing it terminates the
   * child, destroys its pipes and rejects with
   * `RESPONSE_TOO_LARGE`. Aborting the signal mid-read does the
   * same and rejects with `CANCELLED`. Rejection happens only
   * after the child `close` event, so no process or descriptor
   * outlives the returned promise. The CLI is invoked exactly
   * once per call, whatever the outcome.
   */
  async runAsync(
    args: string[],
    cwd: string,
    options?: BoardsCallOptions,
  ): Promise<RunResult> {
    // Declared async so pre-flight failures (already aborted,
    // invalid limit) reject the promise instead of throwing
    // synchronously from an asynchronous API.
    throwIfAborted(options?.signal);
    const limit = this.resolveLimit(options);
    const binary = this.binary;
    return new Promise<RunResult>((resolvePromise, rejectPromise) => {
      const child = spawn(binary, args, { cwd });
      const stdoutChunks: Uint8Array[] = [];
      const stderrChunks: Uint8Array[] = [];
      let stdoutBytes = 0;
      let stderrBytes = 0;
      let pendingFailure: BoardsError | null = null;
      let spawnError: (Error & { code?: string }) | null = null;
      let settled = false;
      let killTimer: number | undefined;

      const clearKillTimer = (): void => {
        if (killTimer !== undefined) {
          clearTimeout(killTimer);
          killTimer = undefined;
        }
      };

      const terminateChild = (): void => {
        child.stdout.destroy?.();
        child.stderr.destroy?.();
        child.kill("SIGTERM");
        killTimer = setTimeout(() => {
          child.kill("SIGKILL");
        }, 250);
      };

      const fail = (error: BoardsError): void => {
        if (pendingFailure === null && spawnError === null) {
          pendingFailure = error;
          terminateChild();
        }
      };

      const onAbort = (): void => {
        fail(
          new BoardsError(
            BOARDS_CANCELLED_CODE,
            "operation cancelled by the caller during CLI execution",
          ),
        );
      };
      const signal = options?.signal;
      signal?.addEventListener?.("abort", onAbort, { once: true });

      const onData =
        (chunks: Uint8Array[], add: (n: number) => void) =>
        (chunk: Uint8Array): void => {
          if (pendingFailure !== null || spawnError !== null) {
            return;
          }
          chunks.push(chunk);
          add(chunk.length);
          const received = stdoutBytes + stderrBytes;
          if (received > limit) {
            fail(responseTooLargeError(binary, limit, received));
          }
        };
      child.stdout.on("data", onData(stdoutChunks, (n) => {
        stdoutBytes += n;
      }));
      child.stderr.on("data", onData(stderrChunks, (n) => {
        stderrBytes += n;
      }));

      child.on("error", (error) => {
        spawnError = error;
      });
      child.on("close", (code) => {
        if (settled) {
          return;
        }
        settled = true;
        clearKillTimer();
        signal?.removeEventListener?.("abort", onAbort);
        if (pendingFailure !== null) {
          rejectPromise(pendingFailure);
          return;
        }
        if (spawnError !== null) {
          const spawnCode = spawnError.code ?? "";
          const detail = redactSensitiveText(spawnError.message);
          const hint =
            "install the hodei-boards CLI or set HODEI_BOARDS_BIN to its path";
          if (spawnCode === "ENOENT") {
            rejectPromise(
              new BoardsError(
                BOARDS_CLI_NOT_FOUND_CODE,
                `hodei-boards CLI not found: ${binary} (ENOENT: ${detail}); ${hint}`,
              ),
            );
          } else {
            rejectPromise(
              new BoardsError(
                "CLI_ERROR",
                `failed to run hodei-boards CLI ${binary} (${spawnCode || "spawn error"}: ${detail}); ${hint}`,
              ),
            );
          }
          return;
        }
        const decoder = new TextDecoder();
        resolvePromise({
          status: code ?? 1,
          stdout: decoder.decode(concatChunks(stdoutChunks, stdoutBytes)),
          stderr: decoder.decode(concatChunks(stderrChunks, stderrBytes)),
        });
      });
    });
  }
}

export interface DiscoveryDocument {
  schemaVersion: number;
  catalogVersion: number;
  versionStatus: string;
  requestedVersion: number;
  count: number;
  capabilities: CapabilityManifestEntry[];
  [key: string]: unknown;
}

export interface CapabilityDescriptionDocument {
  id: string;
  status: string;
  reason: string;
  [key: string]: unknown;
}

export interface DestinationExplanation {
  ambiguous: boolean;
  selectedRoot: string | null;
  candidates: Array<{ root: string; selected: boolean; [key: string]: unknown }>;
  [key: string]: unknown;
}

export interface NextCandidateView {
  taskId: string;
  [key: string]: unknown;
}

export interface NextPreviewDocument {
  selected: NextCandidateView | null;
  rankedEligible: NextCandidateView[];
  reserved: boolean;
  [key: string]: unknown;
}

export interface NextClaimDocument {
  outcome: string;
  reserved: boolean;
  candidate?: NextCandidateView;
  record?: unknown;
  capsuleDelivery?: unknown;
  [key: string]: unknown;
}

export interface ContextCapsuleDocument {
  schemaVersion?: string | number;
  capsuleId?: string;
  identity?: { taskId?: string; [key: string]: unknown };
  [key: string]: unknown;
}

/** JSON document of `task list --json` (HDB-348), exactly as the
 * CLI emits it: `total` and `nextSkip` appear only when the
 * `--max-count`/`--skip` window cuts the result, and `nextSkip`
 * is then `null` when no further page follows. Without a cut
 * both fields are absent, never invented by the SDK. */
export interface TaskListDocument {
  schemaVersion: number;
  kind: string;
  tasks: Array<{ id?: string; [key: string]: unknown }>;
  total?: number;
  nextSkip?: number | null;
  [key: string]: unknown;
}


/** One light card of a board/history page (HDB-362), exactly as
 * the shared query core renders it over the CLI: IDs, order and
 * cursor match the GUI HTTP page contract for the same query and
 * snapshot. `claimSummary` is null on this surface (declared in
 * the query-core contract); a light card is never a full record. */
export interface CardPageItem {
  taskRef: { project: string; source: string; id: string };
  title?: string;
  status?: string;
  assignee?: string[];
  tags?: string[];
  milestone?: string | null;
  checklistCounts?: { done: number; total: number };
  claimSummary?: unknown;
  eventTime?: string | null;
  [key: string]: unknown;
}

/** JSON page document of `task board-cards` / `task history-tasks`
 * (HDB-362): one cursor page plus its snapshot coordinates. */
export interface CardPageDocument {
  items: CardPageItem[];
  totalVisible: number;
  nextCursor: string | null;
  snapshotRevision: string;
  reanchored: boolean;
  [key: string]: unknown;
}

/** Board query (HDB-362): omit `statusId` for the global manual
 * order; name a column for that column only (the terminal column
 * reads by completion recency). The variant is part of query
 * identity: cursors never port across variants. */
export interface BoardCardsQuery {
  statusId?: string;
}

/** History query (HDB-362): the combined filters of the shared
 * core. `unknownDate` cannot combine with `from`/`until` (the
 * server answers 400 and so does this client surface by parity). */
export interface HistoryTasksQuery {
  scope?: "all" | "completed" | "archived";
  from?: string;
  until?: string;
  q?: string;
  assignee?: string;
  tag?: string;
  milestone?: string;
  unknownDate?: boolean;
  tzOffsetMinutes?: number;
}

/** Page options of the parity reads (HDB-362): `limit` is the
 * page size (1..100, core default 20 when omitted server-side);
 * `after` is the opaque `nextCursor` of the previous page. */
export interface CardPageOptions extends BoardsCallOptions {
  limit?: number;
  after?: string;
}

/** Options of the explicit page iterators (HDB-362). */
export interface CardPageIterationOptions extends BoardsCallOptions {
  /** Page size requested on every fetch (1..100, default 20). */
  pageSize?: number;
}

const ERROR_CODE_PATTERN = /^[A-Z][A-Z0-9_]*$/;

const CODES_BY_SPECIFICITY: ReadonlyArray<string> = [...BOARDS_ERROR_CODES].sort(
  (left, right) => right.length - left.length,
);

function isJsonObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function structuredCode(value: unknown): string | null {
  if (!isJsonObject(value)) {
    return null;
  }
  const direct = value.code;
  if (typeof direct === "string" && ERROR_CODE_PATTERN.test(direct.trim())) {
    return direct.trim();
  }
  const error = value.error;
  if (typeof error === "string" && ERROR_CODE_PATTERN.test(error.trim())) {
    return error.trim();
  }
  if (
    isJsonObject(error) &&
    typeof error.code === "string" &&
    ERROR_CODE_PATTERN.test(error.code.trim())
  ) {
    return error.code.trim();
  }
  return null;
}

function matchCodeToken(text: string, code: string): boolean {
  const escaped = code.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
  const pattern = new RegExp(`(?<![A-Z0-9_])${escaped}(?![A-Z0-9_])`);
  return pattern.test(text);
}

function extractCode(stdout: string, stderr: string, parsed?: unknown): string {
  const fromParsed = structuredCode(parsed);
  if (fromParsed !== null) {
    return fromParsed;
  }
  const fromStderrJson = structuredCode(parseJson(stderr.trim()));
  if (fromStderrJson !== null) {
    return fromStderrJson;
  }
  const combined = `${stdout}\n${stderr}`;
  for (const code of CODES_BY_SPECIFICITY) {
    if (matchCodeToken(combined, code)) {
      return code;
    }
  }
  return "CLI_ERROR";
}

function parseJson(text: string): unknown {
  try {
    return JSON.parse(text) as unknown;
  } catch {
    return null;
  }
}

function isCandidateView(value: unknown): value is NextCandidateView {
  return isJsonObject(value) && typeof value.taskId === "string";
}

function validateNextPreview(
  document: Record<string, unknown>,
): NextPreviewDocument {
  if (typeof document.reserved !== "boolean") {
    throw new BoardsError(
      "INVALID_RESPONSE",
      "invalid nextPreview document: expected boolean reserved field",
    );
  }
  const selected = document.selected;
  if (selected !== null && !isCandidateView(selected)) {
    throw new BoardsError(
      "INVALID_RESPONSE",
      "invalid nextPreview document: expected selected to be null or a candidate with taskId",
    );
  }
  if (
    !Array.isArray(document.rankedEligible) ||
    !document.rankedEligible.every(isCandidateView)
  ) {
    throw new BoardsError(
      "INVALID_RESPONSE",
      "invalid nextPreview document: expected rankedEligible to be an array of candidates with taskId",
    );
  }
  return document as NextPreviewDocument;
}

/**
 * Typed client for one project root. Every method delegates to a
 * catalogued CLI handler; the only client-side gates are the two
 * explicit negotiations the server itself performs: destination
 * uniqueness (via `context explain`) before any write, and the
 * catalog version (refused, never silently downgraded).
 */
export type DeclarativeOutcomeStatus =
  | "pending_confirmation"
  | "succeeded"
  | "rejected";

export type DeclarativeProfile = "read" | "write";

export type DeclarativeOperationKind =
  | "read"
  | "preview"
  | "write"
  | "destructive";

export interface DeclarativeExample {
  op: string;
  payload: Record<string, unknown>;
  contract: CapabilityManifestEntry;
  operationKind: DeclarativeOperationKind;
  requiresConfirmation: boolean;
  mutatesState: boolean;
  requiredFields: ReadonlyArray<string>;
  description: string;
}

export interface DeclarativeInputIssue {
  field: string;
  code: "MISSING_REQUIRED_FIELD" | "INVALID_TYPE" | "EMPTY_VALUE";
  message: string;
}

export interface DeclarativeValidationResult {
  valid: boolean;
  op: string;
  missingFields: ReadonlyArray<string>;
  issues: ReadonlyArray<DeclarativeInputIssue>;
  contract: CapabilityManifestEntry | null;
  operationKind: DeclarativeOperationKind | null;
  requiresConfirmation: boolean;
  mutatesState: boolean;
}

export interface DeclarativeOperationRequest {
  op: string;
  payload?: Record<string, unknown>;
  profile?: DeclarativeProfile;
  actor?: string;
  surface?: "cli" | "mcp" | "webmcp";
  version?: number;
  confirmed?: boolean;
  httpStatus?: number;
  /** Caller cancellation (HDB-294): an aborted signal rejects
   * the operation with code CANCELLED before anything runs. */
  signal?: BoardsAbortSignal;
}

export interface DeclarativeOperationResult<T = unknown> {
  status: DeclarativeOutcomeStatus;
  op: string;
  operationKind: DeclarativeOperationKind | null;
  requiresConfirmation: boolean;
  executed: boolean;
  mutated: boolean;
  code: string;
  message: string;
  missingFields: ReadonlyArray<string>;
  httpStatus?: number;
  exitStatus?: number;
  contract: CapabilityManifestEntry | null;
  data?: T;
}

const SENSITIVE_KEY_PATTERN =
  /((?:"|')?(?:authorization|cookie|set-cookie|password|passwd|secret|api[_-]?key|access[_-]?token|refresh[_-]?token|private[_-]?key|credential|token)(?:"|')?\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;}\]]+)/gi;
const BEARER_PATTERN = /\b(Bearer)\s+[A-Za-z0-9._~+/=-]+/gi;
const KNOWN_SECRET_PREFIX_PATTERN =
  /\b(?:sk-[A-Za-z0-9_-]{8,}|gh[pousr]_[A-Za-z0-9]{10,}|eyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+)\b/g;

/**
 * Redacts likely credentials and secret values from diagnostic
 * messages while preserving field names and machine error codes.
 */
export function redactSensitiveText(text: string): string {
  return text
    .replace(BEARER_PATTERN, "$1 [REDACTED]")
    .replace(KNOWN_SECRET_PREFIX_PATTERN, "[REDACTED]")
    .replace(SENSITIVE_KEY_PATTERN, (_match, prefix: string) => {
      if (prefix.includes('"')) {
        return `${prefix}"[REDACTED]"`;
      }
      if (prefix.includes("'")) {
        return `${prefix}'[REDACTED]'`;
      }
      return `${prefix}[REDACTED]`;
    });
}

function isHttpSuccess(status: number): boolean {
  return Number.isInteger(status) && status >= 200 && status < 300;
}

function extractResponseHttpStatus(value: unknown): number | undefined {
  if (!isJsonObject(value)) {
    return undefined;
  }
  const candidate = value.httpStatus ?? value.statusCode;
  return typeof candidate === "number" && Number.isFinite(candidate)
    ? candidate
    : undefined;
}

/** Looks up one capability contract in the generated catalog. */
export function findCapabilityContract(
  op: string,
): CapabilityManifestEntry | null {
  return CAPABILITIES.find((entry) => entry.id === op) ?? null;
}

/**
 * Classifies one capability contract so callers explicitly
 * distinguish `change.preview` (read-only preview token mint)
 * from writing operations such as `task.edit` or destructive ones.
 */
export function classifyOperation(
  entry: CapabilityManifestEntry,
): DeclarativeOperationKind {
  if (entry.id === "change.preview") {
    return "preview";
  }
  if (entry.effects === "destructive") {
    return "destructive";
  }
  if (entry.permission === "write" || entry.effects === "write") {
    return "write";
  }
  return "read";
}

function operationRequiresConfirmation(
  entry: CapabilityManifestEntry,
): boolean {
  return entry.permission === "write" || entry.effects !== "read-only";
}

function exampleValueForField(field: string, op: string): unknown {
  switch (field) {
    case "actor":
      return "agent-1";
    case "acceptBy":
      return "reviewer-1";
    case "title":
      return `Example ${op}`;
    case "id":
      return op.startsWith("capabilities.") ? "task.view" : "TASK-1";
    case "taskId":
      return "TASK-1";
    case "token":
      return "<preview-token>";
    case "items":
      return op === "change.preview"
        ? [{ taskId: "TASK-1", edit: { status: "In Progress" } }]
        : ["criterion-1"];
    case "number":
      return 1;
    case "generation":
      return 1;
    case "body":
      return "Example message";
    case "content":
      return "Example document content";
    case "query":
      return "example";
    case "name":
      return "M1";
    case "from":
      return "M1";
    case "to":
      return "M2";
    case "method":
      return "test";
    case "producer":
      return "sdk-console";
    case "result":
      return "pass";
    default:
      return `<${field}>`;
  }
}

/**
 * Builds a pure, contract-derived example for `op` without
 * calling the transport or mutating any state.
 */
export function buildContractExample(op: string): DeclarativeExample {
  const contract = findCapabilityContract(op);
  if (contract === null) {
    throw new BoardsError(
      "CAPABILITY_UNAVAILABLE",
      `unknown capability contract: ${op}`,
    );
  }
  const payload: Record<string, unknown> = {};
  for (const field of contract.required) {
    payload[field] = exampleValueForField(field, op);
  }
  const operationKind = classifyOperation(contract);
  const requiresConfirmation = operationRequiresConfirmation(contract);
  const description =
    operationKind === "preview"
      ? "Read-only preview: validates and mints a preview token without mutating tasks."
      : operationKind === "read"
        ? "Read-only query: never mutates state."
        : operationKind === "destructive"
          ? "Destructive write: requires explicit confirmation before execution."
          : "Write operation: requires explicit confirmation before execution.";
  return {
    op: contract.id,
    payload,
    contract,
    operationKind,
    requiresConfirmation,
    mutatesState: requiresConfirmation,
    requiredFields: [...contract.required],
    description,
  };
}

/** Lists pure contract-derived examples for every catalogued capability. */
export function listContractExamples(): ReadonlyArray<DeclarativeExample> {
  return [...CAPABILITIES]
    .sort((left, right) => left.id.localeCompare(right.id))
    .map((entry) => buildContractExample(entry.id));
}

/**
 * Validates declarative input against the generated capability
 * contract. Reports exact missing fields without exposing secrets
 * or executing any side effects.
 */
export function validateDeclarativeOperation(
  op: string,
  payload?: unknown,
): DeclarativeValidationResult {
  const contract = findCapabilityContract(op);
  if (contract === null) {
    return {
      valid: false,
      op,
      missingFields: [],
      issues: [
        {
          field: "op",
          code: "INVALID_TYPE",
          message: `unknown capability contract: ${op}`,
        },
      ],
      contract: null,
      operationKind: null,
      requiresConfirmation: false,
      mutatesState: false,
    };
  }
  const operationKind = classifyOperation(contract);
  const requiresConfirmation = operationRequiresConfirmation(contract);
  const missingFields: string[] = [];
  const issues: DeclarativeInputIssue[] = [];

  if (payload !== undefined && !isJsonObject(payload)) {
    issues.push({
      field: "payload",
      code: "INVALID_TYPE",
      message: "payload must be a JSON object",
    });
    return {
      valid: false,
      op,
      missingFields: [...contract.required],
      issues,
      contract,
      operationKind,
      requiresConfirmation,
      mutatesState: requiresConfirmation,
    };
  }

  const input = (payload ?? {}) as Record<string, unknown>;
  for (const field of contract.required) {
    const value = input[field];
    if (!(field in input) || value === undefined || value === null) {
      missingFields.push(field);
      issues.push({
        field,
        code: "MISSING_REQUIRED_FIELD",
        message: `missing required field: ${field}`,
      });
      continue;
    }
    if (typeof value === "string" && value.trim() === "") {
      missingFields.push(field);
      issues.push({
        field,
        code: "EMPTY_VALUE",
        message: `required field must not be empty: ${field}`,
      });
      continue;
    }
    if (field === "items" && (!Array.isArray(value) || value.length === 0)) {
      issues.push({
        field,
        code: "INVALID_TYPE",
        message: "required field items must be a non-empty array",
      });
    }
  }

  // Optional task.list window (HDB-348): invalid pagination is
  // rejected here so executeDeclarative never spawns the CLI.
  if (op === "task.list") {
    if (input.maxCount !== undefined && !isValidMaxCount(input.maxCount)) {
      issues.push({
        field: "maxCount",
        code: "INVALID_TYPE",
        message: "maxCount must be a positive integer (1 or greater)",
      });
    }
    if (input.skip !== undefined && !isValidSkip(input.skip)) {
      issues.push({
        field: "skip",
        code: "INVALID_TYPE",
        message: "skip must be a non-negative integer (0 or greater)",
      });
    }
  }

  return {
    valid: issues.length === 0,
    op,
    missingFields,
    issues,
    contract,
    operationKind,
    requiresConfirmation,
    mutatesState: requiresConfirmation,
  };
}

function pushStringFlag(args: string[], flag: string, value: unknown): void {
  if (typeof value === "string" && value.trim() !== "") {
    args.push(flag, value);
  }
}

function isValidMaxCount(value: unknown): value is number {
  return (
    typeof value === "number" && Number.isSafeInteger(value) && value >= 1
  );
}

function isValidSkip(value: unknown): value is number {
  return (
    typeof value === "number" && Number.isSafeInteger(value) && value >= 0
  );
}

/** Fails fast on pagination values the CLI window would reject,
 * before any process is spawned (HDB-348). */
function assertValidTaskListPagination(maxCount: unknown, skip: unknown): void {
  if (maxCount !== undefined && !isValidMaxCount(maxCount)) {
    throw new BoardsError(
      "INVALID_INPUT",
      `maxCount must be a positive integer (1 or greater), got ${String(maxCount)}`,
    );
  }
  if (skip !== undefined && !isValidSkip(skip)) {
    throw new BoardsError(
      "INVALID_INPUT",
      `skip must be a non-negative integer (0 or greater), got ${String(skip)}`,
    );
  }
}

function pushTaskListFilterFlags(
  args: string[],
  source: Record<string, unknown>,
): void {
  pushStringFlag(args, "--status", source.status);
  pushStringFlag(args, "--priority", source.priority);
  pushStringFlag(args, "--type", source.type);
  pushStringFlag(args, "--milestone", source.milestone);
  pushStringFlag(args, "--assignee", source.assignee);
  pushStringFlag(args, "--search", source.search);
}

function pushTaskListPaginationArgs(
  args: string[],
  maxCount: unknown,
  skip: unknown,
): void {
  if (isValidMaxCount(maxCount)) args.push("--max-count", String(maxCount));
  if (isValidSkip(skip)) args.push("--skip", String(skip));
}

function buildTaskListCliArgs(
  source: Record<string, unknown>,
  maxCount: unknown,
  skip: unknown,
): string[] {
  const args = ["task", "list"];
  pushTaskListFilterFlags(args, source);
  pushTaskListPaginationArgs(args, maxCount, skip);
  args.push("--json");
  return args;
}


/** Fails fast on a page size the shared core would reject,
 * before any process is spawned (HDB-362). */
function assertValidCardPageLimit(limit: unknown): void {
  if (
    limit !== undefined &&
    !(typeof limit === "number" && Number.isSafeInteger(limit) && limit >= 1 && limit <= 100)
  ) {
    throw new BoardsError(
      "INVALID_INPUT",
      `limit must be an integer between 1 and 100, got ${String(limit)}`,
    );
  }
}

function buildBoardCardsCliArgs(
  query: BoardCardsQuery,
  limit: unknown,
  after: unknown,
): string[] {
  assertValidCardPageLimit(limit);
  const args = ["task", "board-cards"];
  pushStringFlag(args, "--status-id", query.statusId);
  if (typeof limit === "number") args.push("--limit", String(limit));
  pushStringFlag(args, "--after", after);
  args.push("--json");
  return args;
}

function buildHistoryTasksCliArgs(
  query: HistoryTasksQuery,
  limit: unknown,
  after: unknown,
): string[] {
  assertValidCardPageLimit(limit);
  const args = ["task", "history-tasks"];
  pushStringFlag(args, "--scope", query.scope);
  pushStringFlag(args, "--from", query.from);
  pushStringFlag(args, "--until", query.until);
  pushStringFlag(args, "--q", query.q);
  pushStringFlag(args, "--assignee", query.assignee);
  pushStringFlag(args, "--tag", query.tag);
  pushStringFlag(args, "--milestone", query.milestone);
  if (query.unknownDate === true) args.push("--unknown-date");
  if (query.tzOffsetMinutes !== undefined) {
    args.push("--tz-offset-minutes", String(query.tzOffsetMinutes));
  }
  if (typeof limit === "number") args.push("--limit", String(limit));
  pushStringFlag(args, "--after", after);
  args.push("--json");
  return args;
}

function buildDeclarativeCliArgs(
  op: string,
  payload: Record<string, unknown>,
): string[] | null {
  switch (op) {
    case "task.create": {
      const args = ["task", "create", String(payload.title)];
      pushStringFlag(args, "--description", payload.description);
      pushStringFlag(args, "--status", payload.status);
      pushStringFlag(args, "--priority", payload.priority);
      pushStringFlag(args, "--type", payload.type);
      pushStringFlag(args, "--milestone", payload.milestone);
      pushStringFlag(args, "--assignee", payload.assignee);
      args.push("--json");
      return args;
    }
    case "task.edit": {
      const args = ["task", "edit", String(payload.id)];
      pushStringFlag(args, "--title", payload.title);
      pushStringFlag(args, "--description", payload.description);
      pushStringFlag(args, "--status", payload.status);
      pushStringFlag(args, "--priority", payload.priority);
      pushStringFlag(args, "--type", payload.type);
      pushStringFlag(args, "--milestone", payload.milestone);
      pushStringFlag(args, "--assignee", payload.assignee);
      pushStringFlag(args, "--expected-revision", payload.expectedRevision);
      args.push("--json");
      return args;
    }
    case "task.view":
      return ["task", "view", String(payload.id), "--json"];
    case "task.list":
      return buildTaskListCliArgs(payload, payload.maxCount, payload.skip);
    default:
      return null;
  }
}

function jsonDocumentFromResult(
  result: RunResult,
): Record<string, unknown> {
  const parsed = parseJson(result.stdout.trim());
  if (result.status !== 0) {
    throw new BoardsError(
      extractCode(result.stdout, result.stderr, parsed),
      result.stderr.trim() || result.stdout.trim() || "command failed",
    );
  }
  if (!isJsonObject(parsed)) {
    throw new BoardsError(
      "INVALID_RESPONSE",
      `expected a JSON document, got: ${result.stdout.slice(0, 200)}`,
    );
  }
  return parsed;
}

function documentFromResult(
  result: RunResult,
  fallbackMessage: string,
): Record<string, unknown> {
  const parsed = parseJson(result.stdout.trim());
  if (!isJsonObject(parsed)) {
    const code =
      result.status === 0
        ? "INVALID_RESPONSE"
        : extractCode(result.stdout, result.stderr, parsed);
    throw new BoardsError(code, result.stderr.trim() || fallbackMessage);
  }
  return parsed;
}

export class BoardsClient {
  readonly transport: BoardsTransport;
  readonly projectRoot: string;

  constructor(transport: BoardsTransport, projectRoot: string) {
    this.transport = transport;
    this.projectRoot = projectRoot;
  }

  private runJson<T extends object>(
    args: string[],
    cwd?: string,
    options?: BoardsCallOptions,
  ): T {
    throwIfAborted(options?.signal);
    const result = this.transport.run(args, cwd ?? this.projectRoot, options);
    return jsonDocumentFromResult(result) as T;
  }

  private async runTransportAsync(
    args: string[],
    cwd: string,
    options?: BoardsCallOptions,
  ): Promise<RunResult> {
    throwIfAborted(options?.signal);
    if (this.transport.runAsync === undefined) {
      throw new BoardsError(
        "CLI_ERROR",
        "transport does not support bounded asynchronous execution; use CliTransport.runAsync for cancellable reads",
      );
    }
    return this.transport.runAsync(args, cwd, options);
  }

  private async runJsonAsync<T extends object>(
    args: string[],
    cwd?: string,
    options?: BoardsCallOptions,
  ): Promise<T> {
    const result = await this.runTransportAsync(
      args,
      cwd ?? this.projectRoot,
      options,
    );
    return jsonDocumentFromResult(result) as T;
  }

  /**
   * Resolves the destination of `startDir` without writing. An
   * ambiguous start (several enclosing projects, none selected)
   * throws `AMBIGUOUS_DESTINATION` with every candidate root,
   * before any project is opened for writing.
   */
  explainDestination(
    startDir: string,
    options?: BoardsCallOptions,
  ): DestinationExplanation {
    throwIfAborted(options?.signal);
    const result = this.transport.run(
      ["context", "explain", "--json", "--cwd", startDir],
      this.projectRoot,
      options,
    );
    const document = documentFromResult(
      result,
      `expected a JSON document, got: ${result.stdout.slice(0, 200)}`,
    ) as DestinationExplanation;
    return this.checkDestination(document, startDir);
  }

  /** Asynchronous twin of {@link explainDestination} (HDB-348):
   * bounded, cancellable while the CLI read is in flight. */
  async explainDestinationAsync(
    startDir: string,
    options?: BoardsCallOptions,
  ): Promise<DestinationExplanation> {
    const result = await this.runTransportAsync(
      ["context", "explain", "--json", "--cwd", startDir],
      this.projectRoot,
      options,
    );
    const document = documentFromResult(
      result,
      `expected a JSON document, got: ${result.stdout.slice(0, 200)}`,
    ) as DestinationExplanation;
    return this.checkDestination(document, startDir);
  }

  private checkDestination(
    document: DestinationExplanation,
    startDir: string,
  ): DestinationExplanation {
    const candidates = document.candidates ?? [];
    const selected = candidates.some((candidate) => candidate.selected);
    if (document.ambiguous || (candidates.length > 1 && !selected)) {
      throw new BoardsError(
        "AMBIGUOUS_DESTINATION",
        `ambiguous destination from ${startDir}: ${candidates.length} candidates`,
        candidates.map((candidate) => candidate.root),
      );
    }
    if (candidates.length === 0 || !document.selectedRoot) {
      throw new BoardsError(
        "PROJECT_NOT_FOUND",
        `no project found from ${startDir}`,
      );
    }
    return document;
  }

  /** Destination gate applied before every writing method. */
  requireUniqueDestination(
    startDir?: string,
    options?: BoardsCallOptions,
  ): DestinationExplanation {
    return this.explainDestination(startDir ?? this.projectRoot, options);
  }

  /** Asynchronous twin of {@link requireUniqueDestination}. */
  requireUniqueDestinationAsync(
    startDir?: string,
    options?: BoardsCallOptions,
  ): Promise<DestinationExplanation> {
    return this.explainDestinationAsync(
      startDir ?? this.projectRoot,
      options,
    );
  }

  /**
   * Discovers the catalog for one actor and version. A requested
   * version other than the served one throws
   * `INCOMPATIBLE_VERSION`; there is no silent downgrade.
   */
  discover(
    input: CapabilitiesDiscoverInput = {},
    options?: BoardsCallOptions,
  ): DiscoveryDocument {
    throwIfAborted(options?.signal);
    const requested = input.version ?? CATALOG_SCHEMA_VERSION;
    if (requested !== CATALOG_SCHEMA_VERSION) {
      throw new BoardsError(
        "INCOMPATIBLE_VERSION",
        `incompatible catalog version ${requested}; supported version is ${CATALOG_SCHEMA_VERSION}`,
      );
    }
    const args = ["capabilities", "discover", "--json"];
    if (input.actor !== undefined) args.push("--actor", input.actor);
    if (input.permission !== undefined) args.push("--permission", input.permission);
    if (input.surface !== undefined) args.push("--surface", input.surface);
    args.push("--version", String(requested));
    const document = this.runJson<DiscoveryDocument>(args, undefined, options);
    if (document.versionStatus === "unsupported") {
      throw new BoardsError(
        "INCOMPATIBLE_VERSION",
        `server refused catalog version ${requested}`,
      );
    }
    return document;
  }

  /** Asynchronous twin of {@link discover} (HDB-348). */
  async discoverAsync(
    input: CapabilitiesDiscoverInput = {},
    options?: BoardsCallOptions,
  ): Promise<DiscoveryDocument> {
    throwIfAborted(options?.signal);
    const requested = input.version ?? CATALOG_SCHEMA_VERSION;
    if (requested !== CATALOG_SCHEMA_VERSION) {
      throw new BoardsError(
        "INCOMPATIBLE_VERSION",
        `incompatible catalog version ${requested}; supported version is ${CATALOG_SCHEMA_VERSION}`,
      );
    }
    const args = ["capabilities", "discover", "--json"];
    if (input.actor !== undefined) args.push("--actor", input.actor);
    if (input.permission !== undefined) args.push("--permission", input.permission);
    if (input.surface !== undefined) args.push("--surface", input.surface);
    args.push("--version", String(requested));
    const document =
      await this.runJsonAsync<DiscoveryDocument>(args, undefined, options);
    if (document.versionStatus === "unsupported") {
      throw new BoardsError(
        "INCOMPATIBLE_VERSION",
        `server refused catalog version ${requested}`,
      );
    }
    return document;
  }

  /**
   * Describes one capability for this actor, surface and version.
   * The server answers absent and denied verdicts with exit 1 but
   * still prints the JSON document; this method returns that
   * document either way so callers can branch on `status` and
   * `reason` instead of conflating the two failures.
   */
  describeCapability(
    id: string,
    input: CapabilitiesDescribeInput = { id },
    options?: BoardsCallOptions,
  ): CapabilityDescriptionDocument {
    throwIfAborted(options?.signal);
    const args = ["capabilities", "describe", id, "--json"];
    if (input.actor !== undefined) args.push("--actor", input.actor);
    if (input.permission !== undefined) args.push("--permission", input.permission);
    if (input.surface !== undefined) args.push("--surface", input.surface);
    args.push("--version", String(input.version ?? CATALOG_SCHEMA_VERSION));
    const result = this.transport.run(args, this.projectRoot, options);
    return documentFromResult(
      result,
      result.stdout.trim() || "capability describe failed",
    ) as CapabilityDescriptionDocument;
  }

  /** Asynchronous twin of {@link describeCapability} (HDB-348). */
  async describeCapabilityAsync(
    id: string,
    input: CapabilitiesDescribeInput = { id },
    options?: BoardsCallOptions,
  ): Promise<CapabilityDescriptionDocument> {
    throwIfAborted(options?.signal);
    const args = ["capabilities", "describe", id, "--json"];
    if (input.actor !== undefined) args.push("--actor", input.actor);
    if (input.permission !== undefined) args.push("--permission", input.permission);
    if (input.surface !== undefined) args.push("--surface", input.surface);
    args.push("--version", String(input.version ?? CATALOG_SCHEMA_VERSION));
    const result = await this.runTransportAsync(
      args,
      this.projectRoot,
      options,
    );
    return documentFromResult(
      result,
      result.stdout.trim() || "capability describe failed",
    ) as CapabilityDescriptionDocument;
  }

  /** Read-only next-work selection; reserves nothing. */
  nextPreview(options?: BoardsCallOptions): NextPreviewDocument {
    const document = this.runJson<Record<string, unknown>>(
      ["task", "next", "--json"],
      undefined,
      options,
    );
    return validateNextPreview(document);
  }

  /** Asynchronous twin of {@link nextPreview} (HDB-348). */
  async nextPreviewAsync(
    options?: BoardsCallOptions,
  ): Promise<NextPreviewDocument> {
    const document = await this.runJsonAsync<Record<string, unknown>>(
      ["task", "next", "--json"],
      undefined,
      options,
    );
    return validateNextPreview(document);
  }

  /** Reserves the next eligible task for `actor` via the server
   * coordinated selection and claim primitives. */
  nextClaim(
    actor: string,
    options: { ttl?: number; budget?: number; signal?: BoardsAbortSignal } = {},
  ): NextClaimDocument {
    this.requireUniqueDestination(undefined, options);
    const args = ["task", "next", "--claim", "--actor", actor, "--json"];
    if (options.ttl !== undefined) args.push("--ttl", String(options.ttl));
    if (options.budget !== undefined) args.push("--budget", String(options.budget));
    return this.runJson<NextClaimDocument>(args, undefined, options);
  }

  /** Builds the authorized context capsule of one task. */
  contextCapsule(
    taskId: string,
    budget?: number,
    options?: BoardsCallOptions,
  ): ContextCapsuleDocument {
    const args = ["context", taskId, "--json"];
    if (budget !== undefined) args.push("--budget", String(budget));
    return this.runJson<ContextCapsuleDocument>(args, undefined, options);
  }

  /** Asynchronous twin of {@link contextCapsule} (HDB-348). */
  contextCapsuleAsync(
    taskId: string,
    budget?: number,
    options?: BoardsCallOptions,
  ): Promise<ContextCapsuleDocument> {
    const args = ["context", taskId, "--json"];
    if (budget !== undefined) args.push("--budget", String(budget));
    return this.runJsonAsync<ContextCapsuleDocument>(args, undefined, options);
  }

  /**
   * Lists tasks, optionally through the CLI window
   * `--max-count`/`--skip` (HDB-348). Without pagination options
   * the invocation is exactly `task list --json`, as before. The
   * returned document is the CLI document unchanged: `total` and
   * `nextSkip` are present only when the window cuts the result
   * (`nextSkip` is `null` when no further page follows) and
   * absent otherwise. Invalid pagination fails with
   * `INVALID_INPUT` before the CLI is invoked; `--limit` is
   * never emitted, because it truncates before the window and
   * collapses `total` instead of paginating.
   */
  listTasks(
    input: TaskListQuery = {},
    options: TaskListPageOptions = {},
  ): TaskListDocument {
    throwIfAborted(options.signal);
    assertValidTaskListPagination(options.maxCount, options.skip);
    const args = buildTaskListCliArgs(
      input as Record<string, unknown>,
      options.maxCount,
      options.skip,
    );
    return this.runJson<TaskListDocument>(args, undefined, options);
  }

  /** Asynchronous twin of {@link listTasks} (HDB-348): bounded,
   * cancellable while the CLI read is in flight. */
  async listTasksAsync(
    input: TaskListQuery = {},
    options: TaskListPageOptions = {},
  ): Promise<TaskListDocument> {
    throwIfAborted(options.signal);
    assertValidTaskListPagination(options.maxCount, options.skip);
    const args = buildTaskListCliArgs(
      input as Record<string, unknown>,
      options.maxCount,
      options.skip,
    );
    return this.runJsonAsync<TaskListDocument>(args, undefined, options);
  }


  /**
   * Reads one board-cards page through the shared query core
   * (HDB-362): `task board-cards --json`. Same ID sequence and
   * `nextCursor` as `GET /api/board/cards` for the same query and
   * snapshot. Invalid page sizes fail with `INVALID_INPUT`
   * before the CLI is invoked.
   */
  boardCards(
    query: BoardCardsQuery = {},
    options: CardPageOptions = {},
  ): CardPageDocument {
    throwIfAborted(options.signal);
    const args = buildBoardCardsCliArgs(query, options.limit, options.after);
    return this.runJson<CardPageDocument>(args, undefined, options);
  }

  /** Asynchronous twin of {@link boardCards} (HDB-362). */
  async boardCardsAsync(
    query: BoardCardsQuery = {},
    options: CardPageOptions = {},
  ): Promise<CardPageDocument> {
    throwIfAborted(options.signal);
    const args = buildBoardCardsCliArgs(query, options.limit, options.after);
    return this.runJsonAsync<CardPageDocument>(args, undefined, options);
  }

  /**
   * Reads one history-tasks page through the shared query core
   * (HDB-362): `task history-tasks --json`. Same sequence and
   * cursor as `GET /api/history/tasks` for the same query and
   * snapshot.
   */
  historyTasks(
    query: HistoryTasksQuery = {},
    options: CardPageOptions = {},
  ): CardPageDocument {
    throwIfAborted(options.signal);
    const args = buildHistoryTasksCliArgs(query, options.limit, options.after);
    return this.runJson<CardPageDocument>(args, undefined, options);
  }

  /** Asynchronous twin of {@link historyTasks} (HDB-362). */
  async historyTasksAsync(
    query: HistoryTasksQuery = {},
    options: CardPageOptions = {},
  ): Promise<CardPageDocument> {
    throwIfAborted(options.signal);
    const args = buildHistoryTasksCliArgs(query, options.limit, options.after);
    return this.runJsonAsync<CardPageDocument>(args, undefined, options);
  }

  /**
   * Iterates board-cards pages explicitly, one fetch per page
   * pulled by the consumer (HDB-362). The generator retains only
   * the current page: the corpus is never materialized in memory,
   * and no fetch happens before the first `next()`. When a page
   * answers `reanchored: true` mid-walk the traversal restarts
   * from the first page (the core contract obligation), so the
   * consumer observes one consistent snapshot walk; restarts are
   * capped and surface as `STALE_CURSOR` instead of looping.
   */
  async *iterateBoardCards(
    query: BoardCardsQuery = {},
    options: CardPageIterationOptions = {},
  ): AsyncGenerator<CardPageDocument> {
    yield* this.iterateCardPages(
      (after) => this.boardCardsAsync(query, { ...options, limit: options.pageSize, after }),
      options,
    );
  }

  /** History twin of {@link iterateBoardCards} (HDB-362). */
  async *iterateHistoryTasks(
    query: HistoryTasksQuery = {},
    options: CardPageIterationOptions = {},
  ): AsyncGenerator<CardPageDocument> {
    yield* this.iterateCardPages(
      (after) =>
        this.historyTasksAsync(query, { ...options, limit: options.pageSize, after }),
      options,
    );
  }

  /**
   * Yields board card IDs page by page (HDB-362): at most one
   * page is retained at a time, however large the corpus is.
   */
  async *iterateBoardCardIds(
    query: BoardCardsQuery = {},
    options: CardPageIterationOptions = {},
  ): AsyncGenerator<string> {
    for await (const page of this.iterateBoardCards(query, options)) {
      for (const item of page.items) yield item.taskRef.id;
    }
  }

  /** History twin of {@link iterateBoardCardIds} (HDB-362). */
  async *iterateHistoryTaskIds(
    query: HistoryTasksQuery = {},
    options: CardPageIterationOptions = {},
  ): AsyncGenerator<string> {
    for await (const page of this.iterateHistoryTasks(query, options)) {
      for (const item of page.items) yield item.taskRef.id;
    }
  }

  /** Shared page-walk driver of the parity iterators (HDB-362). */
  private async *iterateCardPages(
    fetch: (after: string | undefined) => Promise<CardPageDocument>,
    options: CardPageIterationOptions,
  ): AsyncGenerator<CardPageDocument> {
    assertValidCardPageLimit(options.pageSize);
    let after: string | undefined;
    let yielded = 0;
    let restarts = 0;
    for (;;) {
      throwIfAborted(options.signal);
      const page = await fetch(after);
      if (page.reanchored === true && yielded > 0) {
        restarts += 1;
        if (restarts > 8) {
          throw new BoardsError(
            "STALE_CURSOR",
            "snapshot kept changing during pagination; restart the iteration",
          );
        }
        // Contract obligation: restart the traversal in the current
        // snapshot instead of walking across the seam. Pages already
        // yielded belong to the previous snapshot; the consumer
        // sees the walk restart from its first page.
        after = undefined;
        yielded = 0;
        continue;
      }
      yield page;
      yielded += page.items.length;
      if (page.nextCursor === null || page.nextCursor === undefined || page.nextCursor === "") {
        return;
      }
      after = page.nextCursor;
    }
  }

  /** Mints a preview token bound to the current revisions; the
   * preview itself writes no task and reserves no claim. */
  changePreview(
    actor: string,
    items: PreviewItemRequestInput[],
    options?: BoardsCallOptions,
  ): ChangePreviewDocument {
    this.requireUniqueDestination(undefined, options);
    const dir = mkdtempSync(join(tmpdir(), "hodei-boards-sdk-"));
    try {
      const inputPath = join(dir, "preview-input.json");
      writeFileSync(inputPath, JSON.stringify({ items }));
      return this.runJson<ChangePreviewDocument>(
        [
          "task", "change", "preview", "--actor", actor,
          "--input", inputPath, "--json",
        ],
        undefined,
        options,
      );
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }

  /** Re-reads a preview against current state. */
  changeView(
    actor: string,
    token: string,
    options?: BoardsCallOptions,
  ): ChangePreviewDocument {
    return this.runJson<ChangePreviewDocument>(
      ["task", "change", "view", "--actor", actor, "--token", token, "--json"],
      undefined,
      options,
    );
  }

  /** Asynchronous twin of {@link changeView} (HDB-348). */
  changeViewAsync(
    actor: string,
    token: string,
    options?: BoardsCallOptions,
  ): Promise<ChangePreviewDocument> {
    return this.runJsonAsync<ChangePreviewDocument>(
      ["task", "change", "view", "--actor", actor, "--token", token, "--json"],
      undefined,
      options,
    );
  }

  /**
   * Confirms a preview. The token binds actor, scope, expected
   * revisions and claims; a task that moved since the preview is
   * reported per item (`TASK_CHANGED`) with its candidate
   * preserved, never overwritten.
   */
  changeApply(
    actor: string,
    token: string,
    batchId?: string,
    options?: BoardsCallOptions,
  ): ChangeApplyDocument {
    this.requireUniqueDestination(undefined, options);
    const args = ["task", "change", "apply", "--actor", actor, "--token", token, "--json"];
    if (batchId !== undefined) args.push("--batch", batchId);
    return this.runJson<ChangeApplyDocument>(args, undefined, options);
  }

  /** Runs one sync of a previewed change under its mode policy. */
  syncRun(input: SyncRunInput, options?: BoardsCallOptions): Record<string, unknown> {
    this.requireUniqueDestination(undefined, options);
    const args = ["sync", "--actor", input.actor, "--token", input.token, "--json"];
    if (input.mode !== undefined) args.push("--mode", input.mode);
    if (input.allow !== undefined) {
      for (const taskId of input.allow) args.push("--allow", taskId);
    }
    if (input.authorizeAcceptCriteria === true) args.push("--authorize-accept-criteria");
    if (input.authorizeDelete === true) args.push("--authorize-delete");
    if (input.authorizeChangeCriteria === true) args.push("--authorize-change-criteria");
    if (input.dryRun === true) args.push("--dry-run");
    if (input.all === true) args.push("--all");
    if (input.yes === true) args.push("--yes");
    if (input.now !== undefined) args.push("--now", String(input.now));
    if (input.source !== undefined) {
      for (const root of input.source) args.push("--source", root);
    }
    if (input.tokenFor !== undefined) {
      for (const pair of input.tokenFor) args.push("--token-for", pair);
    }
    if (input.workspaceFile !== undefined) args.push("--workspace-file", input.workspaceFile);
    return this.runJson<Record<string, unknown>>(args, undefined, options);
  }

  /**
   * Executes one contract-validated declarative operation with
   * explicit separation between `pending_confirmation`, `succeeded`
   * and `rejected`. Performs no automatic mutations when building
   * examples, no blind retries, never reports success under a read
   * profile for writing ops or with discordant HTTP status, and
   * redacts sensitive values from diagnostic messages.
   */
  executeDeclarative(
    request: DeclarativeOperationRequest,
  ): DeclarativeOperationResult {
    const requestedVersion = request.version ?? CATALOG_SCHEMA_VERSION;
    if (request.signal?.aborted === true) {
      const validation = validateDeclarativeOperation(request.op, request.payload);
      return {
        status: "rejected",
        op: request.op,
        operationKind: validation.operationKind,
        requiresConfirmation: validation.requiresConfirmation,
        executed: false,
        mutated: false,
        code: BOARDS_CANCELLED_CODE,
        message: "operation cancelled by the caller before it started",
        missingFields: [],
        httpStatus: request.httpStatus,
        contract: validation.contract,
      };
    }
    const validation = validateDeclarativeOperation(request.op, request.payload);
    const contract = validation.contract;

    if (requestedVersion !== CATALOG_SCHEMA_VERSION) {
      return {
        status: "rejected",
        op: request.op,
        operationKind: validation.operationKind,
        requiresConfirmation: validation.requiresConfirmation,
        executed: false,
        mutated: false,
        code: "INCOMPATIBLE_VERSION",
        message: `incompatible catalog version ${requestedVersion}; supported version is ${CATALOG_SCHEMA_VERSION}`,
        missingFields: validation.missingFields,
        httpStatus: request.httpStatus,
        contract,
      };
    }

    if (contract === null) {
      return {
        status: "rejected",
        op: request.op,
        operationKind: null,
        requiresConfirmation: false,
        executed: false,
        mutated: false,
        code: "CAPABILITY_UNAVAILABLE",
        message: redactSensitiveText(`unknown capability contract: ${request.op}`),
        missingFields: [],
        httpStatus: request.httpStatus,
        contract: null,
      };
    }

    if (!validation.valid) {
      const detail =
        validation.missingFields.length > 0
          ? `missing required fields: ${validation.missingFields.join(", ")}`
          : validation.issues.map((issue) => `${issue.field}: ${issue.message}`).join("; ");
      return {
        status: "rejected",
        op: request.op,
        operationKind: validation.operationKind,
        requiresConfirmation: validation.requiresConfirmation,
        executed: false,
        mutated: false,
        code: "INVALID_INPUT",
        message: redactSensitiveText(detail),
        missingFields: validation.missingFields,
        httpStatus: request.httpStatus,
        contract,
      };
    }

    if (request.profile === "read" && validation.requiresConfirmation) {
      return {
        status: "rejected",
        op: request.op,
        operationKind: validation.operationKind,
        requiresConfirmation: true,
        executed: false,
        mutated: false,
        code: "READ_ONLY_PROFILE",
        message: `operation ${request.op} has effect ${contract.effects} and is rejected under read profile`,
        missingFields: [],
        httpStatus: request.httpStatus,
        contract,
      };
    }

    if (validation.requiresConfirmation && request.confirmed !== true) {
      return {
        status: "pending_confirmation",
        op: request.op,
        operationKind: validation.operationKind,
        requiresConfirmation: true,
        executed: false,
        mutated: false,
        code: "CONFIRMATION_REQUIRED",
        message: `confirmation required before executing ${validation.operationKind} operation ${request.op} (effect: ${contract.effects})`,
        missingFields: [],
        httpStatus: request.httpStatus,
        contract,
      };
    }

    if (request.httpStatus !== undefined && !isHttpSuccess(request.httpStatus)) {
      return {
        status: "rejected",
        op: request.op,
        operationKind: validation.operationKind,
        requiresConfirmation: validation.requiresConfirmation,
        executed: false,
        mutated: false,
        code: "HTTP_STATUS_DISCORDANT",
        message: `discordant HTTP status ${request.httpStatus}: operation was not marked as succeeded`,
        missingFields: [],
        httpStatus: request.httpStatus,
        contract,
      };
    }

    const payload = (request.payload ?? {}) as Record<string, unknown>;
    const actor =
      typeof payload.actor === "string" ? payload.actor : request.actor;

    try {
      let data: unknown;
      let exitStatus = 0;
      let executed = true;

      if (request.op === "change.preview") {
        data = this.changePreview(
          String(actor),
          payload.items as PreviewItemRequestInput[],
          { signal: request.signal },
        );
      } else if (request.op === "change.view") {
        data = this.changeView(String(actor), String(payload.token), {
          signal: request.signal,
        });
      } else if (request.op === "change.apply") {
        data = this.changeApply(
          String(actor),
          String(payload.token),
          typeof payload.batchId === "string" ? payload.batchId : undefined,
          { signal: request.signal },
        );
      } else if (request.op === "capabilities.discover") {
        data = this.discover(
          {
            actor,
            permission: request.profile,
            surface: request.surface,
            version: requestedVersion,
          },
          { signal: request.signal },
        );
      } else if (request.op === "capabilities.describe") {
        data = this.describeCapability(
          String(payload.id),
          {
            id: String(payload.id),
            actor,
            permission: request.profile,
            surface: request.surface,
            version: requestedVersion,
          },
          { signal: request.signal },
        );
      } else if (request.op === "context.explain") {
        data = this.explainDestination(
          typeof payload.cwd === "string" ? payload.cwd : this.projectRoot,
          { signal: request.signal },
        );
      } else if (request.op === "context.capsule") {
        data = this.contextCapsule(
          String(payload.id),
          typeof payload.budget === "number" ? payload.budget : undefined,
          { signal: request.signal },
        );
      } else if (request.op === "task.next") {
        data =
          payload.claim === true && request.confirmed === true
            ? this.nextClaim(String(actor ?? "agent-1"), {
                signal: request.signal,
              })
            : this.nextPreview({ signal: request.signal });
      } else if (request.op === "sync.run") {
        data = this.syncRun(payload as SyncRunInput, {
          signal: request.signal,
        });
      } else {
        const cliArgs = buildDeclarativeCliArgs(request.op, payload);
        if (cliArgs === null) {
          executed = false;
          return {
            status: "rejected",
            op: request.op,
            operationKind: validation.operationKind,
            requiresConfirmation: validation.requiresConfirmation,
            executed,
            mutated: false,
            code: "CAPABILITY_UNAVAILABLE",
            message: `no authorized SDK adapter bound for ${request.op}`,
            missingFields: [],
            httpStatus: request.httpStatus,
            contract,
          };
        }
        if (validation.mutatesState) {
          this.requireUniqueDestination(undefined, {
            signal: request.signal,
          });
        }
        const raw = this.transport.run(cliArgs, this.projectRoot, {
          signal: request.signal,
        });
        exitStatus = raw.status;
        const parsed = parseJson(raw.stdout.trim());
        const responseHttpStatus = extractResponseHttpStatus(parsed);
        const effectiveHttpStatus = responseHttpStatus ?? request.httpStatus;

        if (raw.status !== 0) {
          const code = extractCode(raw.stdout, raw.stderr, parsed);
          const rawMessage =
            raw.stderr.trim() || raw.stdout.trim() || "command failed";
          return {
            status: "rejected",
            op: request.op,
            operationKind: validation.operationKind,
            requiresConfirmation: validation.requiresConfirmation,
            executed: true,
            mutated: false,
            code,
            message: redactSensitiveText(rawMessage),
            missingFields: [],
            httpStatus: effectiveHttpStatus,
            exitStatus: raw.status,
            contract,
          };
        }

        if (!isJsonObject(parsed)) {
          return {
            status: "rejected",
            op: request.op,
            operationKind: validation.operationKind,
            requiresConfirmation: validation.requiresConfirmation,
            executed: true,
            mutated: false,
            code: "INVALID_RESPONSE",
            message: redactSensitiveText(
              `expected a JSON document, got: ${raw.stdout.slice(0, 200)}`,
            ),
            missingFields: [],
            httpStatus: effectiveHttpStatus,
            exitStatus: raw.status,
            contract,
          };
        }

        if (
          responseHttpStatus !== undefined &&
          !isHttpSuccess(responseHttpStatus)
        ) {
          return {
            status: "rejected",
            op: request.op,
            operationKind: validation.operationKind,
            requiresConfirmation: validation.requiresConfirmation,
            executed: true,
            mutated: false,
            code: "HTTP_STATUS_DISCORDANT",
            message: redactSensitiveText(
              `discordant HTTP status ${responseHttpStatus} with exit status ${raw.status}: ${String(parsed.message ?? "operation refused")}`,
            ),
            missingFields: [],
            httpStatus: responseHttpStatus,
            exitStatus: raw.status,
            contract,
          };
        }

        data = parsed;
      }

      const responseHttpStatus = extractResponseHttpStatus(data);
      const effectiveHttpStatus = responseHttpStatus ?? request.httpStatus;
      if (
        responseHttpStatus !== undefined &&
        !isHttpSuccess(responseHttpStatus)
      ) {
        return {
          status: "rejected",
          op: request.op,
          operationKind: validation.operationKind,
          requiresConfirmation: validation.requiresConfirmation,
          executed,
          mutated: false,
          code: "HTTP_STATUS_DISCORDANT",
          message: redactSensitiveText(
            `discordant HTTP status ${responseHttpStatus} with exit status ${exitStatus}`,
          ),
          missingFields: [],
          httpStatus: responseHttpStatus,
          exitStatus,
          contract,
        };
      }

      return {
        status: "succeeded",
        op: request.op,
        operationKind: validation.operationKind,
        requiresConfirmation: validation.requiresConfirmation,
        executed,
        mutated: validation.mutatesState,
        code: "OK",
        message: validation.mutatesState
          ? `operation ${request.op} succeeded`
          : `read-only operation ${request.op} succeeded without mutation`,
        missingFields: [],
        httpStatus: effectiveHttpStatus,
        exitStatus,
        contract,
        data,
      };
    } catch (error) {
      if (error instanceof BoardsError) {
        return {
          status: "rejected",
          op: request.op,
          operationKind: validation.operationKind,
          requiresConfirmation: validation.requiresConfirmation,
          executed: true,
          mutated: false,
          code: error.code,
          message: redactSensitiveText(error.message),
          missingFields: [],
          httpStatus: request.httpStatus,
          contract,
        };
      }
      const message = error instanceof Error ? error.message : String(error);
      return {
        status: "rejected",
        op: request.op,
        operationKind: validation.operationKind,
        requiresConfirmation: validation.requiresConfirmation,
        executed: true,
        mutated: false,
        code: "CLI_ERROR",
        message: redactSensitiveText(message),
        missingFields: [],
        httpStatus: request.httpStatus,
        contract,
      };
    }
  }
}

export type { ChangeEditInput };
