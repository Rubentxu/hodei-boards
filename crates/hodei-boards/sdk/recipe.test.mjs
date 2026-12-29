import assert from "node:assert/strict";
import test from "node:test";

import { BoardsClient, BoardsError } from "./dist/client.js";
import { CATALOG_SCHEMA_VERSION } from "./dist/generated/boards.js";
import {
  applyBatchRecipePlan,
  reconcileBatchRecipe,
  simulateBatchRecipe,
} from "./dist/recipe.js";

function captureError(fn) {
  try {
    fn();
  } catch (error) {
    return error;
  }
  assert.fail("expected function to throw BoardsError");
}

function createProjectMock(projectRoot, options = {}) {
  const calls = [];
  const state = {
    applyCalls: 0,
    previewCalls: 0,
    describeCalls: 0,
    revisions: { ...(options.revisions ?? {}) },
    bindingActor: options.bindingActor,
    bindingScope: options.bindingScope,
  };

  const client = new BoardsClient(
    {
      run(args, cwd) {
        calls.push({ args, cwd });
        const [a0, a1, a2] = args;

        if (a0 === "context" && a1 === "explain") {
          return {
            status: 0,
            stdout: JSON.stringify({
              ambiguous: false,
              selectedRoot: projectRoot,
              candidates: [{ root: projectRoot, selected: true }],
            }),
            stderr: "",
          };
        }

        if (a0 === "capabilities" && a1 === "describe") {
          state.describeCalls += 1;
          const capId = a2;
          return {
            status: 0,
            stdout: JSON.stringify({
              id: capId,
              status: "available",
              reason: "ok",
            }),
            stderr: "",
          };
        }

        if (a0 === "task" && a1 === "change" && a2 === "preview") {
          state.previewCalls += 1;
          const actorIdx = args.indexOf("--actor");
          const actor = actorIdx >= 0 ? args[actorIdx + 1] : "unknown";
          const taskDefs = options.previewTasks ?? [];
          const isScoped = state.previewCalls > 1;
          const scopedList =
            isScoped && options.scopedTasks
              ? options.scopedTasks
              : taskDefs;
          const items = scopedList.map((task) => {
            const currentRev = state.revisions[task.taskId] ?? task.expectedRevision;
            return {
              taskId: task.taskId,
              expectedRevision: currentRev,
              currentRevision: currentRev,
              proposedRevision: `${currentRev}-next`,
              changedFields: task.changedFields ?? ["status", "assignee"],
              mutated: true,
              claim: null,
            };
          });
          const token = `hdbprev1-${projectRoot.replace(/\W+/g, "")}-${state.previewCalls}`;
          options.lastPreviewToken?.(token, items);
          return {
            status: 0,
            stdout: JSON.stringify({
              capability: "hodei-boards/change-proposal@1",
              baselineBatchContract: "batch-v1",
              token,
              binding: {
                tenant: "local",
                actor: state.bindingActor ?? actor,
                scope: state.bindingScope ?? projectRoot,
              },
              createdAtUnix: 1700000000,
              frozenUpdatedDate: "2026-12-29",
              items,
            }),
            stderr: "",
          };
        }

        if (a0 === "task" && a1 === "change" && a2 === "apply") {
          state.applyCalls += 1;
          const tokenIdx = args.indexOf("--token");
          const token = tokenIdx >= 0 ? args[tokenIdx + 1] : "";
          const batchIdx = args.indexOf("--batch");
          const batchId =
            batchIdx >= 0
              ? args[batchIdx + 1]
              : `batch-${token.replace(/^hdbprev1-/, "").slice(0, 16)}`;
          const appliedTaskIds =
            options.applyTaskIdsByToken?.(token) ??
            (options.applyTaskIds ?? []);
          const items = appliedTaskIds.map((taskId, idx) => ({
            operationId: `op-${idx + 1}`,
            taskId,
            state: "confirmed",
            expectedRevision: state.revisions[taskId] ?? "rev-1",
            resultingRevision: `${state.revisions[taskId] ?? "rev-1"}-applied`,
            receiptId: `rcpt-${taskId}`,
          }));
          return {
            status: 0,
            stdout: JSON.stringify({
              capability: "hodei-boards/change-proposal@1",
              baselineBatchContract: "batch-v1",
              receipt: {
                capability: "hodei-boards/change-proposal@1",
                batchId,
                items,
                confirmed: items.length,
                rejected: 0,
                failed: 0,
                indeterminate: 0,
              },
              conflicts: [],
            }),
            stderr: "",
          };
        }

        throw new Error(`unexpected CLI args: ${args.join(" ")}`);
      },
    },
    projectRoot,
  );

  return { client, calls, state };
}

test("AC1: simulates batch recipe across two projects with zero writes, applies only selected items, and reconciles receipts", () => {
  const projA = createProjectMock("/ws/project-a", {
    previewTasks: [
      { taskId: "A-1", expectedRevision: "rev-a1" },
      { taskId: "A-2", expectedRevision: "rev-a2" },
    ],
    scopedTasks: [{ taskId: "A-1", expectedRevision: "rev-a1" }],
    applyTaskIds: ["A-1"],
  });
  const projB = createProjectMock("/ws/project-b", {
    previewTasks: [
      { taskId: "B-1", expectedRevision: "rev-b1" },
      { taskId: "B-2", expectedRevision: "rev-b2" },
    ],
    scopedTasks: [{ taskId: "B-2", expectedRevision: "rev-b2" }],
    applyTaskIds: ["B-2"],
  });

  // 1. Simulate across both projects: zero writes allowed.
  const plan = simulateBatchRecipe({
    catalogVersion: CATALOG_SCHEMA_VERSION,
    actor: "alice",
    projects: [
      {
        client: projA.client,
        projectRoot: "/ws/project-a",
        items: [
          { taskId: "A-1", edit: { status: "In Progress", assignee: ["alice"] } },
          { taskId: "A-2", edit: { status: "In Progress", assignee: ["bob"] } },
        ],
      },
      {
        client: projB.client,
        projectRoot: "/ws/project-b",
        items: [
          { taskId: "B-1", edit: { status: "In Progress", assignee: ["carol"] } },
          { taskId: "B-2", edit: { status: "In Progress", assignee: ["dave"] } },
        ],
      },
    ],
  });

  assert.equal(plan.writesPerformed, 0);
  assert.equal(plan.totalItems, 4);
  assert.equal(plan.totalMutated, 4);
  assert.equal(plan.projects.length, 2);
  assert.equal(projA.state.applyCalls, 0);
  assert.equal(projB.state.applyCalls, 0);
  assert.ok(plan.planRevision.startsWith("hdbplan1-"));
  assert.ok(plan.usage.operations === 4);
  assert.ok(plan.usage.outputBytes > 0);

  // 2. Apply ONLY selected items (A-1 and B-2).
  const confirm = applyBatchRecipePlan({
    catalogVersion: CATALOG_SCHEMA_VERSION,
    actor: "alice",
    plan,
    expectedPlanRevision: plan.planRevision,
    projects: [
      { client: projA.client, projectRoot: "/ws/project-a" },
      { client: projB.client, projectRoot: "/ws/project-b" },
    ],
    selected: [
      { projectRoot: "/ws/project-a", taskId: "A-1" },
      { projectRoot: "/ws/project-b", taskId: "B-2" },
    ],
  });

  assert.equal(projA.state.applyCalls, 1);
  assert.equal(projB.state.applyCalls, 1);
  assert.equal(projA.state.previewCalls, 2); // initial + scoped for partial selection
  assert.equal(projB.state.previewCalls, 2);
  assert.deepEqual(confirm.selectedItemIds, [
    "/ws/project-a::A-1",
    "/ws/project-b::B-2",
  ]);
  assert.deepEqual(confirm.skippedItemIds, [
    "/ws/project-a::A-2",
    "/ws/project-b::B-1",
  ]);

  // 3. Reconcile receipts against validated plan.
  const recon = reconcileBatchRecipe(plan, confirm);
  assert.equal(recon.ok, true);
  assert.deepEqual(recon.mismatches, []);
  assert.deepEqual(recon.totals, {
    planned: 4,
    selected: 2,
    skipped: 2,
    confirmed: 2,
    rejected: 0,
    failed: 0,
    indeterminate: 0,
    outOfPlan: 0,
    missing: 0,
  });
});

test("AC1: skips entire project with zero writes when none of its items are selected", () => {
  const projA = createProjectMock("/ws/project-a", {
    previewTasks: [{ taskId: "A-1", expectedRevision: "rev-a1" }],
    applyTaskIds: ["A-1"],
  });
  const projB = createProjectMock("/ws/project-b", {
    previewTasks: [{ taskId: "B-1", expectedRevision: "rev-b1" }],
    applyTaskIds: [],
  });

  const plan = simulateBatchRecipe({
    catalogVersion: CATALOG_SCHEMA_VERSION,
    actor: "alice",
    projects: [
      {
        client: projA.client,
        projectRoot: "/ws/project-a",
        items: [{ taskId: "A-1", edit: { status: "Done" } }],
      },
      {
        client: projB.client,
        projectRoot: "/ws/project-b",
        items: [{ taskId: "B-1", edit: { status: "Done" } }],
      },
    ],
  });

  const confirm = applyBatchRecipePlan({
    catalogVersion: CATALOG_SCHEMA_VERSION,
    actor: "alice",
    plan,
    projects: [
      { client: projA.client, projectRoot: "/ws/project-a" },
      { client: projB.client, projectRoot: "/ws/project-b" },
    ],
    selected: [{ projectRoot: "/ws/project-a", taskId: "A-1" }],
  });

  assert.equal(projA.state.applyCalls, 1);
  assert.equal(projA.state.previewCalls, 1); // full project selected -> reuses plan token
  assert.equal(projB.state.applyCalls, 0); // skipped completely

  const recon = reconcileBatchRecipe(plan, confirm);
  assert.equal(recon.ok, true);
  assert.equal(recon.totals.confirmed, 1);
  assert.equal(recon.totals.skipped, 1);
});

test("AC1: reconciliation flags out-of-plan writes", () => {
  const projA = createProjectMock("/ws/project-a", {
    previewTasks: [{ taskId: "A-1", expectedRevision: "rev-a1" }],
    applyTaskIds: ["A-1", "A-UNPLANNED"],
  });

  const plan = simulateBatchRecipe({
    catalogVersion: CATALOG_SCHEMA_VERSION,
    actor: "alice",
    projects: [
      {
        client: projA.client,
        projectRoot: "/ws/project-a",
        items: [{ taskId: "A-1", edit: { status: "Done" } }],
      },
    ],
  });

  const confirm = applyBatchRecipePlan({
    catalogVersion: CATALOG_SCHEMA_VERSION,
    actor: "alice",
    plan,
    projects: [{ client: projA.client, projectRoot: "/ws/project-a" }],
  });

  const recon = reconcileBatchRecipe(plan, confirm);
  assert.equal(recon.ok, false);
  assert.equal(recon.totals.outOfPlan, 1);
  assert.match(recon.mismatches[0], /out-of-plan receipt.*A-UNPLANNED/);
});

test("AC2: foreign actor, foreign token override and wrong scope fail with FOREIGN_PREVIEW and zero writes", () => {
  const projA = createProjectMock("/ws/project-a", {
    previewTasks: [{ taskId: "A-1", expectedRevision: "rev-a1" }],
    applyTaskIds: ["A-1"],
  });

  const plan = simulateBatchRecipe({
    catalogVersion: CATALOG_SCHEMA_VERSION,
    actor: "alice",
    projects: [
      {
        client: projA.client,
        projectRoot: "/ws/project-a",
        items: [{ taskId: "A-1", edit: { status: "Done" } }],
      },
    ],
  });

  const wrongActorError = captureError(() =>
    applyBatchRecipePlan({
      catalogVersion: CATALOG_SCHEMA_VERSION,
      actor: "mallory",
      plan,
      projects: [{ client: projA.client, projectRoot: "/ws/project-a" }],
    }),
  );
  assert.equal(wrongActorError.code, "FOREIGN_PREVIEW");

  const wrongTokenError = captureError(() =>
    applyBatchRecipePlan({
      catalogVersion: CATALOG_SCHEMA_VERSION,
      actor: "alice",
      plan,
      projects: [
        {
          client: projA.client,
          projectRoot: "/ws/project-a",
          token: "hdbprev1-foreign-token",
        },
      ],
    }),
  );
  assert.equal(wrongTokenError.code, "FOREIGN_PREVIEW");

  assert.equal(projA.state.applyCalls, 0);

  const foreignScopeProj = createProjectMock("/ws/project-a", {
    bindingScope: "/ws/other-project",
    previewTasks: [{ taskId: "A-1", expectedRevision: "rev-a1" }],
  });
  const foreignScopeError = captureError(() =>
    simulateBatchRecipe({
      catalogVersion: CATALOG_SCHEMA_VERSION,
      actor: "alice",
      projects: [
        {
          client: foreignScopeProj.client,
          projectRoot: "/ws/project-a",
          items: [{ taskId: "A-1", edit: { status: "Done" } }],
        },
      ],
    }),
  );
  assert.equal(foreignScopeError.code, "FOREIGN_PREVIEW");
});

test("AC2: stale revision and tampered plan revision fail with zero writes", () => {
  const projA = createProjectMock("/ws/project-a", {
    previewTasks: [
      { taskId: "A-1", expectedRevision: "rev-a1" },
      { taskId: "A-2", expectedRevision: "rev-a2" },
    ],
    scopedTasks: [{ taskId: "A-1", expectedRevision: "rev-a1" }],
    applyTaskIds: ["A-1"],
  });

  const plan = simulateBatchRecipe({
    catalogVersion: CATALOG_SCHEMA_VERSION,
    actor: "alice",
    projects: [
      {
        client: projA.client,
        projectRoot: "/ws/project-a",
        items: [
          { taskId: "A-1", edit: { status: "Done" } },
          { taskId: "A-2", edit: { status: "Done" } },
        ],
      },
    ],
  });

  const stalePlanErr = captureError(() =>
    applyBatchRecipePlan({
      catalogVersion: CATALOG_SCHEMA_VERSION,
      actor: "alice",
      plan,
      expectedPlanRevision: "hdbplan1-0000000000000000",
      projects: [{ client: projA.client, projectRoot: "/ws/project-a" }],
    }),
  );
  assert.equal(stalePlanErr.code, "PREVIEW_TOKEN_INVALID");
  assert.equal(projA.state.applyCalls, 0);

  // Move A-1 revision after simulation before selective apply.
  projA.state.revisions["A-1"] = "rev-a1-moved";
  const movedErr = captureError(() =>
    applyBatchRecipePlan({
      catalogVersion: CATALOG_SCHEMA_VERSION,
      actor: "alice",
      plan,
      projects: [{ client: projA.client, projectRoot: "/ws/project-a" }],
      selected: [{ projectRoot: "/ws/project-a", taskId: "A-1" }],
    }),
  );
  assert.equal(movedErr.code, "TASK_CHANGED");
  assert.equal(projA.state.applyCalls, 0);
});

test("AC2: AbortController cancellation stops simulation and apply before transport calls", () => {
  const projA = createProjectMock("/ws/project-a", {
    previewTasks: [{ taskId: "A-1", expectedRevision: "rev-a1" }],
    applyTaskIds: ["A-1"],
  });

  const simController = new AbortController();
  simController.abort("user cancelled simulation");
  const simErr = captureError(() =>
    simulateBatchRecipe({
      catalogVersion: CATALOG_SCHEMA_VERSION,
      actor: "alice",
      signal: simController.signal,
      projects: [
        {
          client: projA.client,
          projectRoot: "/ws/project-a",
          items: [{ taskId: "A-1", edit: { status: "Done" } }],
        },
      ],
    }),
  );
  assert.equal(simErr.code, "RECIPE_CANCELLED");
  assert.match(simErr.message, /user cancelled simulation/);
  assert.equal(projA.calls.length, 0);

  const plan = simulateBatchRecipe({
    catalogVersion: CATALOG_SCHEMA_VERSION,
    actor: "alice",
    projects: [
      {
        client: projA.client,
        projectRoot: "/ws/project-a",
        items: [{ taskId: "A-1", edit: { status: "Done" } }],
      },
    ],
  });
  const callsBeforeApply = projA.calls.length;

  const applyController = new AbortController();
  applyController.abort("user cancelled apply");
  const applyErr = captureError(() =>
    applyBatchRecipePlan({
      catalogVersion: CATALOG_SCHEMA_VERSION,
      actor: "alice",
      plan,
      signal: applyController.signal,
      projects: [{ client: projA.client, projectRoot: "/ws/project-a" }],
    }),
  );
  assert.equal(applyErr.code, "RECIPE_CANCELLED");
  assert.equal(projA.calls.length, callsBeforeApply);
  assert.equal(projA.state.applyCalls, 0);
});

test("AC2: code mode declares missing or non-isolated executor without unsafe fallback", () => {
  const projA = createProjectMock("/ws/project-a", {
    previewTasks: [{ taskId: "A-1", expectedRevision: "rev-a1" }],
  });

  const missingErr = captureError(() =>
    simulateBatchRecipe({
      catalogVersion: CATALOG_SCHEMA_VERSION,
      actor: "alice",
      mode: "code",
      code: "return { itemsByProject: {} };",
      projects: [{ client: projA.client, projectRoot: "/ws/project-a", items: [] }],
    }),
  );
  assert.equal(missingErr.code, "ISOLATED_EXECUTOR_UNAVAILABLE");
  assert.equal(projA.calls.length, 0);

  const nonIsolatedErr = captureError(() =>
    simulateBatchRecipe({
      catalogVersion: CATALOG_SCHEMA_VERSION,
      actor: "alice",
      mode: "code",
      code: "return { itemsByProject: {} };",
      isolatedExecutor: {
        name: "fake-host",
        isolated: false,
        execute() {
          assert.fail("non-isolated executor must never be invoked");
        },
      },
      projects: [{ client: projA.client, projectRoot: "/ws/project-a", items: [] }],
    }),
  );
  assert.equal(nonIsolatedErr.code, "ISOLATED_EXECUTOR_UNAVAILABLE");
  assert.equal(projA.calls.length, 0);

  // Explicit isolated executor works inside declared limits.
  const isolatedPlan = simulateBatchRecipe({
    catalogVersion: CATALOG_SCHEMA_VERSION,
    actor: "alice",
    mode: "code",
    code: "distribute A-1",
    isolatedExecutor: {
      name: "test-sandbox",
      isolated: true,
      execute() {
        return {
          itemsByProject: {
            "/ws/project-a": [{ taskId: "A-1", edit: { status: "In Progress" } }],
          },
        };
      },
    },
    projects: [{ client: projA.client, projectRoot: "/ws/project-a", items: [] }],
  });
  assert.equal(isolatedPlan.mode, "code");
  assert.equal(isolatedPlan.writesPerformed, 0);
  assert.equal(isolatedPlan.totalItems, 1);
});

test("enforces explicit operation, duration and output byte limits", () => {
  const projA = createProjectMock("/ws/project-a", {
    previewTasks: [
      { taskId: "A-1", expectedRevision: "rev-a1" },
      { taskId: "A-2", expectedRevision: "rev-a2" },
    ],
  });

  const opLimitErr = captureError(() =>
    simulateBatchRecipe({
      catalogVersion: CATALOG_SCHEMA_VERSION,
      actor: "alice",
      limits: { maxOperations: 1 },
      projects: [
        {
          client: projA.client,
          projectRoot: "/ws/project-a",
          items: [
            { taskId: "A-1", edit: { status: "Done" } },
            { taskId: "A-2", edit: { status: "Done" } },
          ],
        },
      ],
    }),
  );
  assert.equal(opLimitErr.code, "RECIPE_LIMIT_EXCEEDED");

  let tick = 0;
  const durationErr = captureError(() =>
    simulateBatchRecipe({
      catalogVersion: CATALOG_SCHEMA_VERSION,
      actor: "alice",
      limits: { maxDurationMs: 10 },
      now: () => {
        tick += 20;
        return tick;
      },
      projects: [
        {
          client: projA.client,
          projectRoot: "/ws/project-a",
          items: [{ taskId: "A-1", edit: { status: "Done" } }],
        },
      ],
    }),
  );
  assert.equal(durationErr.code, "RECIPE_LIMIT_EXCEEDED");

  const outputErr = captureError(() =>
    simulateBatchRecipe({
      catalogVersion: CATALOG_SCHEMA_VERSION,
      actor: "alice",
      limits: { maxOutputBytes: 64 },
      projects: [
        {
          client: projA.client,
          projectRoot: "/ws/project-a",
          items: [{ taskId: "A-1", edit: { status: "Done" } }],
        },
      ],
    }),
  );
  assert.equal(outputErr.code, "RECIPE_LIMIT_EXCEEDED");
});
