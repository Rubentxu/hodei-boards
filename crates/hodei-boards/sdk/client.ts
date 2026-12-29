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
}

export type { ChangeEditInput };
