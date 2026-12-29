import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  existsSync,
  mkdtempSync,
  mkdirSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import { BoardsClient, BoardsError, CliTransport } from "./dist/client.js";
import { CATALOG_SCHEMA_VERSION } from "./dist/generated/boards.js";
import {
  assertAdapterConnected,
  assertCrossSurfaceParity,
  assertDistinctActorIdentity,
  assertWriteHadEffect,
  compareCrossSurfaceSnapshots,
  confirmRecipe,
  previewRecipe,
} from "./dist/recipe.js";

function sha256(input) {
  return createHash("sha256").update(input).digest("hex");
}

function canonicalExportSha256(raw) {
  const parsed = JSON.parse(raw);
  const { exportedAt: _ignored, ...rest } = parsed;
  return sha256(JSON.stringify(rest));
}

function captureError(fn) {
  try {
    fn();
  } catch (error) {
    return error;
  }
  assert.fail("expected function to throw BoardsError");
}

function createDisposableProject(tag) {
  const root = mkdtempSync(join(tmpdir(), `hodei-boards-hdb243-${tag}-`));
  for (const dir of [
    "backlog/tasks",
    "backlog/archive/tasks",
    "backlog/milestones",
    "backlog/archive/milestones",
    "backlog/drafts",
    "backlog/docs",
    "backlog/decisions",
  ]) {
    mkdirSync(join(root, dir), { recursive: true });
  }
  writeFileSync(
    join(root, "backlog/config.yml"),
    [
      'project_name: "HDB-243 Continuity Lab"',
      'default_status: "To Do"',
      'statuses: ["To Do", "In Progress", "Done"]',
      "labels: []",
      'date_format: "yyyy-mm-dd"',
      'task_prefix: "task"',
      "auto_commit: false",
      "filesystem_only: true",
      "",
    ].join("\n"),
  );
  return root;
}

function findTaskFile(root, taskId) {
  const prefix = `${taskId.toLowerCase()} - `;
  const entries = readdirSync(join(root, "backlog/tasks"));
  const file = entries.find(
    (name) => name.toLowerCase().startsWith(prefix) && name.endsWith(".md"),
  );
  assert.ok(file, `task file not found for ${taskId} in ${entries.join(", ")}`);
  return join(root, "backlog/tasks", file);
}

function createMeasuredTransport(binary, identity, costs, surface = "cli") {
  return {
    run(args, cwd) {
      const start = performance.now();
      const result = spawnSync(binary, args, {
        cwd,
        encoding: "utf8",
        env: { ...process.env, NO_COLOR: "1", TZ: "UTC", LC_ALL: "C.UTF-8" },
      });
      const durationMs = Number((performance.now() - start).toFixed(2));
      const outcome = {
        status: result.status ?? 1,
        stdout: result.stdout ?? "",
        stderr: result.stderr ?? "",
        error: result.error ? String(result.error.code ?? result.error.message) : undefined,
      };
      costs.push({
        surface,
        operation: args.slice(0, 3).join(" "),
        actor: identity.actor,
        role: identity.role,
        processId: identity.processId,
        agentId: identity.agentId,
        durationMs,
        command: args,
      });
      assertAdapterConnected(outcome, `${surface}:${binary}`);
      return {
        status: outcome.status,
        stdout: outcome.stdout,
        stderr: outcome.stderr,
      };
    },
  };
}

function runJsonCli(transport, cwd, args) {
  const res = transport.run(args, cwd);
  assert.equal(
    res.status,
    0,
    `CLI failed (${args.join(" ")}): stderr=${res.stderr} stdout=${res.stdout}`,
  );
  return JSON.parse(res.stdout);
}

test("distinguishes OS process identity from agent identity", () => {
  assertDistinctActorIdentity({
    actor: "human:alice",
    role: "human",
    processId: 1001,
  });
  assertDistinctActorIdentity({
    actor: "agent:worker-1",
    role: "agent",
    processId: 1001,
    agentId: "worker-1",
  });

  const missingAgent = captureError(() =>
    assertDistinctActorIdentity({
      actor: "agent:worker-1",
      role: "agent",
      processId: 1001,
    }),
  );
  assert.ok(missingAgent instanceof BoardsError);
  assert.equal(missingAgent.code, "INVALID_INPUT");

  const mirroredPid = captureError(() =>
    assertDistinctActorIdentity({
      actor: "agent:worker-1",
      role: "agent",
      processId: 4242,
      agentId: "4242",
    }),
  );
  assert.ok(mirroredPid instanceof BoardsError);
  assert.equal(mirroredPid.code, "INVALID_INPUT");
});

test("fails loudly when adapter is disconnected", () => {
  for (const bad of [
    { status: 1, stdout: "", stderr: "", error: "ENOENT" },
    { status: 127, stdout: "", stderr: "command not found" },
    { status: 1, stdout: "", stderr: "ECONNREFUSED 127.0.0.1:8080" },
    { status: 1, stdout: "", stderr: "transport disconnected" },
  ]) {
    const err = captureError(() => assertAdapterConnected(bad, "mcp-stdio"));
    assert.ok(err instanceof BoardsError);
    assert.equal(err.code, "ADAPTER_DISCONNECTED");
  }

  assert.doesNotThrow(() =>
    assertAdapterConnected({ status: 0, stdout: "{}", stderr: "" }, "cli"),
  );
});

test("fails loudly when a write produces no observable effect", () => {
  const unchanged = { revision: "rev-1", markdownSha256: "abc123" };
  const err = captureError(() =>
    assertWriteHadEffect(unchanged, { ...unchanged }, { ok: true }),
  );
  assert.ok(err instanceof BoardsError);
  assert.equal(err.code, "WRITE_NO_EFFECT");

  const emptyReceipt = captureError(() =>
    assertWriteHadEffect(
      { revision: "rev-1", markdownSha256: "abc123" },
      { revision: "rev-2", markdownSha256: "def456" },
      {},
    ),
  );
  assert.ok(emptyReceipt instanceof BoardsError);
  assert.equal(emptyReceipt.code, "WRITE_NO_EFFECT");

  assert.doesNotThrow(() =>
    assertWriteHadEffect(
      { revision: "rev-1", markdownSha256: "abc123" },
      { revision: "rev-2", markdownSha256: "def456" },
      { batchId: "batch-1" },
    ),
  );
});

test("detects cross-surface snapshot mismatches across all required fields", () => {
  const base = {
    id: "TASK-1",
    revision: "rev-2",
    markdownSha256: "hash-md",
    criteria: ["AC1 [x]"],
    evidence: [{ id: "EV-1", result: "pass" }],
    exportSha256: "hash-exp",
    receipts: [{ batchId: "batch-1" }],
  };
  assert.deepEqual(compareCrossSurfaceSnapshots(base, { ...base }), []);
  assert.doesNotThrow(() => assertCrossSurfaceParity(base, { ...base }));

  const drifted = {
    ...base,
    revision: "rev-3",
    markdownSha256: "other-md",
    criteria: ["AC1 [ ]"],
    evidence: [],
    exportSha256: "other-exp",
    receipts: [],
  };
  const mismatches = compareCrossSurfaceSnapshots(base, drifted);
  assert.equal(mismatches.length, 6);
  const err = captureError(() => assertCrossSurfaceParity(base, drifted));
  assert.ok(err instanceof BoardsError);
  assert.equal(err.code, "CROSS_SURFACE_MISMATCH");
});

const REAL_BINARY = process.env.HODEI_BOARDS_BIN;

test(
  "real binary bidirectional continuity and negative checks (HDB-243)",
  { skip: !REAL_BINARY || !existsSync(REAL_BINARY) },
  () => {
    const project = createDisposableProject("sdk-e2e");
    const costs = [];
    const humanIdentity = {
      actor: "human:alice",
      role: "human",
      processId: process.pid,
    };
    const agentIdentity = {
      actor: "agent:worker-1",
      role: "agent",
      processId: process.pid + 100000,
      agentId: "worker-1",
    };
    assertDistinctActorIdentity(humanIdentity);
    assertDistinctActorIdentity(agentIdentity);

    try {
      const humanTransport = createMeasuredTransport(
        REAL_BINARY,
        humanIdentity,
        costs,
        "cli",
      );
      const agentTransport = createMeasuredTransport(
        REAL_BINARY,
        agentIdentity,
        costs,
        "sdk",
      );

      // Negative check 1: disconnected binary fails loudly.
      const deadTransport = createMeasuredTransport(
        join(project, "nonexistent-hodei-boards"),
        agentIdentity,
        costs,
        "cli",
      );
      const deadErr = captureError(() =>
        deadTransport.run(["task", "list", "--json"], project),
      );
      assert.ok(deadErr instanceof BoardsError);
      assert.equal(deadErr.code, "ADAPTER_DISCONNECTED");

      // Step 1 (Human): create task with acceptance criteria.
      const createRes = humanTransport.run(
        [
          "task",
          "create",
          "Verify cross-surface continuity",
          "--description",
          "Created by human process",
          "--ac",
          "Markdown and revision match on reopen",
          "--plain",
        ],
        project,
      );
      assert.equal(
        createRes.status,
        0,
        `task create failed: stderr=${createRes.stderr} stdout=${createRes.stdout}`,
      );
      const listed = runJsonCli(humanTransport, project, ["task", "list", "--json"]);
      const tasks = Array.isArray(listed) ? listed : listed.tasks ?? [];
      assert.equal(tasks.length, 1, "expected exactly one created task");
      const taskId = tasks[0].id;
      assert.ok(taskId, "created task must have id");

      const taskPath = findTaskFile(project, taskId);
      const initialView = runJsonCli(humanTransport, project, [
        "task",
        "view",
        taskId,
        "--json",
      ]);
      const initialEvidence = runJsonCli(humanTransport, project, [
        "task",
        "evidence",
        "list",
        taskId,
        "--json",
      ]);
      const beforeSnapshot = {
        revision: initialEvidence.taskRevision,
        markdownSha256: sha256(readFileSync(taskPath)),
      };
      assert.ok(initialView.task?.id === taskId, "task.view must return task.id");
      assert.ok(beforeSnapshot.revision.length === 64, "taskRevision must be sha256 hex");

      // Negative check 2: a silent no-op write fails loudly.
      const noopErr = captureError(() =>
        assertWriteHadEffect(beforeSnapshot, { ...beforeSnapshot }, { fake: true }),
      );
      assert.ok(noopErr instanceof BoardsError);
      assert.equal(noopErr.code, "WRITE_NO_EFFECT");

      // Step 2 (Agent): claim task, preview + confirm recipe, add evidence, release.
      const claimed = runJsonCli(agentTransport, project, [
        "task",
        "claim",
        taskId,
        "--actor",
        agentIdentity.actor,
        "--ttl",
        "3600",
        "--json",
      ]);
      const generation = String(claimed.generation);
      assert.ok(claimed.generation >= 1, "claim must return generation");

      const agentClient = new BoardsClient(agentTransport, project);
      const preview = previewRecipe(agentClient, {
        catalogVersion: CATALOG_SCHEMA_VERSION,
        projectRoot: project,
        actor: agentIdentity.actor,
        items: [
          {
            taskId,
            edit: {
              status: "In Progress",
              checkAcceptanceCriteria: [1],
            },
          },
        ],
      });
      const confirmed = confirmRecipe(agentClient, {
        catalogVersion: CATALOG_SCHEMA_VERSION,
        projectRoot: project,
        actor: agentIdentity.actor,
        token: preview.preview.token,
      });
      assert.ok(confirmed.receipt, "recipe confirm must preserve receipt");

      // Attach evidence as the agent (real command execution).
      const evidenceAdded = runJsonCli(agentTransport, project, [
        "task",
        "evidence",
        "add",
        taskId,
        "--criterion",
        "1",
        "--producer",
        agentIdentity.agentId,
        "--method",
        "test",
        "--knowledge",
        "observed",
        "--run",
        "true",
        "--json",
      ]);
      assert.ok(evidenceAdded, "evidence add must return record");

      // Export evidence from agent side.
      const agentExportPath = join(project, "agent-evidence-export.json");
      agentTransport.run(
        ["task", "evidence", "export", taskId, "--out", agentExportPath],
        project,
      );
      const agentExportRaw = readFileSync(agentExportPath, "utf8");

      // Release claim so human can reopen/review cleanly.
      runJsonCli(agentTransport, project, [
        "task",
        "release",
        taskId,
        "--actor",
        agentIdentity.actor,
        "--generation",
        generation,
        "--json",
      ]);

      // Step 3 (Human reopen): compare Markdown, identity, revision, criteria, evidence, export, receipts.
      const afterViewAgent = runJsonCli(agentTransport, project, [
        "task",
        "view",
        taskId,
        "--json",
      ]);
      const afterViewHuman = runJsonCli(humanTransport, project, [
        "task",
        "view",
        taskId,
        "--json",
      ]);
      const humanExportPath = join(project, "human-evidence-export.json");
      humanTransport.run(
        ["task", "evidence", "export", taskId, "--out", humanExportPath],
        project,
      );
      const humanExportRaw = readFileSync(humanExportPath, "utf8");

      const agentEvidence = runJsonCli(agentTransport, project, [
        "task",
        "evidence",
        "list",
        taskId,
        "--json",
      ]);
      const humanEvidence = runJsonCli(humanTransport, project, [
        "task",
        "evidence",
        "list",
        taskId,
        "--json",
      ]);

      const mdHash = sha256(readFileSync(taskPath));
      const agentSnapshot = {
        id: afterViewAgent.task.id,
        revision: agentEvidence.taskRevision,
        markdownSha256: mdHash,
        criteria: afterViewAgent.task.acceptanceCriteria ?? agentEvidence.criteria,
        evidence: agentEvidence.criteria[0].supports,
        exportSha256: canonicalExportSha256(agentExportRaw),
        receipts: [confirmed.receipt],
      };
      const humanSnapshot = {
        id: afterViewHuman.task.id,
        revision: humanEvidence.taskRevision,
        markdownSha256: sha256(readFileSync(taskPath)),
        criteria: afterViewHuman.task.acceptanceCriteria ?? humanEvidence.criteria,
        evidence: humanEvidence.criteria[0].supports,
        exportSha256: canonicalExportSha256(humanExportRaw),
        receipts: [confirmed.receipt],
      };

      assert.equal(humanSnapshot.id, taskId);
      assert.equal(humanSnapshot.revision.length, 64);
      assert.ok(humanSnapshot.evidence.length > 0, "verified evidence must be present");
      assert.equal(humanSnapshot.evidence[0].derivedState, "verified");
      assert.equal(humanEvidence.criteria[0].fulfilledByVerifiedSupport, true);
      assert.equal(afterViewHuman.task.acceptanceCriteriaCompleted, 1);
      assert.equal(afterViewHuman.task.status, "In Progress");
      assertWriteHadEffect(beforeSnapshot, humanSnapshot, confirmed.receipt);
      assertCrossSurfaceParity(agentSnapshot, humanSnapshot);

      // Verify per-surface cost records were retained for both identities.
      assert.ok(costs.some((c) => c.actor === humanIdentity.actor && c.surface === "cli"));
      assert.ok(costs.some((c) => c.actor === agentIdentity.actor && c.surface === "sdk"));
      assert.ok(costs.every((c) => typeof c.durationMs === "number" && c.durationMs >= 0));

      // Sanity check that CliTransport is also usable on the real binary.
      const cli = new CliTransport(REAL_BINARY);
      const list = cli.run(["task", "list", "--json"], project);
      assert.equal(list.status, 0);
    } finally {
      rmSync(project, { recursive: true, force: true });
    }
  },
);
