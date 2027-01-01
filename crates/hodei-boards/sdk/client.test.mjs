import assert from "node:assert/strict";
import {
  chmodSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import {
  BoardsClient,
  BoardsError,
  CliTransport,
  DEFAULT_MAX_RESPONSE_BYTES,
} from "./dist/client.js";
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

// --- HDB-348: size limits, typed overflow, cancellation ---

function writeFakeBinary(body) {
  const dir = mkdtempSync(join(tmpdir(), "hdb348-fake-"));
  const path = join(dir, "fake-hodei-boards.mjs");
  writeFileSync(path, `#!/usr/bin/env node\n${body}\n`);
  chmodSync(path, 0o755);
  return { dir, path };
}

function paddedDocument(totalBytes, prefix, suffix) {
  const padLength = totalBytes - prefix.length - suffix.length;
  assert.ok(padLength >= 0, "total size must fit prefix+suffix");
  return prefix + "x".repeat(padLength) + suffix;
}

function emitterFake(totalBytes) {
  const document = paddedDocument(
    totalBytes,
    '{"task":{"id":"TASK-1"},"pad":"',
    '"}',
  );
  return writeFakeBinary(
    `process.stdout.write(${JSON.stringify(document)});`,
  );
}

function hangerFake() {
  return writeFakeBinary(
    [
      'import { writeFileSync } from "node:fs";',
      'process.stdout.write("partial");',
      "writeFileSync(process.argv[2], String(process.pid));",
      "setInterval(() => {}, 1000);",
    ].join("\n"),
  );
}

function streamerFake() {
  return writeFakeBinary(
    [
      'import { writeFileSync } from "node:fs";',
      "writeFileSync(process.argv[2], String(process.pid));",
      'setInterval(() => process.stdout.write("y".repeat(8192)), 5);',
    ].join("\n"),
  );
}

async function waitForPidFile(path) {
  for (let attempt = 0; attempt < 250; attempt += 1) {
    if (existsSync(path)) {
      const pid = Number(readFileSync(path, "utf8").trim());
      if (Number.isInteger(pid) && pid > 0) {
        return pid;
      }
    }
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  assert.fail(`pid file never appeared: ${path}`);
}

async function pidIsDead(pid) {
  for (let attempt = 0; attempt < 100; attempt += 1) {
    try {
      process.kill(pid, 0);
    } catch {
      return true;
    }
    await new Promise((resolve) => setTimeout(resolve, 20));
  }
  return false;
}

async function captureAsyncError(promise) {
  try {
    await promise;
  } catch (error) {
    return error;
  }
  assert.fail("expected promise to reject with BoardsError");
}

test("HDB-348: sync transport admits 1,201,390-byte detail and 1,975,727-byte list by default", () => {
  assert.ok(DEFAULT_MAX_RESPONSE_BYTES > 1_975_727);
  for (const bytes of [1_201_390, 1_975_727]) {
    const fake = emitterFake(bytes);
    try {
      const transport = new CliTransport(fake.path);
      const result = transport.run(["task", "view", "TASK-1", "--json"], fake.dir);
      assert.equal(result.status, 0);
      assert.equal(Buffer.byteLength(result.stdout, "utf8"), bytes);
      assert.equal(JSON.parse(result.stdout).task.id, "TASK-1");
    } finally {
      rmSync(fake.dir, { recursive: true, force: true });
    }
  }
});

test("HDB-348: sync transport edge - exactly limit passes, limit+1 is RESPONSE_TOO_LARGE", () => {
  const atLimit = emitterFake(1024);
  const overLimit = emitterFake(1025);
  const wayOver = emitterFake(5000);
  try {
    const ok = new CliTransport(atLimit.path, { maxResponseBytes: 1024 }).run(
      ["task", "view", "TASK-1", "--json"],
      atLimit.dir,
    );
    assert.equal(Buffer.byteLength(ok.stdout, "utf8"), 1024);

    const edgeError = captureError(() =>
      new CliTransport(overLimit.path, { maxResponseBytes: 1024 }).run(
        ["task", "view", "TASK-1", "--json"],
        overLimit.dir,
      ),
    );
    assert.ok(edgeError instanceof BoardsError);
    assert.equal(edgeError.code, "RESPONSE_TOO_LARGE");
    assert.equal(edgeError.limitBytes, 1024);
    assert.equal(edgeError.receivedBytes, 1025);
    assert.ok(!edgeError.message.includes("install the hodei-boards CLI"));

    const overflowError = captureError(() =>
      new CliTransport(wayOver.path).run(
        ["task", "view", "TASK-1", "--json"],
        wayOver.dir,
        { maxResponseBytes: 1024 },
      ),
    );
    assert.equal(overflowError.code, "RESPONSE_TOO_LARGE");
    assert.equal(overflowError.limitBytes, 1024);
    assert.ok(overflowError.receivedBytes >= 1024);
    assert.ok(!overflowError.message.includes("install the hodei-boards CLI"));
  } finally {
    for (const fake of [atLimit, overLimit, wayOver]) {
      rmSync(fake.dir, { recursive: true, force: true });
    }
  }
});

test("HDB-348: async transport admits corpus sizes and enforces the exact edge", async () => {
  for (const bytes of [1_201_390, 1_975_727]) {
    const fake = emitterFake(bytes);
    try {
      const result = await new CliTransport(fake.path).runAsync(
        ["task", "list", "--json"],
        fake.dir,
      );
      assert.equal(result.status, 0);
      assert.equal(Buffer.byteLength(result.stdout, "utf8"), bytes);
    } finally {
      rmSync(fake.dir, { recursive: true, force: true });
    }
  }
  const atLimit = emitterFake(1024);
  const overLimit = emitterFake(1025);
  try {
    const ok = await new CliTransport(atLimit.path, {
      maxResponseBytes: 1024,
    }).runAsync(["task", "view", "TASK-1", "--json"], atLimit.dir);
    assert.equal(Buffer.byteLength(ok.stdout, "utf8"), 1024);

    const error = await captureAsyncError(
      new CliTransport(overLimit.path, { maxResponseBytes: 1024 }).runAsync(
        ["task", "view", "TASK-1", "--json"],
        overLimit.dir,
      ),
    );
    assert.ok(error instanceof BoardsError);
    assert.equal(error.code, "RESPONSE_TOO_LARGE");
    assert.equal(error.limitBytes, 1024);
    assert.equal(error.receivedBytes, 1025);
    assert.ok(!error.message.includes("install the hodei-boards CLI"));
  } finally {
    for (const fake of [atLimit, overLimit]) {
      rmSync(fake.dir, { recursive: true, force: true });
    }
  }
});

test("HDB-348: ENOENT is CLI_NOT_FOUND in both transports; pre-aborted never spawns", async () => {
  const missing = new CliTransport("/nonexistent/hodei-boards");
  const syncError = captureError(() => missing.run(["task", "list"], "/tmp"));
  assert.equal(syncError.code, "CLI_NOT_FOUND");
  assert.ok(syncError.message.includes("/nonexistent/hodei-boards"));

  const asyncError = await captureAsyncError(
    missing.runAsync(["task", "list"], "/tmp"),
  );
  assert.equal(asyncError.code, "CLI_NOT_FOUND");

  const fake = hangerFake();
  try {
    const pidFile = join(fake.dir, "pid");
    const controller = new AbortController();
    controller.abort();
    const abortedError = await captureAsyncError(
      new CliTransport(fake.path).runAsync(["task", "view", "TASK-1"], fake.dir, {
        signal: controller.signal,
      }),
    );
    assert.equal(abortedError.code, "CANCELLED");
    assert.equal(existsSync(pidFile), false);
  } finally {
    rmSync(fake.dir, { recursive: true, force: true });
  }
});

test("HDB-348: cancellation during an async read terminates the process", async () => {
  const fake = hangerFake();
  const pidFile = join(fake.dir, "pid");
  const controller = new AbortController();
  const promise = new CliTransport(fake.path).runAsync([pidFile], fake.dir, {
    signal: controller.signal,
  });
  // Guard: if an assertion below fails before the promise is
  // awaited, its rejection must not surface as unhandled.
  promise.catch(() => {});
  try {
    const pid = await waitForPidFile(pidFile);
    controller.abort();
    const error = await captureAsyncError(promise);
    assert.ok(error instanceof BoardsError);
    assert.equal(error.code, "CANCELLED");
    assert.equal(await pidIsDead(pid), true, `pid ${pid} must be terminated`);
  } finally {
    controller.abort();
    rmSync(fake.dir, { recursive: true, force: true });
  }
});

test("HDB-348: repeated cancellations and overflows leave no processes or descriptors", async () => {
  // Cancellation iterations use the hanger (never crosses the
  // limit, so no race with overflow); overflow iterations use
  // the streamer (crosses it immediately).
  const hanger = hangerFake();
  const streamer = streamerFake();
  const fdCount = () => readdirSync("/proc/self/fd").length;
  try {
    const cancelTransport = new CliTransport(hanger.path, {
      maxResponseBytes: 4096,
    });
    const overflowTransport = new CliTransport(streamer.path, {
      maxResponseBytes: 4096,
    });
    const before = fdCount();
    for (let iteration = 0; iteration < 5; iteration += 1) {
      const pidFile = join(hanger.dir, `pid-${iteration}`);
      if (iteration % 2 === 0) {
        const controller = new AbortController();
        const promise = cancelTransport.runAsync([pidFile], hanger.dir, {
          signal: controller.signal,
        });
        promise.catch(() => {});
        try {
          const pid = await waitForPidFile(pidFile);
          controller.abort();
          const error = await captureAsyncError(promise);
          assert.equal(error.code, "CANCELLED");
          assert.equal(await pidIsDead(pid), true);
        } finally {
          controller.abort();
        }
      } else {
        const overflowPidFile = join(streamer.dir, `pid-${iteration}`);
        const error = await captureAsyncError(
          overflowTransport.runAsync([overflowPidFile], streamer.dir),
        );
        assert.equal(error.code, "RESPONSE_TOO_LARGE");
        const pid = Number(readFileSync(overflowPidFile, "utf8").trim());
        assert.ok(Number.isInteger(pid) && pid > 0, "streamer must record its pid");
        assert.equal(await pidIsDead(pid), true);
      }
    }
    const after = fdCount();
    assert.ok(
      after <= before,
      `open descriptors must not grow across cancellations (before=${before}, after=${after})`,
    );
  } finally {
    rmSync(hanger.dir, { recursive: true, force: true });
    rmSync(streamer.dir, { recursive: true, force: true });
  }
});

test("HDB-348: an overflowed write is executed exactly once, never repeated", () => {
  const dir = mkdtempSync(join(tmpdir(), "hdb348-counter-"));
  const counterFile = join(dir, "invocations");
  const fake = writeFakeBinary(
    [
      'import { appendFileSync } from "node:fs";',
      "const args = process.argv.slice(2);",
      'if (args.includes("explain")) {',
      `  process.stdout.write(JSON.stringify({ambiguous:false,selectedRoot:${JSON.stringify(dir)},candidates:[{root:${JSON.stringify(dir)},selected:true}]}));`,
      "} else {",
      `  appendFileSync(${JSON.stringify(counterFile)}, "x");`,
      '  process.stdout.write("y".repeat(100000));',
      "}",
    ].join("\n"),
  );
  try {
    const client = new BoardsClient(
      new CliTransport(fake.path, { maxResponseBytes: 4096 }),
      dir,
    );
    const result = client.executeDeclarative({
      op: "task.create",
      payload: { title: "Overflow write" },
      confirmed: true,
    });
    assert.equal(result.status, "rejected");
    assert.equal(result.code, "RESPONSE_TOO_LARGE");
    assert.ok(!result.message.includes("install the hodei-boards CLI"));
    assert.equal(readFileSync(counterFile, "utf8").length, 1);
  } finally {
    rmSync(dir, { recursive: true, force: true });
    rmSync(fake.dir, { recursive: true, force: true });
  }
});

test("HDB-348: async client twin reads a large valid document and rejects over-limit typed", async () => {
  const totalBytes = 1_201_390;
  const prefix = '{"reserved":false,"selected":null,"rankedEligible":[],"pad":"';
  const suffix = '"}';
  const document = paddedDocument(totalBytes, prefix, suffix);
  const fake = writeFakeBinary(
    `process.stdout.write(${JSON.stringify(document)});`,
  );
  try {
    const client = new BoardsClient(new CliTransport(fake.path), fake.dir);
    const preview = await client.nextPreviewAsync();
    assert.equal(preview.reserved, false);
    assert.equal(preview.pad.length, totalBytes - prefix.length - suffix.length);

    const error = await captureAsyncError(
      client.nextPreviewAsync({ maxResponseBytes: 1024 }),
    );
    assert.ok(error instanceof BoardsError);
    assert.equal(error.code, "RESPONSE_TOO_LARGE");
    assert.equal(error.limitBytes, 1024);
  } finally {
    rmSync(fake.dir, { recursive: true, force: true });
  }
});

test("HDB-348: invalid maxResponseBytes fails fast as INVALID_INPUT", async () => {
  const constructorError = captureError(
    () => new CliTransport("hodei-boards", { maxResponseBytes: 0 }),
  );
  assert.equal(constructorError.code, "INVALID_INPUT");

  const callError = captureError(() =>
    new CliTransport("hodei-boards").run(["task", "list"], "/tmp", {
      maxResponseBytes: -1,
    }),
  );
  assert.equal(callError.code, "INVALID_INPUT");

  const asyncError = await captureAsyncError(
    new CliTransport("hodei-boards").runAsync(["task", "list"], "/tmp", {
      maxResponseBytes: 1.5,
    }),
  );
  assert.equal(asyncError.code, "INVALID_INPUT");
});

test("HDB-348: async twin on a sync-only transport fails explicitly", async () => {
  const mock = createMockTransport(() => ({
    status: 0,
    stdout: JSON.stringify({
      reserved: false,
      selected: null,
      rankedEligible: [],
    }),
    stderr: "",
  }));
  const client = new BoardsClient(mock.transport, "/proyecto");
  const error = await captureAsyncError(client.nextPreviewAsync());
  assert.ok(error instanceof BoardsError);
  assert.equal(error.code, "CLI_ERROR");
  assert.equal(mock.calls.length, 0);
});

// --- HDB-348 correccion: paginacion task.list (--max-count/--skip) ---

// Fake faithful to the real `task list --json` document: the
// --max-count/--skip window applies after filtering; only a cut
// window carries total/nextSkip, with nextSkip null when no
// further page follows, and both fields absent otherwise.
const PAGE_CORPUS = ["P-1", "P-2", "P-3", "P-4", "P-5"].map((id) => ({
  id,
  title: `Task ${id}`,
}));

function pageDocument(args) {
  const maxAt = args.indexOf("--max-count");
  const skipAt = args.indexOf("--skip");
  const maxCount = maxAt >= 0 ? Number(args[maxAt + 1]) : undefined;
  const skip = skipAt >= 0 ? Number(args[skipAt + 1]) : 0;
  const total = PAGE_CORPUS.length;
  const end =
    maxCount === undefined ? total : Math.min(total, skip + maxCount);
  const windowed = PAGE_CORPUS.slice(skip, end);
  const document = {
    schemaVersion: 1,
    kind: "task-list",
    tasks: windowed,
  };
  if (windowed.length < total) {
    document.total = total;
    document.nextSkip = end < total ? end : null;
  }
  return document;
}

function pageResponder(args) {
  return { status: 0, stdout: JSON.stringify(pageDocument(args)), stderr: "" };
}

function createAsyncMockTransport(responder) {
  const calls = [];
  return {
    calls,
    transport: {
      async runAsync(args, cwd) {
        calls.push({ args, cwd });
        return responder(args, cwd);
      },
    },
  };
}

const taskIds = (document) => document.tasks.map((task) => task.id);

test("HDB-348 paginacion: listTasks delega --max-count/--skip y el resultado expone la pagina y nextSkip", () => {
  const mock = createMockTransport(pageResponder);
  const client = new BoardsClient(mock.transport, "/proyecto");

  const first = client.listTasks({}, { maxCount: 2 });
  assert.deepEqual(mock.calls[0].args, [
    "task",
    "list",
    "--max-count",
    "2",
    "--json",
  ]);
  assert.deepEqual(taskIds(first), ["P-1", "P-2"]);
  assert.equal(first.total, 5);
  assert.equal(first.nextSkip, 2);

  const second = client.listTasks({}, { maxCount: 2, skip: 2 });
  assert.deepEqual(mock.calls[1].args, [
    "task",
    "list",
    "--max-count",
    "2",
    "--skip",
    "2",
    "--json",
  ]);
  assert.deepEqual(taskIds(second), ["P-3", "P-4"]);
  assert.equal(second.total, 5);
  assert.equal(second.nextSkip, 4);

  const last = client.listTasks({}, { maxCount: 2, skip: 4 });
  assert.deepEqual(taskIds(last), ["P-5"]);
  assert.equal(last.total, 5);
  assert.equal("nextSkip" in last, true);
  assert.equal(last.nextSkip, null);
});

test("HDB-348 paginacion: sin opciones el comportamiento anterior queda intacto", () => {
  const mock = createMockTransport(pageResponder);
  const client = new BoardsClient(mock.transport, "/proyecto");

  const all = client.listTasks();
  assert.deepEqual(mock.calls[0].args, ["task", "list", "--json"]);
  assert.deepEqual(taskIds(all), ["P-1", "P-2", "P-3", "P-4", "P-5"]);
  assert.equal("total" in all, false);
  assert.equal("nextSkip" in all, false);

  client.listTasks({ status: "To Do", search: "needle" }, { skip: 1 });
  assert.deepEqual(mock.calls[1].args, [
    "task",
    "list",
    "--status",
    "To Do",
    "--search",
    "needle",
    "--skip",
    "1",
    "--json",
  ]);
});

test("HDB-348 paginacion: valores invalidos son INVALID_INPUT sin invocar la CLI", async () => {
  for (const options of [
    { maxCount: 0 },
    { maxCount: 1.5 },
    { skip: -1 },
    { skip: 2.5 },
  ]) {
    const syncMock = createMockTransport(pageResponder);
    const syncClient = new BoardsClient(syncMock.transport, "/proyecto");
    const syncError = captureError(() => syncClient.listTasks({}, options));
    assert.ok(syncError instanceof BoardsError);
    assert.equal(syncError.code, "INVALID_INPUT");
    assert.equal(syncMock.calls.length, 0);

    const asyncMock = createAsyncMockTransport(pageResponder);
    const asyncClient = new BoardsClient(asyncMock.transport, "/proyecto");
    const asyncError = await captureAsyncError(
      asyncClient.listTasksAsync({}, options),
    );
    assert.equal(asyncError.code, "INVALID_INPUT");
    assert.equal(asyncMock.calls.length, 0);
  }
});

test("HDB-348 paginacion: listTasksAsync delega la ventana y devuelve la segunda pagina", async () => {
  const mock = createAsyncMockTransport(pageResponder);
  const client = new BoardsClient(mock.transport, "/proyecto");

  const second = await client.listTasksAsync({}, { maxCount: 2, skip: 2 });
  assert.deepEqual(mock.calls[0].args, [
    "task",
    "list",
    "--max-count",
    "2",
    "--skip",
    "2",
    "--json",
  ]);
  assert.deepEqual(taskIds(second), ["P-3", "P-4"]);
  assert.equal(second.total, 5);
  assert.equal(second.nextSkip, 4);

  const all = await client.listTasksAsync();
  assert.deepEqual(mock.calls[1].args, ["task", "list", "--json"]);
  assert.equal("total" in all, false);
  assert.equal("nextSkip" in all, false);
});

test("HDB-348 paginacion: task.list declarativo acepta maxCount/skip en el payload", () => {
  const mock = createMockTransport(pageResponder);
  const client = new BoardsClient(mock.transport, "/proyecto");

  const paged = client.executeDeclarative({
    op: "task.list",
    payload: { maxCount: 2, skip: 2 },
  });
  assert.equal(paged.status, "succeeded");
  assert.deepEqual(mock.calls[0].args, [
    "task",
    "list",
    "--max-count",
    "2",
    "--skip",
    "2",
    "--json",
  ]);
  assert.deepEqual(taskIds(paged.data), ["P-3", "P-4"]);
  assert.equal(paged.data.total, 5);
  assert.equal(paged.data.nextSkip, 4);

  const invalid = client.executeDeclarative({
    op: "task.list",
    payload: { maxCount: 0 },
  });
  assert.equal(invalid.status, "rejected");
  assert.equal(invalid.code, "INVALID_INPUT");
  assert.equal(invalid.executed, false);
  assert.equal(mock.calls.length, 1);
});

test("HDB-362 paridad: boardCards delega al CLI del nucleo compartido con cursor", () => {
  const responder = (args) => {
    const limitIndex = args.indexOf("--limit");
    const limit = limitIndex >= 0 ? Number(args[limitIndex + 1]) : 20;
    const afterIndex = args.indexOf("--after");
    const start = afterIndex >= 0 ? Number(args[afterIndex + 1].split(":")[1]) : 0;
    const ids = ["TASK-1", "TASK-2", "TASK-3"];
    const slice = ids.slice(start, start + limit);
    return {
      status: 0,
      stdout: JSON.stringify({
        items: slice.map((id) => ({
          taskRef: { project: "/proyecto", source: "local", id },
          title: `Title ${id}`,
          status: "To Do",
          assignee: [],
          tags: [],
          milestone: null,
          checklistCounts: { done: 0, total: 0 },
          claimSummary: null,
          eventTime: null,
        })),
        totalVisible: ids.length,
        nextCursor: start + slice.length < ids.length ? `cursor:${start + slice.length}` : null,
        snapshotRevision: "rev-1",
        reanchored: false,
      }),
      stderr: "",
    };
  };
  const mock = createMockTransport(responder);
  const client = new BoardsClient(mock.transport, "/proyecto");

  const first = client.boardCards({ statusId: "To Do" }, { limit: 2 });
  assert.deepEqual(mock.calls[0].args, [
    "task",
    "board-cards",
    "--status-id",
    "To Do",
    "--limit",
    "2",
    "--json",
  ]);
  assert.deepEqual(
    first.items.map((item) => item.taskRef.id),
    ["TASK-1", "TASK-2"],
  );
  assert.equal(first.nextCursor, "cursor:2");

  const second = client.boardCards({ statusId: "To Do" }, { limit: 2, after: first.nextCursor });
  assert.deepEqual(mock.calls[1].args, [
    "task",
    "board-cards",
    "--status-id",
    "To Do",
    "--limit",
    "2",
    "--after",
    "cursor:2",
    "--json",
  ]);
  assert.deepEqual(
    second.items.map((item) => item.taskRef.id),
    ["TASK-3"],
  );
  assert.equal(second.nextCursor, null);

  const invalid = captureError(() => client.boardCards({}, { limit: 0 }));
  assert.equal(invalid.code, "INVALID_INPUT");
  assert.equal(mock.calls.length, 2);
});

test("HDB-362 paridad: iterateBoardCardIds pagina sin materializar el corpus (medido)", async () => {
  const TOTAL = 5000;
  const PAGE = 50;
  const allIds = Array.from({ length: TOTAL }, (_, i) => `TASK-${i + 1}`);
  let maxPageBytes = 0;
  const itemOf = (id) => ({
    taskRef: { project: "/proyecto", source: "local", id },
    title: `Synthetic task ${id} with a reasonably long title`,
    status: "To Do",
    assignee: ["ana"],
    tags: ["backend"],
    milestone: null,
    checklistCounts: { done: 0, total: 0 },
    claimSummary: null,
    eventTime: null,
  });
  const responder = (args) => {
    const limitIndex = args.indexOf("--limit");
    const limit = limitIndex >= 0 ? Number(args[limitIndex + 1]) : PAGE;
    const afterIndex = args.indexOf("--after");
    const start = afterIndex >= 0 ? Number(args[afterIndex + 1].split(":")[1]) : 0;
    const slice = allIds.slice(start, start + limit);
    const document = {
      items: slice.map(itemOf),
      totalVisible: TOTAL,
      nextCursor: start + slice.length < TOTAL ? `cursor:${start + slice.length}` : null,
      snapshotRevision: "rev-big",
      reanchored: false,
    };
    const stdout = JSON.stringify(document);
    maxPageBytes = Math.max(maxPageBytes, stdout.length);
    return { status: 0, stdout, stderr: "" };
  };
  const mock = createAsyncMockTransport(responder);
  const client = new BoardsClient(mock.transport, "/proyecto");
  const corpusBytes = allIds.reduce((acc, id) => acc + JSON.stringify(itemOf(id)).length, 0);

  // Laziness: creating the generator fetches nothing; the first
  // pull fetches exactly one page.
  const iterator = client.iterateBoardCardIds({}, { pageSize: PAGE });
  assert.equal(mock.calls.length, 0);
  const first = await iterator.next();
  assert.equal(first.done, false);
  assert.equal(first.value, "TASK-1");
  assert.equal(mock.calls.length, 1);

  // Full walk counting only (retaining nothing): one fetch per
  // page, same order as the corpus, bounded retained page bytes.
  let count = 1;
  let last = first.value;
  for await (const id of iterator) {
    count += 1;
    last = id;
  }
  assert.equal(count, TOTAL);
  assert.equal(last, `TASK-${TOTAL}`);
  assert.equal(mock.calls.length, TOTAL / PAGE);
  // Measured: one retained page is more than an order of
  // magnitude smaller than the same corpus materialized as a
  // single document, and the walk fetches exactly one page per
  // pull (TOTAL/PAGE calls above).
  assert.ok(
    maxPageBytes * 10 < corpusBytes,
    `page bytes ${maxPageBytes} should stay far below corpus bytes ${corpusBytes}`,
  );
});

test("HDB-362 paridad: iterateHistoryTasks reinicia ante reanchored y sigue el cursor", async () => {
  let calls = 0;
  const responder = (args) => {
    calls += 1;
    const afterIndex = args.indexOf("--after");
    const after = afterIndex >= 0 ? args[afterIndex + 1] : null;
    if (calls === 2) {
      // Mid-walk snapshot change: the core re-anchors and the
      // client contract restarts the traversal.
      return {
        status: 0,
        stdout: JSON.stringify({
          items: [{ taskRef: { project: "/p", source: "local", id: "TASK-9" }, title: "moved", status: "Done" }],
          totalVisible: 3,
          nextCursor: "cursor:1",
          snapshotRevision: "rev-2",
          reanchored: true,
        }),
        stderr: "",
      };
    }
    const pages = {
      null: { ids: ["TASK-1", "TASK-2"], nextCursor: "cursor:2" },
      "cursor:2": { ids: ["TASK-3"], nextCursor: null },
      "cursor:1": { ids: ["TASK-2", "TASK-3"], nextCursor: null },
    };
    const page = pages[String(after)];
    return {
      status: 0,
      stdout: JSON.stringify({
        items: page.ids.map((id) => ({
          taskRef: { project: "/p", source: "local", id },
          title: id,
          status: "Done",
          eventTime: "2026-01-01T00:00:00Z",
        })),
        totalVisible: 3,
        nextCursor: page.nextCursor,
        snapshotRevision: "rev-1",
        reanchored: false,
      }),
      stderr: "",
    };
  };
  const mock = createAsyncMockTransport(responder);
  const client = new BoardsClient(mock.transport, "/proyecto");

  const ids = [];
  for await (const id of client.iterateHistoryTaskIds({ scope: "completed" }, { pageSize: 2 })) {
    ids.push(id);
  }
  // First walk yields TASK-1, TASK-2; the reanchored page restarts
  // the walk, which re-yields from the new snapshot's first page.
  assert.deepEqual(ids.slice(0, 2), ["TASK-1", "TASK-2"]);
  assert.ok(ids.includes("TASK-3"));
  assert.ok(calls >= 3);
  assert.deepEqual(
    mock.calls[0].args.slice(0, 3),
    ["task", "history-tasks", "--scope"],
  );
});
