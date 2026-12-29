// Versioned recipe composition (HDB-102 / DIST-RCP1).
//
// A recipe groups already-authorized findings into one
// reviewable change proposal for one explicit project. It never
// writes directly: previewing mints a proposal token through the
// shared change-preview path (no task file changes), and
// confirming applies that token through the shared apply path,
// whose per-item receipts are the only writes. Permissions,
// destinations and capability verdicts are decided by the server
// (API1 catalog, API2 destination/version gates); this file only
// sequences the typed calls and refuses early with the same
// stable codes the Rust recipe service returns:
//
// - INCOMPATIBLE_VERSION: catalogVersion was not selected
//   explicitly or is not the served version (no silent downgrade).
// - RECIPE_PROJECT_MISMATCH: projectRoot was not selected
//   explicitly or does not match the client's bound project, so
//   authority granted on one project can never write another.
// - CAPABILITY_UNAVAILABLE: a required capability is absent or
//   denied for this actor/surface; the recipe stops before any
//   preview is minted or applied, with the describe reason.
// - INVALID_INPUT: actor, findings or token were not supplied.

import { BoardsClient, BoardsError } from "./client.js";
import {
  CATALOG_SCHEMA_VERSION,
  ChangeApplyDocument,
  ChangePreviewDocument,
  PreviewItemRequestInput,
  RECIPE_SCHEMA_VERSION,
  RecipeCapabilityVerdict,
  RecipeConfirmDocument,
  RecipePreviewDocument,
  RecipeProposedDependencies,
} from "./generated/boards.js";

export { RECIPE_SCHEMA_VERSION };

/** Explicit inputs of one recipe preview. Nothing here is
 * inferred from the environment or the working directory. */
export interface RecipePreviewCall {
  catalogVersion: number;
  projectRoot: string;
  actor: string;
  items: PreviewItemRequestInput[];
  requiredCapabilities?: string[];
  surface?: "cli" | "mcp" | "webmcp";
  permission?: "read" | "write";
}

/** Explicit inputs of one recipe confirmation. */
export interface RecipeConfirmCall {
  catalogVersion: number;
  projectRoot: string;
  actor: string;
  token: string;
  batchId?: string;
  requiredCapabilities?: string[];
  surface?: "cli" | "mcp" | "webmcp";
  permission?: "read" | "write";
}

const PREVIEW_DEFAULT_CAPABILITIES: readonly string[] = ["change.preview"];
const CONFIRM_DEFAULT_CAPABILITIES: readonly string[] = [
  "change.preview",
  "change.apply",
];

function requireExplicitSelection(
  client: BoardsClient,
  call: RecipePreviewCall | RecipeConfirmCall,
): void {
  if (!call.projectRoot || call.projectRoot !== client.projectRoot) {
    throw new BoardsError(
      "RECIPE_PROJECT_MISMATCH",
      `recipe project ${call.projectRoot || "<missing>"} does not match the explicitly bound project ${client.projectRoot}`,
    );
  }
  if (call.catalogVersion !== CATALOG_SCHEMA_VERSION) {
    throw new BoardsError(
      "INCOMPATIBLE_VERSION",
      `incompatible catalog version ${call.catalogVersion}; supported version is ${CATALOG_SCHEMA_VERSION}`,
    );
  }
  if (!call.actor) {
    throw new BoardsError(
      "INVALID_INPUT",
      "actor is required: recipes never infer the actor",
    );
  }
}

/**
 * Capability gate shared by both recipe steps: every required
 * capability must describe as available for this actor, surface
 * and version. The first absent or denied capability stops the
 * recipe with CAPABILITY_UNAVAILABLE and the describe reason,
 * before any preview is minted or applied.
 */
function requireCapabilities(
  client: BoardsClient,
  call: RecipePreviewCall | RecipeConfirmCall,
  defaults: readonly string[],
): RecipeCapabilityVerdict[] {
  const required =
    call.requiredCapabilities !== undefined && call.requiredCapabilities.length > 0
      ? call.requiredCapabilities
      : [...defaults];
  const verdicts: RecipeCapabilityVerdict[] = [];
  for (const capability of required) {
    const description = client.describeCapability(capability, {
      id: capability,
      actor: call.actor,
      permission: call.permission,
      surface: call.surface,
      version: call.catalogVersion,
    });
    if (description.status !== "available") {
      throw new BoardsError(
        "CAPABILITY_UNAVAILABLE",
        `required capability ${capability} is ${description.status} (${description.reason}); recipe stopped before writing`,
      );
    }
    verdicts.push({
      id: capability,
      status: description.status,
      reason: description.reason,
    });
  }
  return verdicts;
}

function proposedDependencies(
  items: PreviewItemRequestInput[],
): RecipeProposedDependencies[] {
  const proposed: RecipeProposedDependencies[] = [];
  for (const item of items) {
    const edit = item.edit;
    if (
      edit.dependencies === undefined &&
      (edit.addDependencies ?? []).length === 0 &&
      (edit.removeDependencies ?? []).length === 0
    ) {
      continue;
    }
    const entry: RecipeProposedDependencies = {
      taskId: item.taskId,
      add: edit.addDependencies ?? [],
      remove: edit.removeDependencies ?? [],
    };
    if (edit.dependencies !== undefined) {
      entry.set = edit.dependencies;
    }
    proposed.push(entry);
  }
  return proposed;
}

/**
 * Deterministic batch identity when the caller does not present
 * one, mirroring the server derivation from the preview token:
 * repeating the same confirmation addresses the same single
 * stored batch and returns the same receipts.
 */
export function recipeBatchId(token: string, batchId?: string): string {
  if (batchId !== undefined && batchId.trim() !== "") {
    return batchId.trim();
  }
  const suffix = token.replace(/^hdbprev1-/, "").slice(0, 16);
  return `batch-${suffix}`;
}

/**
 * Groups the authorized findings of one explicit project into a
 * reviewable proposal. The preview document shows every changed
 * field and the proposed dependency edits; no task file changes.
 */
export function previewRecipe(
  client: BoardsClient,
  call: RecipePreviewCall,
): RecipePreviewDocument {
  requireExplicitSelection(client, call);
  if (call.items.length === 0) {
    throw new BoardsError(
      "INVALID_INPUT",
      "at least one recipe finding is required",
    );
  }
  const verdicts = requireCapabilities(client, call, PREVIEW_DEFAULT_CAPABILITIES);
  const preview: ChangePreviewDocument = client.changePreview(call.actor, call.items);
  return {
    recipeSchemaVersion: RECIPE_SCHEMA_VERSION,
    catalogVersion: call.catalogVersion,
    projectRoot: call.projectRoot,
    actor: call.actor,
    requiredCapabilities: verdicts,
    preview,
    changes: preview.items,
    proposedDependencies: proposedDependencies(call.items),
  };
}

/**
 * Confirms one recipe proposal through the shared apply path.
 * The token binds actor, project scope, expected revisions and
 * claims on the server, so confirming under another project or
 * actor refuses there and writes nothing here. Confirming the
 * same proposal twice returns the same single batch receipts.
 */
export function confirmRecipe(
  client: BoardsClient,
  call: RecipeConfirmCall,
): RecipeConfirmDocument {
  requireExplicitSelection(client, call);
  if (!call.token) {
    throw new BoardsError(
      "INVALID_INPUT",
      "preview token is required to confirm a recipe",
    );
  }
  const verdicts = requireCapabilities(client, call, CONFIRM_DEFAULT_CAPABILITIES);
  const applied = client.changeApply(call.actor, call.token, call.batchId);
  return {
    recipeSchemaVersion: RECIPE_SCHEMA_VERSION,
    catalogVersion: call.catalogVersion,
    projectRoot: call.projectRoot,
    actor: call.actor,
    requiredCapabilities: verdicts,
    token: call.token,
    batchId: recipeBatchId(call.token, call.batchId),
    apply: applied,
    receipt: applied.receipt,
  };
}

/** Explicit actor identity separating OS process from agent identity (HDB-243). */
export interface ActorIdentity {
  actor: string;
  role: "human" | "agent";
  processId: number;
  agentId?: string;
}

/** Per-surface execution cost entry retained alongside receipts (HDB-243). */
export interface SurfaceCostRecord {
  surface: "cli" | "mcp" | "webmcp" | "sdk";
  operation: string;
  actor: string;
  role: "human" | "agent";
  processId: number;
  agentId?: string;
  durationMs: number;
  command: string[];
}

/** Reopened cross-surface snapshot compared across person and agent turns (HDB-243). */
export interface CrossSurfaceSnapshot {
  id: string;
  revision: string;
  markdownSha256: string;
  criteria: string[];
  evidence: unknown[];
  exportSha256: string;
  receipts: unknown[];
}

/**
 * Ensures actor/agent identity is explicit and not conflated with an OS process ID.
 */
export function assertDistinctActorIdentity(identity: ActorIdentity): void {
  if (!identity.actor || identity.actor.trim() === "") {
    throw new BoardsError(
      "INVALID_INPUT",
      "actor is required to distinguish human and agent actions",
    );
  }
  if (!Number.isInteger(identity.processId) || identity.processId <= 0) {
    throw new BoardsError(
      "INVALID_INPUT",
      `valid positive processId is required, got ${identity.processId}`,
    );
  }
  if (identity.role === "agent" && (!identity.agentId || identity.agentId.trim() === "")) {
    throw new BoardsError(
      "INVALID_INPUT",
      "agentId is required when role is 'agent' so process and agent remain distinct",
    );
  }
  if (
    identity.agentId !== undefined &&
    identity.agentId.trim() === String(identity.processId)
  ) {
    throw new BoardsError(
      "INVALID_INPUT",
      "agentId must identify the agent, not mirror the OS processId",
    );
  }
}

/**
 * Fails loudly when an adapter/transport is disconnected or its binary cannot run.
 */
export function assertAdapterConnected(
  result: { status: number; stdout: string; stderr: string; error?: string },
  adapterLabel = "adapter",
): void {
  const combined = `${result.error ?? ""}\n${result.stderr}\n${result.stdout}`;
  const looksDisconnected =
    result.error !== undefined ||
    result.status === 127 ||
    /\b(ENOENT|ECONNREFUSED|EPIPE|ETIMEDOUT|disconnected)\b/i.test(combined);
  if (looksDisconnected) {
    throw new BoardsError(
      "ADAPTER_DISCONNECTED",
      `${adapterLabel} is disconnected or unreachable (status=${result.status}): ${(result.error || result.stderr || result.stdout).trim() || "no output"}`,
    );
  }
}

/**
 * Fails loudly when a write reports success without mutating revision/Markdown or emitting a receipt.
 */
export function assertWriteHadEffect(
  before: Pick<CrossSurfaceSnapshot, "revision" | "markdownSha256">,
  after: Pick<CrossSurfaceSnapshot, "revision" | "markdownSha256">,
  receipt?: unknown,
): void {
  const revisionChanged = before.revision !== after.revision;
  const markdownChanged = before.markdownSha256 !== after.markdownSha256;
  if (!revisionChanged && !markdownChanged) {
    throw new BoardsError(
      "WRITE_NO_EFFECT",
      `write produced no observable change (revision=${after.revision}, markdownSha256=${after.markdownSha256})`,
    );
  }
  if (receipt !== undefined && (receipt === null || (typeof receipt === "object" && Object.keys(receipt).length === 0))) {
    throw new BoardsError(
      "WRITE_NO_EFFECT",
      "write returned an empty receipt",
    );
  }
}

/**
 * Compares two reopened snapshots across identity, revision, Markdown hash,
 * acceptance criteria, evidence, export hash, and receipts.
 */
export function compareCrossSurfaceSnapshots(
  expected: CrossSurfaceSnapshot,
  actual: CrossSurfaceSnapshot,
): string[] {
  const mismatches: string[] = [];
  if (expected.id !== actual.id) {
    mismatches.push(`id: expected=${expected.id} actual=${actual.id}`);
  }
  if (expected.revision !== actual.revision) {
    mismatches.push(`revision: expected=${expected.revision} actual=${actual.revision}`);
  }
  if (expected.markdownSha256 !== actual.markdownSha256) {
    mismatches.push(
      `markdownSha256: expected=${expected.markdownSha256} actual=${actual.markdownSha256}`,
    );
  }
  if (JSON.stringify(expected.criteria) !== JSON.stringify(actual.criteria)) {
    mismatches.push(
      `criteria: expected=${JSON.stringify(expected.criteria)} actual=${JSON.stringify(actual.criteria)}`,
    );
  }
  if (JSON.stringify(expected.evidence) !== JSON.stringify(actual.evidence)) {
    mismatches.push(
      `evidence: expected=${JSON.stringify(expected.evidence)} actual=${JSON.stringify(actual.evidence)}`,
    );
  }
  if (expected.exportSha256 !== actual.exportSha256) {
    mismatches.push(
      `exportSha256: expected=${expected.exportSha256} actual=${actual.exportSha256}`,
    );
  }
  if (JSON.stringify(expected.receipts) !== JSON.stringify(actual.receipts)) {
    mismatches.push(
      `receipts: expected=${JSON.stringify(expected.receipts)} actual=${JSON.stringify(actual.receipts)}`,
    );
  }
  return mismatches;
}

/** Throws CROSS_SURFACE_MISMATCH if any reopened snapshot field diverges. */
export function assertCrossSurfaceParity(
  expected: CrossSurfaceSnapshot,
  actual: CrossSurfaceSnapshot,
): void {
  const mismatches = compareCrossSurfaceSnapshots(expected, actual);
  if (mismatches.length > 0) {
    throw new BoardsError(
      "CROSS_SURFACE_MISMATCH",
      `cross-surface parity mismatch: ${mismatches.join("; ")}`,
    );
  }
}

// ---------------------------------------------------------------------------
// Batch recipe simulation, selective confirmation & reconciliation (HDB-260)
// ---------------------------------------------------------------------------

/** Structural AbortSignal compatible with Node/Web AbortController without DOM lib. */
export interface RecipeAbortSignal {
  readonly aborted: boolean;
  readonly reason?: unknown;
}

/** Explicit execution budget enforced per batch recipe. */
export interface RecipeLimits {
  maxOperations: number;
  maxDurationMs: number;
  maxOutputBytes: number;
}

/** Default explicit budget when caller does not specify custom limits. */
export const DEFAULT_RECIPE_LIMITS: Readonly<RecipeLimits> = {
  maxOperations: 50,
  maxDurationMs: 30_000,
  maxOutputBytes: 262_144,
};

/** Measured resource consumption of one simulation or apply pass. */
export interface RecipeUsage {
  operations: number;
  durationMs: number;
  outputBytes: number;
}

/** Recipe execution mode: declarative (default, no code execution) or code mode. */
export type RecipeExecutionMode = "declarative" | "code";

/** Contract for an explicit isolated executor required when mode is "code". */
export interface IsolatedRecipeExecutor {
  readonly name: string;
  readonly isolated: true;
  execute(
    source: string,
    context: {
      actor: string;
      catalogVersion: number;
      projectRoots: ReadonlyArray<string>;
      limits: Readonly<RecipeLimits>;
      signal?: RecipeAbortSignal;
    },
  ): { itemsByProject: Record<string, PreviewItemRequestInput[]> };
}

/** One explicit project entry inside a multi-project batch recipe simulation. */
export interface BatchRecipeProjectInput {
  client: BoardsClient;
  projectRoot: string;
  items: PreviewItemRequestInput[];
  requiredCapabilities?: string[];
  surface?: "cli" | "mcp" | "webmcp";
  permission?: "read" | "write";
}

/** Inputs to simulate (propose) a batch recipe across one or more projects with zero writes. */
export interface BatchRecipeSimulateCall {
  catalogVersion: number;
  actor: string;
  projects: BatchRecipeProjectInput[];
  mode?: RecipeExecutionMode;
  code?: string;
  isolatedExecutor?: IsolatedRecipeExecutor;
  limits?: Partial<RecipeLimits>;
  signal?: RecipeAbortSignal;
  now?: () => number;
}

/** One planned item inside a validated batch project proposal. */
export interface BatchPlannedItem {
  itemId: string;
  projectRoot: string;
  taskId: string;
  expectedRevision: string;
  proposedRevision?: string | null;
  changedFields: string[];
  mutated: boolean;
  edit: PreviewItemRequestInput["edit"];
}

/** One validated project proposal inside a multi-project batch plan. */
export interface BatchProjectPlan {
  projectRoot: string;
  actor: string;
  token: string;
  binding: ChangePreviewDocument["binding"];
  requiredCapabilities: RecipeCapabilityVerdict[];
  proposedDependencies: RecipeProposedDependencies[];
  items: BatchPlannedItem[];
  preview: ChangePreviewDocument;
}

/** Zero-write batch recipe proposal bound to actor, catalog version and per-project tokens. */
export interface BatchRecipePlan {
  recipeSchemaVersion: number;
  catalogVersion: number;
  actor: string;
  mode: RecipeExecutionMode;
  batchPlanId: string;
  planRevision: string;
  limits: RecipeLimits;
  usage: RecipeUsage;
  writesPerformed: 0;
  totalItems: number;
  totalMutated: number;
  projects: BatchProjectPlan[];
}

/** Explicit selector identifying one approved change inside a validated plan. */
export interface BatchItemSelection {
  projectRoot: string;
  taskId: string;
}

/** Client binding used when applying a validated batch plan. */
export interface BatchProjectClientBinding {
  projectRoot: string;
  client: BoardsClient;
  token?: string;
  batchId?: string;
  requiredCapabilities?: string[];
  surface?: "cli" | "mcp" | "webmcp";
  permission?: "read" | "write";
}

/** Inputs to selectively apply a validated batch recipe plan. */
export interface BatchRecipeApplyCall {
  catalogVersion: number;
  actor: string;
  plan: BatchRecipePlan;
  projects: BatchProjectClientBinding[];
  /** Approved items to apply. When omitted, all planned items are selected. */
  selected?: BatchItemSelection[];
  /** Expected plan revision fingerprint to guard against stale/tampered plans. */
  expectedPlanRevision?: string;
  limits?: Partial<RecipeLimits>;
  signal?: RecipeAbortSignal;
  now?: () => number;
}

/** Per-project outcome of applying a validated batch plan. */
export interface BatchProjectConfirmResult {
  projectRoot: string;
  applied: boolean;
  token: string;
  batchId: string | null;
  selectedTaskIds: string[];
  skippedTaskIds: string[];
  apply: ChangeApplyDocument | null;
  receipt: ChangeApplyDocument["receipt"] | null;
  conflicts: ChangeApplyDocument["conflicts"];
}

/** Result of selectively confirming a validated batch recipe plan. */
export interface BatchRecipeConfirmDocument {
  recipeSchemaVersion: number;
  catalogVersion: number;
  actor: string;
  batchPlanId: string;
  planRevision: string;
  selectedItemIds: string[];
  skippedItemIds: string[];
  usage: RecipeUsage;
  projects: BatchProjectConfirmResult[];
}

/** Per-project reconciliation breakdown comparing receipts against the selected plan. */
export interface BatchProjectReconciliation {
  projectRoot: string;
  selected: number;
  skipped: number;
  confirmed: number;
  rejected: number;
  failed: number;
  indeterminate: number;
  outOfPlan: string[];
  missing: string[];
}

/** Reconciliation report verifying receipts match only the selected changes of the plan. */
export interface BatchRecipeReconciliation {
  ok: boolean;
  batchPlanId: string;
  planRevision: string;
  totals: {
    planned: number;
    selected: number;
    skipped: number;
    confirmed: number;
    rejected: number;
    failed: number;
    indeterminate: number;
    outOfPlan: number;
    missing: number;
  };
  mismatches: string[];
  projects: BatchProjectReconciliation[];
}

function utf8ByteLength(text: string): number {
  let bytes = 0;
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i);
    if (code < 0x80) {
      bytes += 1;
    } else if (code < 0x800) {
      bytes += 2;
    } else if (code >= 0xd800 && code <= 0xdbff) {
      bytes += 4;
      i += 1;
    } else {
      bytes += 3;
    }
  }
  return bytes;
}

function stableDigest(input: string): string {
  // Dual 32-bit FNV-1a digest for deterministic plan fingerprints without node:crypto.
  let h1 = 0x811c9dc5;
  let h2 = 0x9e3779b9;
  for (let i = 0; i < input.length; i++) {
    const c = input.charCodeAt(i);
    h1 ^= c;
    h1 = Math.imul(h1, 0x01000193);
    h2 ^= c + (i & 0xff);
    h2 = Math.imul(h2, 0x85ebca6b);
  }
  const part1 = (h1 >>> 0).toString(16).padStart(8, "0");
  const part2 = (h2 >>> 0).toString(16).padStart(8, "0");
  return `${part1}${part2}`;
}

function resolveLimits(overrides?: Partial<RecipeLimits>): RecipeLimits {
  const limits: RecipeLimits = {
    maxOperations: overrides?.maxOperations ?? DEFAULT_RECIPE_LIMITS.maxOperations,
    maxDurationMs: overrides?.maxDurationMs ?? DEFAULT_RECIPE_LIMITS.maxDurationMs,
    maxOutputBytes: overrides?.maxOutputBytes ?? DEFAULT_RECIPE_LIMITS.maxOutputBytes,
  };
  if (
    !Number.isInteger(limits.maxOperations) ||
    limits.maxOperations <= 0
  ) {
    throw new BoardsError(
      "INVALID_INPUT",
      `maxOperations must be a positive integer, got ${limits.maxOperations}`,
    );
  }
  if (
    !Number.isFinite(limits.maxDurationMs) ||
    limits.maxDurationMs <= 0
  ) {
    throw new BoardsError(
      "INVALID_INPUT",
      `maxDurationMs must be a positive number, got ${limits.maxDurationMs}`,
    );
  }
  if (
    !Number.isInteger(limits.maxOutputBytes) ||
    limits.maxOutputBytes <= 0
  ) {
    throw new BoardsError(
      "INVALID_INPUT",
      `maxOutputBytes must be a positive integer, got ${limits.maxOutputBytes}`,
    );
  }
  return limits;
}

function assertNotCancelled(signal: RecipeAbortSignal | undefined, stage: string): void {
  if (signal?.aborted === true) {
    const reason =
      typeof signal.reason === "string" && signal.reason.trim() !== ""
        ? signal.reason.trim()
        : signal.reason instanceof Error
          ? signal.reason.message
          : "cancelled by caller";
    throw new BoardsError(
      "RECIPE_CANCELLED",
      `recipe stopped during ${stage}: ${reason}`,
    );
  }
}

function checkDurationBudget(
  startedAt: number,
  now: () => number,
  limits: RecipeLimits,
  stage: string,
): number {
  const elapsed = Math.max(0, now() - startedAt);
  if (elapsed > limits.maxDurationMs) {
    throw new BoardsError(
      "RECIPE_LIMIT_EXCEEDED",
      `recipe exceeded maxDurationMs (${elapsed}ms > ${limits.maxDurationMs}ms) during ${stage}`,
    );
  }
  return elapsed;
}

function checkOperationBudget(
  operations: number,
  limits: RecipeLimits,
  stage: string,
): void {
  if (operations > limits.maxOperations) {
    throw new BoardsError(
      "RECIPE_LIMIT_EXCEEDED",
      `recipe exceeded maxOperations (${operations} > ${limits.maxOperations}) during ${stage}`,
    );
  }
}

function checkOutputBudget(
  output: unknown,
  limits: RecipeLimits,
  stage: string,
): number {
  const bytes = utf8ByteLength(JSON.stringify(output));
  if (bytes > limits.maxOutputBytes) {
    throw new BoardsError(
      "RECIPE_LIMIT_EXCEEDED",
      `recipe exceeded maxOutputBytes (${bytes} > ${limits.maxOutputBytes}) during ${stage}`,
    );
  }
  return bytes;
}

/** Ensures code mode fails explicitly when no isolated executor is present. */
export function assertIsolatedExecutor(
  mode: RecipeExecutionMode,
  executor?: IsolatedRecipeExecutor,
): void {
  if (mode === "code" && (!executor || executor.isolated !== true)) {
    throw new BoardsError(
      "ISOLATED_EXECUTOR_UNAVAILABLE",
      "code mode requires an explicit isolated executor; unsafe host fallback is disabled",
    );
  }
}

/** Computes a deterministic revision fingerprint binding actor, projects, tokens and revisions. */
export function computeBatchPlanRevision(
  catalogVersion: number,
  actor: string,
  projects: ReadonlyArray<Pick<BatchProjectPlan, "projectRoot" | "token" | "items">>,
): string {
  const canonical = {
    catalogVersion,
    actor,
    projects: projects.map((project) => ({
      projectRoot: project.projectRoot,
      token: project.token,
      items: project.items.map((item) => ({
        itemId: item.itemId,
        taskId: item.taskId,
        expectedRevision: item.expectedRevision,
        changedFields: item.changedFields,
      })),
    })),
  };
  return `hdbplan1-${stableDigest(JSON.stringify(canonical))}`;
}

function batchItemId(projectRoot: string, taskId: string): string {
  return `${projectRoot}::${taskId}`;
}

function assertBindingMatches(
  binding: ChangePreviewDocument["binding"] | undefined,
  actor: string,
  projectRoot: string,
  token: string,
): void {
  if (!binding) {
    return;
  }
  if (binding.actor && binding.actor !== actor) {
    throw new BoardsError(
      "FOREIGN_PREVIEW",
      `preview token ${token} belongs to actor ${binding.actor}, not ${actor}`,
    );
  }
  if (
    binding.scope &&
    binding.scope !== projectRoot &&
    !binding.scope.endsWith(projectRoot) &&
    binding.scope !== "project"
  ) {
    throw new BoardsError(
      "FOREIGN_PREVIEW",
      `preview token ${token} scope ${binding.scope} does not match project ${projectRoot}`,
    );
  }
}

/**
 * Simulates (proposes) a batch recipe across one or more explicit projects with
 * zero writes. Enforces explicit limits, cancellation and isolated-executor
 * requirements for code mode.
 */
export function simulateBatchRecipe(
  call: BatchRecipeSimulateCall,
): BatchRecipePlan {
  const now = call.now ?? (() => Date.now());
  const startedAt = now();
  const limits = resolveLimits(call.limits);
  const mode: RecipeExecutionMode = call.mode ?? "declarative";

  assertNotCancelled(call.signal, "simulation start");
  assertIsolatedExecutor(mode, call.isolatedExecutor);

  if (call.catalogVersion !== CATALOG_SCHEMA_VERSION) {
    throw new BoardsError(
      "INCOMPATIBLE_VERSION",
      `incompatible catalog version ${call.catalogVersion}; supported version is ${CATALOG_SCHEMA_VERSION}`,
    );
  }
  if (!call.actor || call.actor.trim() === "") {
    throw new BoardsError(
      "INVALID_INPUT",
      "actor is required: batch recipes never infer the actor",
    );
  }
  if (call.projects.length === 0) {
    throw new BoardsError(
      "INVALID_INPUT",
      "at least one project is required in a batch recipe",
    );
  }

  const seenProjects = new Set<string>();
  for (const project of call.projects) {
    if (!project.projectRoot || project.projectRoot !== project.client.projectRoot) {
      throw new BoardsError(
        "RECIPE_PROJECT_MISMATCH",
        `recipe project ${project.projectRoot || "<missing>"} does not match bound project ${project.client.projectRoot}`,
      );
    }
    if (seenProjects.has(project.projectRoot)) {
      throw new BoardsError(
        "INVALID_INPUT",
        `duplicate projectRoot in batch recipe: ${project.projectRoot}`,
      );
    }
    seenProjects.add(project.projectRoot);
  }

  let itemsOverride: Record<string, PreviewItemRequestInput[]> | undefined;
  let operations = 0;

  if (mode === "code") {
    if (!call.code || call.code.trim() === "") {
      throw new BoardsError(
        "INVALID_INPUT",
        "code source is required when mode is 'code'",
      );
    }
    operations += 1;
    checkOperationBudget(operations, limits, "isolated executor");
    checkDurationBudget(startedAt, now, limits, "isolated executor");
    const execResult = call.isolatedExecutor!.execute(call.code, {
      actor: call.actor,
      catalogVersion: call.catalogVersion,
      projectRoots: call.projects.map((p) => p.projectRoot),
      limits,
      signal: call.signal,
    });
    assertNotCancelled(call.signal, "isolated executor");
    checkDurationBudget(startedAt, now, limits, "isolated executor");
    checkOutputBudget(execResult, limits, "isolated executor");
    itemsOverride = execResult.itemsByProject;
  }

  const plannedProjects: BatchProjectPlan[] = [];
  let totalItems = 0;
  let totalMutated = 0;

  for (const project of call.projects) {
    assertNotCancelled(call.signal, `preview ${project.projectRoot}`);
    checkDurationBudget(startedAt, now, limits, `preview ${project.projectRoot}`);

    const items = itemsOverride
      ? (itemsOverride[project.projectRoot] ?? [])
      : project.items;

    if (items.length === 0) {
      throw new BoardsError(
        "INVALID_INPUT",
        `at least one recipe finding is required for project ${project.projectRoot}`,
      );
    }

    operations += items.length;
    checkOperationBudget(operations, limits, `preview ${project.projectRoot}`);

    const previewCall: RecipePreviewCall = {
      catalogVersion: call.catalogVersion,
      projectRoot: project.projectRoot,
      actor: call.actor,
      items,
      requiredCapabilities: project.requiredCapabilities,
      surface: project.surface,
      permission: project.permission,
    };

    const previewDoc = previewRecipe(project.client, previewCall);
    assertBindingMatches(
      previewDoc.preview.binding,
      call.actor,
      project.projectRoot,
      previewDoc.preview.token,
    );

    const plannedItems: BatchPlannedItem[] = [];
    for (let i = 0; i < previewDoc.preview.items.length; i++) {
      assertNotCancelled(call.signal, `plan item ${project.projectRoot}`);
      const previewItem = previewDoc.preview.items[i];
      const sourceItem = items[i];
      const taskId = previewItem.taskId;
      plannedItems.push({
        itemId: batchItemId(project.projectRoot, taskId),
        projectRoot: project.projectRoot,
        taskId,
        expectedRevision: previewItem.expectedRevision,
        proposedRevision: previewItem.proposedRevision,
        changedFields: [...previewItem.changedFields],
        mutated: previewItem.mutated,
        edit: { ...(sourceItem?.edit ?? {}) },
      });
      if (previewItem.mutated) {
        totalMutated += 1;
      }
    }
    totalItems += plannedItems.length;

    plannedProjects.push({
      projectRoot: project.projectRoot,
      actor: call.actor,
      token: previewDoc.preview.token,
      binding: previewDoc.preview.binding,
      requiredCapabilities: previewDoc.requiredCapabilities,
      proposedDependencies: previewDoc.proposedDependencies,
      items: plannedItems,
      preview: previewDoc.preview,
    });
  }

  const planRevision = computeBatchPlanRevision(
    call.catalogVersion,
    call.actor,
    plannedProjects,
  );
  const batchPlanId = `bplan-${planRevision.replace(/^hdbplan1-/, "")}`;

  const durationMs = checkDurationBudget(startedAt, now, limits, "simulation finalize");
  const plan: BatchRecipePlan = {
    recipeSchemaVersion: RECIPE_SCHEMA_VERSION,
    catalogVersion: call.catalogVersion,
    actor: call.actor,
    mode,
    batchPlanId,
    planRevision,
    limits,
    usage: {
      operations,
      durationMs,
      outputBytes: 0,
    },
    writesPerformed: 0,
    totalItems,
    totalMutated,
    projects: plannedProjects,
  };
  plan.usage.outputBytes = checkOutputBudget(plan, limits, "simulation finalize");
  return plan;
}

/**
 * Applies only the selected changes of a validated batch recipe plan.
 * Fails before any write if the actor, project binding, token or plan revision
 * does not match, or if a selected task's revision moved since simulation.
 */
export function applyBatchRecipePlan(
  call: BatchRecipeApplyCall,
): BatchRecipeConfirmDocument {
  const now = call.now ?? (() => Date.now());
  const startedAt = now();
  const limits = resolveLimits(call.limits ?? call.plan.limits);

  assertNotCancelled(call.signal, "apply start");

  if (call.catalogVersion !== CATALOG_SCHEMA_VERSION || call.catalogVersion !== call.plan.catalogVersion) {
    throw new BoardsError(
      "INCOMPATIBLE_VERSION",
      `incompatible catalog version ${call.catalogVersion}; plan version is ${call.plan.catalogVersion}`,
    );
  }
  if (!call.actor || call.actor.trim() === "") {
    throw new BoardsError(
      "INVALID_INPUT",
      "actor is required to apply a batch recipe plan",
    );
  }
  if (call.actor !== call.plan.actor) {
    throw new BoardsError(
      "FOREIGN_PREVIEW",
      `batch plan ${call.plan.batchPlanId} belongs to actor ${call.plan.actor}, not ${call.actor}`,
    );
  }

  const computedRevision = computeBatchPlanRevision(
    call.plan.catalogVersion,
    call.plan.actor,
    call.plan.projects,
  );
  if (computedRevision !== call.plan.planRevision) {
    throw new BoardsError(
      "PREVIEW_TOKEN_INVALID",
      `batch plan ${call.plan.batchPlanId} revision mismatch (tampered plan)`,
    );
  }
  if (
    call.expectedPlanRevision !== undefined &&
    call.expectedPlanRevision !== call.plan.planRevision
  ) {
    throw new BoardsError(
      "PREVIEW_TOKEN_INVALID",
      `expected plan revision ${call.expectedPlanRevision} does not match ${call.plan.planRevision}`,
    );
  }

  const bindingsByRoot = new Map<string, BatchProjectClientBinding>();
  for (const binding of call.projects) {
    if (!binding.projectRoot || binding.projectRoot !== binding.client.projectRoot) {
      throw new BoardsError(
        "RECIPE_PROJECT_MISMATCH",
        `binding project ${binding.projectRoot || "<missing>"} does not match bound client ${binding.client.projectRoot}`,
      );
    }
    bindingsByRoot.set(binding.projectRoot, binding);
  }

  // Validate every planned item and selection before issuing any write.
  const plannedIndex = new Map<string, BatchPlannedItem>();
  for (const projectPlan of call.plan.projects) {
    const binding = bindingsByRoot.get(projectPlan.projectRoot);
    if (!binding) {
      throw new BoardsError(
        "RECIPE_PROJECT_MISMATCH",
        `missing client binding for planned project ${projectPlan.projectRoot}`,
      );
    }
    if (projectPlan.actor !== call.actor) {
      throw new BoardsError(
        "FOREIGN_PREVIEW",
        `project plan ${projectPlan.projectRoot} belongs to actor ${projectPlan.actor}, not ${call.actor}`,
      );
    }
    if (binding.token !== undefined && binding.token !== projectPlan.token) {
      throw new BoardsError(
        "FOREIGN_PREVIEW",
        `supplied token for ${projectPlan.projectRoot} does not match the validated plan token`,
      );
    }
    assertBindingMatches(
      projectPlan.binding,
      call.actor,
      projectPlan.projectRoot,
      projectPlan.token,
    );
    for (const item of projectPlan.items) {
      plannedIndex.set(item.itemId, item);
    }
  }

  const selectedSet = new Set<string>();
  if (call.selected === undefined) {
    for (const itemId of plannedIndex.keys()) {
      selectedSet.add(itemId);
    }
  } else {
    for (const sel of call.selected) {
      const id = batchItemId(sel.projectRoot, sel.taskId);
      if (!plannedIndex.has(id)) {
        throw new BoardsError(
          "INVALID_INPUT",
          `selected item ${id} is not part of validated plan ${call.plan.batchPlanId}`,
        );
      }
      selectedSet.add(id);
    }
  }

  if (selectedSet.size === 0) {
    throw new BoardsError(
      "INVALID_INPUT",
      "at least one planned item must be selected before applying",
    );
  }

  const selectedItemIds: string[] = [];
  const skippedItemIds: string[] = [];
  const projectsToApply: Array<{
    projectPlan: BatchProjectPlan;
    binding: BatchProjectClientBinding;
    selectedItems: BatchPlannedItem[];
    skippedItems: BatchPlannedItem[];
    tokenToApply: string;
  }> = [];

  let operations = 0;

  // Phase 1: prepare tokens & verify revisions for every project before ANY write.
  for (const projectPlan of call.plan.projects) {
    assertNotCancelled(call.signal, `prepare ${projectPlan.projectRoot}`);
    checkDurationBudget(startedAt, now, limits, `prepare ${projectPlan.projectRoot}`);

    const binding = bindingsByRoot.get(projectPlan.projectRoot)!;
    const selectedItems: BatchPlannedItem[] = [];
    const skippedItems: BatchPlannedItem[] = [];

    for (const item of projectPlan.items) {
      if (selectedSet.has(item.itemId)) {
        selectedItems.push(item);
        selectedItemIds.push(item.itemId);
      } else {
        skippedItems.push(item);
        skippedItemIds.push(item.itemId);
      }
    }

    if (selectedItems.length === 0) {
      projectsToApply.push({
        projectPlan,
        binding,
        selectedItems,
        skippedItems,
        tokenToApply: projectPlan.token,
      });
      continue;
    }

    let tokenToApply = projectPlan.token;

    if (selectedItems.length < projectPlan.items.length) {
      // Partial selection: mint a scoped preview containing only the selected items
      // pinned to their validated expectedRevision, and abort if any task moved.
      operations += selectedItems.length;
      checkOperationBudget(operations, limits, `scoped preview ${projectPlan.projectRoot}`);
      const scopedItems: PreviewItemRequestInput[] = selectedItems.map((item) => ({
        taskId: item.taskId,
        edit: {
          ...item.edit,
          expectedRevision: item.expectedRevision,
        },
      }));
      const scopedPreview = previewRecipe(binding.client, {
        catalogVersion: call.catalogVersion,
        projectRoot: projectPlan.projectRoot,
        actor: call.actor,
        items: scopedItems,
        requiredCapabilities: binding.requiredCapabilities,
        surface: binding.surface,
        permission: binding.permission,
      });
      assertBindingMatches(
        scopedPreview.preview.binding,
        call.actor,
        projectPlan.projectRoot,
        scopedPreview.preview.token,
      );
      for (const plannedItem of selectedItems) {
        const refreshed = scopedPreview.preview.items.find(
          (candidate) => candidate.taskId === plannedItem.taskId,
        );
        if (!refreshed) {
          throw new BoardsError(
            "PREVIEW_TOKEN_INVALID",
            `scoped preview for ${projectPlan.projectRoot} omitted selected task ${plannedItem.taskId}`,
          );
        }
        if (
          refreshed.expectedRevision !== plannedItem.expectedRevision ||
          (refreshed.currentRevision !== undefined &&
            refreshed.currentRevision !== null &&
            refreshed.currentRevision !== plannedItem.expectedRevision)
        ) {
          throw new BoardsError(
            "TASK_CHANGED",
            `task ${plannedItem.taskId} in ${projectPlan.projectRoot} moved from revision ${plannedItem.expectedRevision} to ${refreshed.currentRevision ?? refreshed.expectedRevision}`,
          );
        }
      }
      tokenToApply = scopedPreview.preview.token;
    }

    projectsToApply.push({
      projectPlan,
      binding,
      selectedItems,
      skippedItems,
      tokenToApply,
    });
  }

  // Phase 2: apply validated tokens per project.
  const projectResults: BatchProjectConfirmResult[] = [];
  for (const entry of projectsToApply) {
    assertNotCancelled(call.signal, `apply ${entry.projectPlan.projectRoot}`);
    checkDurationBudget(startedAt, now, limits, `apply ${entry.projectPlan.projectRoot}`);

    if (entry.selectedItems.length === 0) {
      projectResults.push({
        projectRoot: entry.projectPlan.projectRoot,
        applied: false,
        token: entry.tokenToApply,
        batchId: null,
        selectedTaskIds: [],
        skippedTaskIds: entry.skippedItems.map((i) => i.taskId),
        apply: null,
        receipt: null,
        conflicts: [],
      });
      continue;
    }

    operations += entry.selectedItems.length;
    checkOperationBudget(operations, limits, `apply ${entry.projectPlan.projectRoot}`);

    const confirmed = confirmRecipe(entry.binding.client, {
      catalogVersion: call.catalogVersion,
      projectRoot: entry.projectPlan.projectRoot,
      actor: call.actor,
      token: entry.tokenToApply,
      batchId: entry.binding.batchId,
      requiredCapabilities: entry.binding.requiredCapabilities,
      surface: entry.binding.surface,
      permission: entry.binding.permission,
    });

    projectResults.push({
      projectRoot: entry.projectPlan.projectRoot,
      applied: true,
      token: entry.tokenToApply,
      batchId: confirmed.batchId,
      selectedTaskIds: entry.selectedItems.map((i) => i.taskId),
      skippedTaskIds: entry.skippedItems.map((i) => i.taskId),
      apply: confirmed.apply,
      receipt: confirmed.receipt,
      conflicts: confirmed.apply.conflicts,
    });
  }

  const durationMs = checkDurationBudget(startedAt, now, limits, "apply finalize");
  const result: BatchRecipeConfirmDocument = {
    recipeSchemaVersion: RECIPE_SCHEMA_VERSION,
    catalogVersion: call.catalogVersion,
    actor: call.actor,
    batchPlanId: call.plan.batchPlanId,
    planRevision: call.plan.planRevision,
    selectedItemIds,
    skippedItemIds,
    usage: {
      operations,
      durationMs,
      outputBytes: 0,
    },
    projects: projectResults,
  };
  result.usage.outputBytes = checkOutputBudget(result, limits, "apply finalize");
  return result;
}

/**
 * Reconciles a batch recipe confirmation against its validated plan to verify
 * that receipts cover only the selected changes and zero out-of-plan writes occurred.
 */
export function reconcileBatchRecipe(
  plan: BatchRecipePlan,
  confirm: BatchRecipeConfirmDocument,
): BatchRecipeReconciliation {
  const mismatches: string[] = [];
  if (confirm.batchPlanId !== plan.batchPlanId) {
    mismatches.push(
      `batchPlanId mismatch: plan=${plan.batchPlanId} confirm=${confirm.batchPlanId}`,
    );
  }
  if (confirm.planRevision !== plan.planRevision) {
    mismatches.push(
      `planRevision mismatch: plan=${plan.planRevision} confirm=${confirm.planRevision}`,
    );
  }

  const selectedSet = new Set(confirm.selectedItemIds);
  const projectBreakdowns: BatchProjectReconciliation[] = [];
  const totals = {
    planned: 0,
    selected: 0,
    skipped: 0,
    confirmed: 0,
    rejected: 0,
    failed: 0,
    indeterminate: 0,
    outOfPlan: 0,
    missing: 0,
  };

  for (const projectPlan of plan.projects) {
    totals.planned += projectPlan.items.length;
    const projectResult = confirm.projects.find(
      (p) => p.projectRoot === projectPlan.projectRoot,
    );
    const selectedTaskIds = projectPlan.items
      .filter((item) => selectedSet.has(item.itemId))
      .map((item) => item.taskId);
    const skippedTaskIds = projectPlan.items
      .filter((item) => !selectedSet.has(item.itemId))
      .map((item) => item.taskId);

    const selectedTaskSet = new Set(selectedTaskIds);
    const receiptItems = projectResult?.receipt?.items ?? [];
    const seenTaskIds = new Set<string>();
    const outOfPlan: string[] = [];
    let confirmed = 0;
    let rejected = 0;
    let failed = 0;
    let indeterminate = 0;

    for (const receiptItem of receiptItems) {
      seenTaskIds.add(receiptItem.taskId);
      if (!selectedTaskSet.has(receiptItem.taskId)) {
        outOfPlan.push(receiptItem.taskId);
        mismatches.push(
          `out-of-plan receipt in ${projectPlan.projectRoot}: ${receiptItem.taskId}`,
        );
      }
      const state = receiptItem.state.toLowerCase();
      if (state === "confirmed" || state === "applied") {
        confirmed += 1;
      } else if (state === "rejected" || state === "conflict") {
        rejected += 1;
      } else if (state === "failed" || state === "error") {
        failed += 1;
      } else if (state === "indeterminate") {
        indeterminate += 1;
      }
    }

    const missing = selectedTaskIds.filter((taskId) => !seenTaskIds.has(taskId));
    for (const taskId of missing) {
      mismatches.push(
        `missing receipt in ${projectPlan.projectRoot}: ${taskId}`,
      );
    }

    totals.selected += selectedTaskIds.length;
    totals.skipped += skippedTaskIds.length;
    totals.confirmed += confirmed;
    totals.rejected += rejected;
    totals.failed += failed;
    totals.indeterminate += indeterminate;
    totals.outOfPlan += outOfPlan.length;
    totals.missing += missing.length;

    projectBreakdowns.push({
      projectRoot: projectPlan.projectRoot,
      selected: selectedTaskIds.length,
      skipped: skippedTaskIds.length,
      confirmed,
      rejected,
      failed,
      indeterminate,
      outOfPlan,
      missing,
    });
  }

  for (const projectResult of confirm.projects) {
    if (!plan.projects.some((p) => p.projectRoot === projectResult.projectRoot)) {
      mismatches.push(`out-of-plan project in confirm: ${projectResult.projectRoot}`);
      totals.outOfPlan += Math.max(1, projectResult.receipt?.items.length ?? 0);
    }
  }

  return {
    ok: mismatches.length === 0,
    batchPlanId: plan.batchPlanId,
    planRevision: plan.planRevision,
    totals,
    mismatches,
    projects: projectBreakdowns,
  };
}
