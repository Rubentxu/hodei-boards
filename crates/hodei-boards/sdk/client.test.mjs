import assert from "node:assert/strict";
import test from "node:test";

import { BoardsClient, BoardsError } from "./dist/client.js";
import { CATALOG_SCHEMA_VERSION } from "./dist/generated/boards.js";

function createMockTransport(responder) {
  const calls = [];
  return {
    calls,
    transport: {
      run(args, cwd) {
        calls.push({ args, cwd });
        return responder(args, cwd);
      },
    },
  };
}

function captureError(fn) {
  try {
    fn();
  } catch (error) {
    return error;
  }
  assert.fail("expected function to throw BoardsError");
}

test("preserves TASK_NOT_FOUND from structured stdout JSON before textual fallback", () => {
  const mock = createMockTransport(() => ({
    status: 1,
    stdout: JSON.stringify({
      code: "TASK_NOT_FOUND",
      message: "task missing: NOT_FOUND in store",
    }),
    stderr: "",
  }));
  const client = new BoardsClient(mock.transport, "/proyecto");

  const error = captureError(() => client.nextPreview());
  assert.ok(error instanceof BoardsError);
  assert.equal(error.code, "TASK_NOT_FOUND");
  assert.equal(mock.calls.length, 1);
  assert.deepEqual(mock.calls[0].args, ["task", "next", "--json"]);
});

test("preserves TASK_NOT_FOUND from structured stderr JSON", () => {
  const mock = createMockTransport(() => ({
    status: 1,
    stdout: "",
    stderr: JSON.stringify({ error: { code: "TASK_NOT_FOUND" } }),
  }));
  const client = new BoardsClient(mock.transport, "/proyecto");

  const error = captureError(() => client.nextPreview());
  assert.ok(error instanceof BoardsError);
  assert.equal(error.code, "TASK_NOT_FOUND");
});

test("preserves specific codes over substring matches in plain-text fallback", () => {
  for (const expected of [
    "TASK_NOT_FOUND",
    "PROJECT_NOT_FOUND",
    "AMBIGUOUS_DESTINATION",
  ]) {
    const mock = createMockTransport(() => ({
      status: 1,
      stdout: "",
      stderr: `error: ${expected}: details`,
    }));
    const client = new BoardsClient(mock.transport, "/proyecto");

    const error = captureError(() => client.nextPreview());
    assert.ok(error instanceof BoardsError);
    assert.equal(error.code, expected);
  }
});

test("rejects a JSON array as nextPreview without issuing extra CLI calls", () => {
  const mock = createMockTransport(() => ({
    status: 0,
    stdout: "[]",
    stderr: "",
  }));
  const client = new BoardsClient(mock.transport, "/proyecto");

  const error = captureError(() => client.nextPreview());
  assert.ok(error instanceof BoardsError);
  assert.equal(error.code, "INVALID_RESPONSE");
  assert.equal(mock.calls.length, 1);
  assert.deepEqual(mock.calls[0].args, ["task", "next", "--json"]);
});

test("rejects malformed nextPreview objects missing contract fields", () => {
  const invalidDocuments = [
    {},
    { reserved: false, selected: null },
    { reserved: "false", selected: null, rankedEligible: [] },
    { reserved: false, selected: {}, rankedEligible: [] },
    { reserved: false, selected: null, rankedEligible: [{}] },
  ];

  for (const doc of invalidDocuments) {
    const mock = createMockTransport(() => ({
      status: 0,
      stdout: JSON.stringify(doc),
      stderr: "",
    }));
    const client = new BoardsClient(mock.transport, "/proyecto");

    const error = captureError(() => client.nextPreview());
    assert.ok(error instanceof BoardsError);
    assert.equal(error.code, "INVALID_RESPONSE");
    assert.equal(mock.calls.length, 1);
  }
});

test("rejects a JSON array on explainDestination and describeCapability with status 0", () => {
  const mock = createMockTransport(() => ({
    status: 0,
    stdout: "[]",
    stderr: "",
  }));
  const client = new BoardsClient(mock.transport, "/proyecto");

  const explainError = captureError(() => client.explainDestination("/proyecto"));
  assert.ok(explainError instanceof BoardsError);
  assert.equal(explainError.code, "INVALID_RESPONSE");

  const describeError = captureError(() => client.describeCapability("task.view"));
  assert.ok(describeError instanceof BoardsError);
  assert.equal(describeError.code, "INVALID_RESPONSE");
});

test("rejects incompatible catalog version without calling CLI", () => {
  const mock = createMockTransport(() => {
    assert.fail("CLI must not be invoked on incompatible catalog version");
  });
  const client = new BoardsClient(mock.transport, "/proyecto");

  const error = captureError(() =>
    client.discover({ version: CATALOG_SCHEMA_VERSION + 1 }),
  );
  assert.ok(error instanceof BoardsError);
  assert.equal(error.code, "INCOMPATIBLE_VERSION");
  assert.equal(mock.calls.length, 0);
});

test("rejects ambiguous destination before any write call", () => {
  const mock = createMockTransport(() => ({
    status: 0,
    stdout: JSON.stringify({
      ambiguous: true,
      selectedRoot: null,
      candidates: [
        { root: "/proyecto/a", selected: false },
        { root: "/proyecto/b", selected: false },
      ],
    }),
    stderr: "",
  }));
  const client = new BoardsClient(mock.transport, "/proyecto");

  const error = captureError(() => client.nextClaim("alice"));
  assert.ok(error instanceof BoardsError);
  assert.equal(error.code, "AMBIGUOUS_DESTINATION");
  assert.deepEqual(error.candidates, ["/proyecto/a", "/proyecto/b"]);
  assert.equal(mock.calls.length, 1);
  assert.deepEqual(mock.calls[0].args, [
    "context",
    "explain",
    "--json",
    "--cwd",
    "/proyecto",
  ]);
});

test("accepts a valid nextPreview document matching the CLI JSON contract", () => {
  const cliPayload = {
    outcome: "suggested",
    reserved: false,
    suggestionDoesNotReserve: true,
    selected: { taskId: "TASK-1", title: "Valid task" },
    rankedEligible: [{ taskId: "TASK-1", title: "Valid task" }],
    explanations: [],
  };
  const mock = createMockTransport(() => ({
    status: 0,
    stdout: JSON.stringify(cliPayload),
    stderr: "",
  }));
  const client = new BoardsClient(mock.transport, "/proyecto");

  const preview = client.nextPreview();
  assert.deepEqual(preview, cliPayload);
  assert.equal(mock.calls.length, 1);
});
