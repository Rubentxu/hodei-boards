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
