import assert from "node:assert/strict";
import test from "node:test";

import {
  BoardsClient,
  buildContractExample,
  classifyOperation,
  findCapabilityContract,
  listContractExamples,
  redactSensitiveText,
  validateDeclarativeOperation,
} from "./dist/client.js";
import {
  CAPABILITIES,
  CATALOG_SCHEMA_VERSION,
} from "./dist/generated/boards.js";

function uniqueDestinationResult(root = "/proyecto") {
  return {
    status: 0,
    stdout: JSON.stringify({
      ambiguous: false,
      selectedRoot: root,
      candidates: [{ root, selected: true }],
    }),
    stderr: "",
  };
}

function createMockTransport(responder) {
  const calls = [];
  return {
    calls,
    transport: {
      run(args, cwd) {
        calls.push({ args, cwd });
        return responder(args, cwd, calls.length);
      },
    },
  };
}

test("generates pure examples from CAPABILITIES without calling transport", () => {
  const examples = listContractExamples();
  assert.equal(examples.length, CAPABILITIES.length);

  const createExample = buildContractExample("task.create");
  assert.equal(createExample.op, "task.create");
  assert.deepEqual(createExample.requiredFields, ["title"]);
  assert.equal(typeof createExample.payload.title, "string");
  assert.equal(createExample.operationKind, "write");
  assert.equal(createExample.requiresConfirmation, true);
  assert.equal(createExample.mutatesState, true);
  assert.equal(createExample.contract.permission, "write");
  assert.equal(createExample.contract.effects, "write");
});

test("explicitly differentiates task.edit from change.preview", () => {
  const editContract = findCapabilityContract("task.edit");
  const previewContract = findCapabilityContract("change.preview");
  assert.ok(editContract);
  assert.ok(previewContract);

  assert.equal(classifyOperation(editContract), "write");
  assert.equal(classifyOperation(previewContract), "preview");

  const editExample = buildContractExample("task.edit");
  const previewExample = buildContractExample("change.preview");

  assert.equal(editExample.requiresConfirmation, true);
  assert.equal(editExample.mutatesState, true);
  assert.equal(editExample.contract.idempotent, false);

  assert.equal(previewExample.requiresConfirmation, false);
  assert.equal(previewExample.mutatesState, false);
  assert.equal(previewExample.contract.permission, "read");
  assert.equal(previewExample.contract.effects, "read-only");
  assert.equal(previewExample.contract.idempotent, true);
});

test("validates missing required fields and invalid payloads without side effects", () => {
  const missingCreate = validateDeclarativeOperation("task.create", {});
  assert.equal(missingCreate.valid, false);
  assert.deepEqual(missingCreate.missingFields, ["title"]);
  assert.equal(missingCreate.issues[0].code, "MISSING_REQUIRED_FIELD");

  const emptyTitle = validateDeclarativeOperation("task.create", {
    title: "   ",
  });
  assert.equal(emptyTitle.valid, false);
  assert.deepEqual(emptyTitle.missingFields, ["title"]);
  assert.equal(emptyTitle.issues[0].code, "EMPTY_VALUE");

  const missingApply = validateDeclarativeOperation("change.apply", {});
  assert.equal(missingApply.valid, false);
  assert.deepEqual(missingApply.missingFields, ["actor", "token"]);

  const nonObject = validateDeclarativeOperation("task.view", "TASK-1");
  assert.equal(nonObject.valid, false);
  assert.deepEqual(nonObject.missingFields, ["id"]);

  const unknown = validateDeclarativeOperation("task.nonexistent", {});
  assert.equal(unknown.valid, false);
  assert.equal(unknown.contract, null);
});

test("separates pending_confirmation from succeeded and rejected on task.create and task.edit", () => {
  const mock = createMockTransport((args) => {
    if (args[0] === "context" && args[1] === "explain") {
      return uniqueDestinationResult();
    }
    if (args[0] === "task" && args[1] === "create") {
      return {
        status: 0,
        stdout: JSON.stringify({ id: "TASK-42", title: "Recibos de compilacion" }),
        stderr: "",
      };
    }
    if (args[0] === "task" && args[1] === "view") {
      return {
        status: 0,
        stdout: JSON.stringify({ id: "TASK-42", status: "In Progress" }),
        stderr: "",
      };
    }
    if (args[0] === "task" && args[1] === "edit") {
      return {
        status: 0,
        stdout: JSON.stringify({ id: "TASK-42", status: "In Progress" }),
        stderr: "",
      };
    }
    assert.fail(`unexpected CLI args: ${args.join(" ")}`);
  });
  const client = new BoardsClient(mock.transport, "/proyecto");

  // 1. Create without confirmation -> pending_confirmation, no CLI call.
  const pendingCreate = client.executeDeclarative({
    op: "task.create",
    payload: { title: "Recibos de compilacion" },
    profile: "write",
  });
  assert.equal(pendingCreate.status, "pending_confirmation");
  assert.equal(pendingCreate.code, "CONFIRMATION_REQUIRED");
  assert.equal(pendingCreate.executed, false);
  assert.equal(pendingCreate.mutated, false);
  assert.equal(pendingCreate.requiresConfirmation, true);
  assert.equal(mock.calls.length, 0);

  // 2. Create with confirmation -> succeeded, destination check + single create call.
  const created = client.executeDeclarative({
    op: "task.create",
    payload: { title: "Recibos de compilacion" },
    profile: "write",
    confirmed: true,
  });
  assert.equal(created.status, "succeeded");
  assert.equal(created.code, "OK");
  assert.equal(created.executed, true);
  assert.equal(created.mutated, true);
  assert.equal(created.data.id, "TASK-42");
  assert.equal(mock.calls.length, 2);

  // 3. Edit without confirmation -> pending_confirmation, still no extra CLI call.
  const pendingEdit = client.executeDeclarative({
    op: "task.edit",
    payload: { id: "TASK-42", status: "In Progress" },
    profile: "write",
  });
  assert.equal(pendingEdit.status, "pending_confirmation");
  assert.equal(pendingEdit.operationKind, "write");
  assert.equal(pendingEdit.executed, false);
  assert.equal(pendingEdit.mutated, false);
  assert.equal(mock.calls.length, 2);

  // 4. Edit with confirmation -> succeeded.
  const edited = client.executeDeclarative({
    op: "task.edit",
    payload: { id: "TASK-42", status: "In Progress" },
    profile: "write",
    confirmed: true,
  });
  assert.equal(edited.status, "succeeded");
  assert.equal(edited.mutated, true);
  assert.equal(mock.calls.length, 4);

  // 5. Verify via read-only task.view without needing confirmation.
  const verified = client.executeDeclarative({
    op: "task.view",
    payload: { id: "TASK-42" },
    profile: "read",
  });
  assert.equal(verified.status, "succeeded");
  assert.equal(verified.mutated, false);
  assert.equal(verified.data.status, "In Progress");
  assert.equal(mock.calls.length, 5);
});

test("change.preview executes as read-only preview without confirmation or mutation", () => {
  const mock = createMockTransport((args) => {
    if (args[0] === "context" && args[1] === "explain") {
      return uniqueDestinationResult();
    }
    if (
      args[0] === "task" &&
      args[1] === "change" &&
      args[2] === "preview"
    ) {
      return {
        status: 0,
        stdout: JSON.stringify({
          capability: "hodei-boards/change-proposal@1",
          baselineBatchContract: "v1",
          token: "hdbprev1-demo",
          binding: { tenant: "local", actor: "agent-1", scope: "/proyecto" },
          createdAtUnix: 1700000000,
          frozenUpdatedDate: "2026-12-29",
          items: [],
        }),
        stderr: "",
      };
    }
    assert.fail(`unexpected CLI args: ${args.join(" ")}`);
  });
  const client = new BoardsClient(mock.transport, "/proyecto");

  const result = client.executeDeclarative({
    op: "change.preview",
    profile: "read",
    payload: {
      actor: "agent-1",
      items: [{ taskId: "TASK-1", edit: { status: "In Progress" } }],
    },
  });
  assert.equal(result.status, "succeeded");
  assert.equal(result.operationKind, "preview");
  assert.equal(result.requiresConfirmation, false);
  assert.equal(result.mutated, false);
  assert.equal(result.executed, true);
  assert.equal(result.data.token, "hdbprev1-demo");
});

test("rejects write and destructive operations under read profile without invoking transport", () => {
  const mock = createMockTransport(() => {
    assert.fail("transport must not be invoked under read profile for writes");
  });
  const client = new BoardsClient(mock.transport, "/proyecto");

  for (const request of [
    { op: "task.create", payload: { title: "Blocked" }, confirmed: true },
    { op: "task.edit", payload: { id: "TASK-1", status: "Done" }, confirmed: true },
    { op: "task.delete", payload: { id: "TASK-1" }, confirmed: true },
    {
      op: "change.apply",
      payload: { actor: "agent-1", token: "tok-1" },
      confirmed: true,
    },
  ]) {
    const result = client.executeDeclarative({ ...request, profile: "read" });
    assert.equal(result.status, "rejected");
    assert.equal(result.code, "READ_ONLY_PROFILE");
    assert.equal(result.executed, false);
    assert.equal(result.mutated, false);
  }
  assert.equal(mock.calls.length, 0);
});

test("never reports success on discordant HTTP status and redacts secrets", () => {
  // Case A: Non-2xx request httpStatus stops execution before transport.
  const noCallMock = createMockTransport(() => {
    assert.fail("transport must not run when request HTTP status is discordant");
  });
  const noCallClient = new BoardsClient(noCallMock.transport, "/proyecto");
  const preRejected = noCallClient.executeDeclarative({
    op: "task.view",
    payload: { id: "TASK-1" },
    httpStatus: 503,
  });
  assert.equal(preRejected.status, "rejected");
  assert.equal(preRejected.code, "HTTP_STATUS_DISCORDANT");
  assert.equal(preRejected.httpStatus, 503);
  assert.equal(preRejected.mutated, false);
  assert.equal(noCallMock.calls.length, 0);

  // Case B: Exit status 0 with ok:true body but discordant HTTP status inside JSON.
  const discordantBodyMock = createMockTransport(() => ({
    status: 0,
    stdout: JSON.stringify({
      ok: true,
      httpStatus: 502,
      message: "bad gateway token=super-secret-value Bearer abc.def.ghi",
    }),
    stderr: "",
  }));
  const discordantClient = new BoardsClient(
    discordantBodyMock.transport,
    "/proyecto",
  );
  const bodyRejected = discordantClient.executeDeclarative({
    op: "task.view",
    payload: { id: "TASK-1" },
  });
  assert.equal(bodyRejected.status, "rejected");
  assert.equal(bodyRejected.code, "HTTP_STATUS_DISCORDANT");
  assert.equal(bodyRejected.httpStatus, 502);
  assert.equal(bodyRejected.exitStatus, 0);
  assert.equal(bodyRejected.mutated, false);
  assert.ok(!bodyRejected.message.includes("super-secret-value"));
  assert.ok(!bodyRejected.message.includes("abc.def.ghi"));
  assert.ok(bodyRejected.message.includes("[REDACTED]"));

  // Case C: Exit status 1 with request HTTP 200 preserves exact code and does not retry.
  const exitErrorMock = createMockTransport((args) => {
    if (args[0] === "context" && args[1] === "explain") {
      return uniqueDestinationResult();
    }
    return {
      status: 1,
      stdout: JSON.stringify({
        code: "TASK_CHANGED",
        message: 'conflict Authorization: Bearer secret123 {"api_key":"sk-1234567890"}',
      }),
      stderr: "",
    };
  });
  const exitErrorClient = new BoardsClient(exitErrorMock.transport, "/proyecto");
  const conflict = exitErrorClient.executeDeclarative({
    op: "task.edit",
    payload: { id: "TASK-1", status: "Done" },
    profile: "write",
    confirmed: true,
    httpStatus: 200,
  });
  assert.equal(conflict.status, "rejected");
  assert.equal(conflict.code, "TASK_CHANGED");
  assert.equal(conflict.httpStatus, 200);
  assert.equal(conflict.exitStatus, 1);
  assert.equal(conflict.mutated, false);
  assert.ok(!conflict.message.includes("secret123"));
  assert.ok(!conflict.message.includes("sk-1234567890"));
  assert.equal(exitErrorMock.calls.length, 2); // destination check + 1 attempt, no retries
});

test("rejects missing fields and incompatible version with exact codes before transport", () => {
  const mock = createMockTransport(() => {
    assert.fail("transport must not be invoked on invalid input or version mismatch");
  });
  const client = new BoardsClient(mock.transport, "/proyecto");

  const missing = client.executeDeclarative({
    op: "change.apply",
    payload: {},
    profile: "write",
    confirmed: true,
  });
  assert.equal(missing.status, "rejected");
  assert.equal(missing.code, "INVALID_INPUT");
  assert.deepEqual(missing.missingFields, ["actor", "token"]);
  assert.ok(missing.message.includes("actor"));
  assert.ok(missing.message.includes("token"));

  const badVersion = client.executeDeclarative({
    op: "task.view",
    payload: { id: "TASK-1" },
    version: CATALOG_SCHEMA_VERSION + 1,
  });
  assert.equal(badVersion.status, "rejected");
  assert.equal(badVersion.code, "INCOMPATIBLE_VERSION");
  assert.equal(mock.calls.length, 0);
});

test("redactSensitiveText preserves machine codes and field names while redacting values", () => {
  const raw =
    'PREVIEW_TOKEN_INVALID missing field token; header Authorization: Bearer my-jwt-value; {"secret":"top-secret"}';
  const redacted = redactSensitiveText(raw);
  assert.ok(redacted.includes("PREVIEW_TOKEN_INVALID"));
  assert.ok(redacted.includes("missing field token"));
  assert.ok(redacted.includes('"secret":"[REDACTED]"'));
  assert.ok(!redacted.includes("my-jwt-value"));
  assert.ok(!redacted.includes("top-secret"));
});
