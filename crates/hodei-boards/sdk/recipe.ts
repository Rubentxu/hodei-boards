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
