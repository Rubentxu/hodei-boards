// Hand-written thin runtime for the generated Boards contracts
// (HDB-90 / DIST-API2). Types and constants come from
// ./generated/boards.ts; this file only marshals calls to the
// existing CLI handlers and translates their JSON documents and
// failures into typed BoardsError values. It implements no
// permission, merge or selection rule: discovery, eligibility,
// claims, context capsules, change previews and sync modes are
// all decided by the server binary.

import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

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

/** Typed SDK failure: stable machine `code`, human message and,
 * for an ambiguous destination, every refused candidate root. */
export class BoardsError extends Error {
  readonly code: string;
  readonly candidates: ReadonlyArray<string>;

  constructor(
    code: string,
    message: string,
    candidates: ReadonlyArray<string> = [],
  ) {
    super(message);
    this.name = "BoardsError";
    this.code = code;
    this.candidates = candidates;
  }
}

export interface RunResult {
  status: number;
  stdout: string;
  stderr: string;
}

/** Executes one CLI invocation and reports its raw outcome. */
export interface BoardsTransport {
  run(args: string[], cwd: string): RunResult;
}

/** Transport over the `hodei-boards` binary via child processes. */
export class CliTransport implements BoardsTransport {
  readonly binary: string;

  constructor(binary: string) {
    this.binary = binary;
  }

  run(args: string[], cwd: string): RunResult {
    const result = spawnSync(this.binary, args, { cwd, encoding: "utf8" });
    if (result.error !== undefined) {
      const spawnCode = result.error.code ?? "";
      const hint =
        "install the hodei-boards CLI or set HODEI_BOARDS_BIN to its path";
      const detail = redactSensitiveText(result.error.message);
      if (spawnCode === "ENOENT") {
        throw new BoardsError(
          "CLI_NOT_FOUND",
          `hodei-boards CLI not found: ${this.binary} (ENOENT: ${detail}); ${hint}`,
        );
      }
      throw new BoardsError(
        "CLI_ERROR",
        `failed to run hodei-boards CLI ${this.binary} (${spawnCode || "spawn error"}: ${detail}); ${hint}`,
      );
    }
    return {
      status: result.status ?? 1,
      stdout: result.stdout ?? "",
      stderr: result.stderr ?? "",
    };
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
    case "task.list": {
      const args = ["task", "list"];
      pushStringFlag(args, "--status", payload.status);
      pushStringFlag(args, "--priority", payload.priority);
      pushStringFlag(args, "--type", payload.type);
      pushStringFlag(args, "--milestone", payload.milestone);
      pushStringFlag(args, "--assignee", payload.assignee);
      pushStringFlag(args, "--search", payload.search);
      args.push("--json");
      return args;
    }
    default:
      return null;
  }
}

export class BoardsClient {
  readonly transport: BoardsTransport;
  readonly projectRoot: string;

  constructor(transport: BoardsTransport, projectRoot: string) {
    this.transport = transport;
    this.projectRoot = projectRoot;
  }

  private runJson<T extends object>(args: string[], cwd?: string): T {
    const result = this.transport.run(args, cwd ?? this.projectRoot);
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
    return parsed as T;
  }

  /**
   * Resolves the destination of `startDir` without writing. An
   * ambiguous start (several enclosing projects, none selected)
   * throws `AMBIGUOUS_DESTINATION` with every candidate root,
   * before any project is opened for writing.
   */
  explainDestination(startDir: string): DestinationExplanation {
    const result = this.transport.run(
      ["context", "explain", "--json", "--cwd", startDir],
      this.projectRoot,
    );
    const parsed = parseJson(result.stdout.trim());
    if (!isJsonObject(parsed)) {
      const code =
        result.status === 0
          ? "INVALID_RESPONSE"
          : extractCode(result.stdout, result.stderr, parsed);
      throw new BoardsError(
        code,
        result.stderr.trim() ||
          `expected a JSON document, got: ${result.stdout.slice(0, 200)}`,
      );
    }
    const document = parsed as DestinationExplanation;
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
  requireUniqueDestination(startDir?: string): DestinationExplanation {
    return this.explainDestination(startDir ?? this.projectRoot);
  }

  /**
   * Discovers the catalog for one actor and version. A requested
   * version other than the served one throws
   * `INCOMPATIBLE_VERSION`; there is no silent downgrade.
   */
  discover(input: CapabilitiesDiscoverInput = {}): DiscoveryDocument {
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
    const document = this.runJson<DiscoveryDocument>(args);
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
  ): CapabilityDescriptionDocument {
    const args = ["capabilities", "describe", id, "--json"];
    if (input.actor !== undefined) args.push("--actor", input.actor);
    if (input.permission !== undefined) args.push("--permission", input.permission);
    if (input.surface !== undefined) args.push("--surface", input.surface);
    args.push("--version", String(input.version ?? CATALOG_SCHEMA_VERSION));
    const result = this.transport.run(args, this.projectRoot);
    const parsed = parseJson(result.stdout.trim());
    if (!isJsonObject(parsed)) {
      const code =
        result.status === 0
          ? "INVALID_RESPONSE"
          : extractCode(result.stdout, result.stderr, parsed);
      throw new BoardsError(
        code,
        result.stderr.trim() || result.stdout.trim() || "capability describe failed",
      );
    }
    return parsed as CapabilityDescriptionDocument;
  }

  /** Read-only next-work selection; reserves nothing. */
  nextPreview(): NextPreviewDocument {
    const document = this.runJson<Record<string, unknown>>(["task", "next", "--json"]);
    return validateNextPreview(document);
  }

  /** Reserves the next eligible task for `actor` via the server
   * coordinated selection and claim primitives. */
  nextClaim(
    actor: string,
    options: { ttl?: number; budget?: number } = {},
  ): NextClaimDocument {
    this.requireUniqueDestination();
    const args = ["task", "next", "--claim", "--actor", actor, "--json"];
    if (options.ttl !== undefined) args.push("--ttl", String(options.ttl));
    if (options.budget !== undefined) args.push("--budget", String(options.budget));
    return this.runJson<NextClaimDocument>(args);
  }

  /** Builds the authorized context capsule of one task. */
  contextCapsule(taskId: string, budget?: number): ContextCapsuleDocument {
    const args = ["context", taskId, "--json"];
    if (budget !== undefined) args.push("--budget", String(budget));
    return this.runJson<ContextCapsuleDocument>(args);
  }

  /** Mints a preview token bound to the current revisions; the
   * preview itself writes no task and reserves no claim. */
  changePreview(
    actor: string,
    items: PreviewItemRequestInput[],
  ): ChangePreviewDocument {
    this.requireUniqueDestination();
    const dir = mkdtempSync(join(tmpdir(), "hodei-boards-sdk-"));
    try {
      const inputPath = join(dir, "preview-input.json");
      writeFileSync(inputPath, JSON.stringify({ items }));
      return this.runJson<ChangePreviewDocument>([
        "task", "change", "preview", "--actor", actor,
        "--input", inputPath, "--json",
      ]);
    } finally {
      rmSync(dir, { recursive: true, force: true });
    }
  }

  /** Re-reads a preview against current state. */
  changeView(actor: string, token: string): ChangePreviewDocument {
    return this.runJson<ChangePreviewDocument>([
      "task", "change", "view", "--actor", actor, "--token", token, "--json",
    ]);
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
  ): ChangeApplyDocument {
    this.requireUniqueDestination();
    const args = ["task", "change", "apply", "--actor", actor, "--token", token, "--json"];
    if (batchId !== undefined) args.push("--batch", batchId);
    return this.runJson<ChangeApplyDocument>(args);
  }

  /** Runs one sync of a previewed change under its mode policy. */
  syncRun(input: SyncRunInput): Record<string, unknown> {
    this.requireUniqueDestination();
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
    return this.runJson<Record<string, unknown>>(args);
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
        );
      } else if (request.op === "change.view") {
        data = this.changeView(String(actor), String(payload.token));
      } else if (request.op === "change.apply") {
        data = this.changeApply(
          String(actor),
          String(payload.token),
          typeof payload.batchId === "string" ? payload.batchId : undefined,
        );
      } else if (request.op === "capabilities.discover") {
        data = this.discover({
          actor,
          permission: request.profile,
          surface: request.surface,
          version: requestedVersion,
        });
      } else if (request.op === "capabilities.describe") {
        data = this.describeCapability(String(payload.id), {
          id: String(payload.id),
          actor,
          permission: request.profile,
          surface: request.surface,
          version: requestedVersion,
        });
      } else if (request.op === "context.explain") {
        data = this.explainDestination(
          typeof payload.cwd === "string" ? payload.cwd : this.projectRoot,
        );
      } else if (request.op === "context.capsule") {
        data = this.contextCapsule(
          String(payload.id),
          typeof payload.budget === "number" ? payload.budget : undefined,
        );
      } else if (request.op === "task.next") {
        data =
          payload.claim === true && request.confirmed === true
            ? this.nextClaim(String(actor ?? "agent-1"))
            : this.nextPreview();
      } else if (request.op === "sync.run") {
        data = this.syncRun(payload as SyncRunInput);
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
          this.requireUniqueDestination();
        }
        const raw = this.transport.run(cliArgs, this.projectRoot);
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
