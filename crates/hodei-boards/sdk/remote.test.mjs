// HDB-294 unit tests for the remote (team) transport: profile and
// token resolution mirroring HDB-287, REMOTE_* error mapping,
// AbortSignal cancellation (pre-flight and in flight), and the
// AC2 strictness rule — a stale conditional edit issues exactly
// one PUT and surfaces REMOTE_CONFLICT with the current revision,
// never an automatic retry. The live serve-team journey lives in
// remote.e2e.mjs (not part of this suite).

import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";

import {
  BoardsClient,
  BoardsError,
  CliTransport,
} from "./dist/client.js";
import {
  RemoteBoardsClient,
  fetchRemoteDiscovery,
  isNonIdempotentEdit,
  loadRemoteProfiles,
  parseRemoteDiscovery,
  parseRemoteServer,
  remoteTaskRevision,
  resolveRemoteToken,
  selectRemoteProfile,
} from "./dist/remote.js";

const TOKEN = "test-token-remote-1";

function respond(status, body, headers = {}) {
  return {
    status,
    headers: { "x-hodei-boards-protocol": "1", ...headers },
    body: typeof body === "string" ? body : JSON.stringify(body),
  };
}

function createFakeTransport(responder) {
  const requests = [];
  return {
    requests,
    transport: {
      async request(req) {
        requests.push(req);
        return responder(req, requests);
      },
    },
    count(method, pathPrefix) {
      return requests.filter(
        (req) => req.method === method && req.url.includes(pathPrefix),
      ).length;
    },
  };
}

function makeClient(fake, extra = {}) {
  return new RemoteBoardsClient({
    server: "https://127.0.0.1:6420",
    account: "acme",
    source: "src-main",
    projectId: "proj-main",
    token: TOKEN,
    env: {},
    transport: fake.transport,
    ...extra,
  });
}

async function captureAsyncError(promise) {
  try {
    await promise;
  } catch (error) {
    return error;
  }
  assert.fail("expected the operation to reject");
}

function captureSyncError(fn) {
  try {
    fn();
  } catch (error) {
    return error;
  }
  assert.fail("expected the function to throw");
}

test("parseRemoteServer mirrors the Rust fail-closed URL rules", () => {
  const ok = parseRemoteServer("https://127.0.0.1:6420");
  assert.equal(ok.base, "https://127.0.0.1:6420");
  assert.equal(ok.port, 6420);
  assert.equal(parseRemoteServer("http://localhost:8080").scheme, "http");
  for (const bad of [
    "http://example.com:8080",
    "https://user@127.0.0.1:6420",
    "https://127.0.0.1:6420/path",
    "https://127.0.0.1:99999",
    "ftp://127.0.0.1:21",
    "127.0.0.1:6420",
  ]) {
    const error = captureSyncError(() => parseRemoteServer(bad));
    assert.ok(error instanceof BoardsError, bad);
    assert.equal(error.code, "REMOTE_INVALID_PROFILE", bad);
  }
});

test("resolveRemoteToken mirrors HDB-287 precedence and remedies", () => {
  const envProfile = {
    name: "p1",
    credential: { kind: "env", var: "MY_TOKEN" },
  };
  assert.equal(resolveRemoteToken(envProfile, { MY_TOKEN: "abc" }), "abc");
  const missing = captureSyncError(() =>
    resolveRemoteToken(envProfile, {}),
  );
  assert.equal(missing.code, "REMOTE_CREDENTIAL_REQUIRED");
  assert.match(missing.message, /MY_TOKEN/);

  const storeProfile = { name: "p2", credential: { kind: "store" } };
  assert.equal(
    resolveRemoteToken(storeProfile, { HODEI_BOARDS_REMOTE_TOKEN: "ovr" }),
    "ovr",
  );
  const storeMissing = captureSyncError(() =>
    resolveRemoteToken(storeProfile, {}),
  );
  assert.equal(storeMissing.code, "REMOTE_CREDENTIAL_REQUIRED");
  assert.match(storeMissing.message, /HODEI_BOARDS_REMOTE_TOKEN/);
});

test("loadRemoteProfiles: missing is empty, credential keys fail closed", () => {
  const dir = mkdtempSync(join(tmpdir(), "hdb294-profiles-"));
  try {
    const missingPath = join(dir, "absent.json");
    assert.deepEqual(loadRemoteProfiles(missingPath), {
      current: null,
      profiles: [],
    });

    const good = {
      name: "team-a",
      server: "https://127.0.0.1:6420",
      account: "acme",
      source: "src-main",
      project_id: "proj-main",
      token_digest: "a".repeat(64),
      credential: { kind: "env", var: "MY_TOKEN" },
    };
    const goodPath = join(dir, "good.json");
    writeFileSync(
      goodPath,
      JSON.stringify({ current: "team-a", profiles: [good] }),
    );
    const file = loadRemoteProfiles(goodPath);
    assert.equal(selectRemoteProfile(file).name, "team-a");
    const absent = captureSyncError(() => selectRemoteProfile(file, "nope"));
    assert.equal(absent.code, "REMOTE_NO_PROFILE");

    const badPath = join(dir, "bad.json");
    writeFileSync(
      badPath,
      JSON.stringify({
        current: "team-a",
        profiles: [{ ...good, token: "must-never-be-stored" }],
      }),
    );
    const bad = captureSyncError(() => loadRemoteProfiles(badPath));
    assert.equal(bad.code, "REMOTE_INVALID_PROFILE");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("viewTask probes, sends auth+protocol headers and returns the revision", async () => {
  const fake = createFakeTransport((req) => {
    if (req.url.includes("/projects/")) {
      return respond(200, {});
    }
    return respond(200, { id: "TASK-1", title: "Alpha", revision: "rev-1" });
  });
  const client = makeClient(fake);
  const task = await client.viewTask("TASK-1");
  assert.equal(task.revision, "rev-1");
  assert.equal(remoteTaskRevision(task), "rev-1");
  assert.equal(fake.count("GET", "/projects/acme/proj-main"), 1);
  const viewReq = fake.requests.find((req) => req.url.includes("/api/tasks/"));
  assert.equal(viewReq.headers.authorization, `Bearer ${TOKEN}`);
  assert.equal(viewReq.headers["x-hodei-boards-protocol"], "1");
});

test("listTasks and createTask succeed over the fake transport", async () => {
  const fake = createFakeTransport((req) => {
    if (req.url.includes("/projects/")) {
      return respond(200, {});
    }
    if (req.method === "POST") {
      return respond(201, { id: "TASK-13", revision: "rev-new" });
    }
    return respond(200, [{ id: "TASK-1" }]);
  });
  const client = makeClient(fake);
  assert.deepEqual(await client.listTasks(), [{ id: "TASK-1" }]);
  const created = await client.createTask({ title: "Remote task" });
  assert.equal(created.id, "TASK-13");
  assert.equal(created.revision, "rev-new");
  assert.equal(fake.count("POST", "/api/tasks"), 1);
});

test("editTask sends exactly one conditional PUT on success", async () => {
  const fake = createFakeTransport((req) => {
    if (req.url.includes("/projects/")) {
      return respond(200, {});
    }
    const body = JSON.parse(req.body);
    assert.equal(body.expectedRevision, "rev-1");
    return respond(200, { id: "TASK-1", revision: "rev-2", status: body.status });
  });
  const client = makeClient(fake);
  const updated = await client.editTask(
    "TASK-1",
    { status: "In Progress" },
    { expectedRevision: "rev-1" },
  );
  assert.equal(updated.revision, "rev-2");
  assert.equal(fake.count("PUT", "/api/tasks/"), 1);
});

test("editTask without expectedRevision refuses before any request", async () => {
  const fake = createFakeTransport(() => respond(200, {}));
  const client = makeClient(fake);
  const error = await captureAsyncError(
    client.editTask("TASK-1", { status: "In Progress" }),
  );
  assert.equal(error.code, "REMOTE_INVALID_INPUT");
  assert.equal(fake.requests.length, 0);
});

// AC2 (unit): a stale revision surfaces REMOTE_CONFLICT with the
// current revision after exactly one PUT — the SDK never retries
// the mutation, idempotent or not.
for (const [label, edit, nonIdempotent] of [
  ["idempotent field set", { status: "Done" }, false],
  [
    "non-idempotent comment append",
    { commentsAppend: ["hello"], commentAuthor: "agent-1" },
    true,
  ],
]) {
  test(`stale edit (${label}) conflicts with one PUT and no retry`, async () => {
    const fake = createFakeTransport((req) => {
      if (req.url.includes("/projects/")) {
        return respond(200, {});
      }
      if (req.method === "PUT") {
        return respond(409, { error: "stale", code: "TASK_CHANGED" });
      }
      return respond(200, { id: "TASK-1", revision: "rev-current" });
    });
    const client = makeClient(fake);
    const error = await captureAsyncError(
      client.editTask("TASK-1", edit, { expectedRevision: "rev-stale" }),
    );
    assert.ok(error instanceof BoardsError);
    assert.equal(error.code, "REMOTE_CONFLICT");
    assert.equal(error.currentRevision, "rev-current");
    assert.equal(error.expectedRevision, "rev-stale");
    assert.equal(error.taskId, "TASK-1");
    assert.equal(error.httpStatus, 409);
    assert.equal(error.retriable, false);
    assert.equal(error.nonIdempotent, nonIdempotent);
    assert.equal(fake.count("PUT", "/api/tasks/"), 1);
    assert.equal(isNonIdempotentEdit(edit), nonIdempotent);
  });
}

test("retryEditTask rereads and retries only idempotent edits", async () => {
  let revision = "rev-1";
  let raced = false;
  const fake = createFakeTransport((req) => {
    if (req.url.includes("/projects/")) {
      return respond(200, {});
    }
    if (req.method === "PUT") {
      const body = JSON.parse(req.body);
      if (!raced) {
        raced = true;
        revision = "rev-2";
      }
      if (body.expectedRevision !== revision) {
        return respond(409, { error: "stale", code: "TASK_CHANGED" });
      }
      return respond(200, { id: "TASK-1", revision: "rev-3" });
    }
    return respond(200, { id: "TASK-1", revision });
  });
  const client = makeClient(fake);
  const updated = await client.retryEditTask("TASK-1", { status: "Done" });
  assert.equal(updated.revision, "rev-3");
  assert.equal(fake.count("PUT", "/api/tasks/"), 2);
});

test("retryEditTask refuses non-idempotent edits before any request", async () => {
  const fake = createFakeTransport(() => respond(200, {}));
  const client = makeClient(fake);
  const error = await captureAsyncError(
    client.retryEditTask("TASK-1", { commentsAppend: ["dup"] }),
  );
  assert.equal(error.code, "REMOTE_CONFLICT");
  assert.equal(error.nonIdempotent, true);
  assert.equal(error.retriable, false);
  assert.equal(fake.requests.length, 0);
});

test("pre-aborted signal rejects CANCELLED before any request", async () => {
  const fake = createFakeTransport(() => respond(200, {}));
  const client = makeClient(fake);
  const controller = new AbortController();
  controller.abort();
  const error = await captureAsyncError(
    client.viewTask("TASK-1", { signal: controller.signal }),
  );
  assert.ok(error instanceof BoardsError);
  assert.equal(error.code, "CANCELLED");
  assert.equal(fake.requests.length, 0);
});

test("abort in flight rejects CANCELLED, distinct from server errors", async () => {
  const transport = {
    request(req) {
      return new Promise((_resolve, reject) => {
        req.signal.addEventListener(
          "abort",
          () => {
            const aborted = new Error("aborted");
            aborted.name = "AbortError";
            reject(aborted);
          },
          { once: true },
        );
      });
    },
  };
  const client = makeClient({ transport });
  const controller = new AbortController();
  const pending = client.viewTask("TASK-1", { signal: controller.signal });
  controller.abort();
  const error = await captureAsyncError(pending);
  assert.equal(error.code, "CANCELLED");
});

test("HTTP statuses map onto REMOTE_* and server text never leaks the token", async () => {
  const cases = [
    [401, "REMOTE_UNAUTHENTICATED"],
    [403, "REMOTE_FORBIDDEN"],
    [404, "REMOTE_NOT_FOUND"],
    [500, "REMOTE_SERVER_ERROR"],
  ];
  for (const [status, expectedCode] of cases) {
    const fake = createFakeTransport((req) => {
      if (req.url.includes("/projects/")) {
        return respond(status, `boom ${TOKEN} exploded`);
      }
      return respond(200, {});
    });
    const client = makeClient(fake);
    const error = await captureAsyncError(client.probe());
    assert.equal(error.code, expectedCode, `status ${status}`);
    assert.equal(error.httpStatus, status);
    assert.ok(!error.message.includes(TOKEN), `token leaked for ${status}`);
  }
});

test("unsupported protocol header fails REMOTE_PROTOCOL_INCOMPATIBLE", async () => {
  const fake = createFakeTransport(() => ({
    status: 200,
    headers: { "x-hodei-boards-protocol": "99" },
    body: "{}",
  }));
  const client = makeClient(fake);
  const error = await captureAsyncError(client.probe());
  assert.equal(error.code, "REMOTE_PROTOCOL_INCOMPATIBLE");
});

test("local transport honours pre-aborted signals with CANCELLED", () => {
  const controller = new AbortController();
  controller.abort();
  const transport = new CliTransport("/nonexistent/hodei-boards");
  const direct = captureSyncError(() =>
    transport.run(["task", "list"], "/tmp", { signal: controller.signal }),
  );
  assert.equal(direct.code, "CANCELLED");

  let calls = 0;
  const counting = {
    run() {
      calls += 1;
      return { status: 0, stdout: "{}", stderr: "" };
    },
  };
  const client = new BoardsClient(counting, "/proyecto");
  const viaClient = captureSyncError(() =>
    client.nextPreview({ signal: controller.signal }),
  );
  assert.equal(viaClient.code, "CANCELLED");
  assert.equal(calls, 0);
});

test("token with whitespace is refused as REMOTE_INVALID_INPUT", async () => {
  const fake = createFakeTransport(() => respond(200, {}));
  const client = makeClient(fake, { token: "bad token" });
  const error = await captureAsyncError(client.probe());
  assert.equal(error.code, "REMOTE_INVALID_INPUT");
  assert.equal(fake.requests.length, 0);
});

const ANON_DISCOVERY = {
  kind: "hodei-boards-discovery",
  schemaVersion: 1,
  protocolVersion: 1,
  authenticated: false,
  spaces: [],
  api: { protocol: 1, routes: [] },
  sync: { contract: "team-server-http", operations: [] },
  mcp: { transport: "streamable-http", path: "/mcp/{account}/{project}" },
};

test("parseRemoteDiscovery rejects unauthenticated enumeration and future versions", () => {
  const enumerated = captureSyncError(() =>
    parseRemoteDiscovery(
      JSON.stringify({
        ...ANON_DISCOVERY,
        spaces: [{ account: "acme", project: "proj-main", source: "src-main" }],
      }),
    ),
  );
  assert.equal(enumerated.code, "REMOTE_SERVER_ERROR");
  assert.match(enumerated.message, /must not enumerate/);

  const futureProtocol = captureSyncError(() =>
    parseRemoteDiscovery(JSON.stringify({ ...ANON_DISCOVERY, protocolVersion: 99 })),
  );
  assert.equal(futureProtocol.code, "REMOTE_PROTOCOL_INCOMPATIBLE");

  const futureSchema = captureSyncError(() =>
    parseRemoteDiscovery(JSON.stringify({ ...ANON_DISCOVERY, schemaVersion: 99 })),
  );
  assert.equal(futureSchema.code, "REMOTE_PROTOCOL_INCOMPATIBLE");

  const document = parseRemoteDiscovery(JSON.stringify(ANON_DISCOVERY));
  assert.equal(document.authenticated, false);
  assert.deepEqual(document.spaces, []);
});

test("anonymous discovery fetch sends no credential; authenticated sends it once", async () => {
  const fake = createFakeTransport((req) => {
    if (req.headers.authorization !== undefined) {
      return respond(200, {
        ...ANON_DISCOVERY,
        authenticated: true,
        spaces: [{ account: "acme", project: "proj-main", source: "src-main" }],
      });
    }
    return respond(200, ANON_DISCOVERY);
  });
  const anonymous = await fetchRemoteDiscovery({
    server: "https://127.0.0.1:6420",
    transport: fake.transport,
  });
  assert.equal(anonymous.kind, "document");
  assert.equal(anonymous.document.authenticated, false);
  assert.deepEqual(anonymous.document.spaces, []);
  assert.equal(fake.requests[0].headers.authorization, undefined);
  assert.ok(fake.requests[0].url.includes("/.well-known/hodei-boards"));

  const authenticated = await fetchRemoteDiscovery({
    server: "https://127.0.0.1:6420",
    token: TOKEN,
    transport: fake.transport,
  });
  assert.equal(authenticated.kind, "document");
  assert.equal(authenticated.document.authenticated, true);
  assert.deepEqual(authenticated.document.spaces, [
    { account: "acme", project: "proj-main", source: "src-main" },
  ]);
  assert.equal(fake.requests[1].headers.authorization, `Bearer ${TOKEN}`);
});

test("discovery fetch reports legacy servers; client discover authenticates", async () => {
  const legacyFake = createFakeTransport(() => respond(404, "not found"));
  const legacy = await fetchRemoteDiscovery({
    server: "https://127.0.0.1:6420",
    transport: legacyFake.transport,
  });
  assert.deepEqual(legacy, { kind: "legacy" });

  const legacyClient = makeClient(legacyFake);
  assert.deepEqual(await legacyClient.discover(), { kind: "legacy" });

  const fake = createFakeTransport((req) => {
    assert.equal(req.headers.authorization, `Bearer ${TOKEN}`);
    return respond(200, {
      ...ANON_DISCOVERY,
      authenticated: true,
      spaces: [{ account: "acme", project: "proj-main", source: "src-main" }],
    });
  });
  const outcome = await makeClient(fake).discover();
  assert.equal(outcome.kind, "document");
  assert.equal(outcome.document.spaces[0].project, "proj-main");
});

test("loadRemoteProfiles carries the superseded previous profile when present", () => {
  const dir = mkdtempSync(join(tmpdir(), "hdb387-profiles-"));
  try {
    const profile = {
      name: "team-a",
      server: "https://127.0.0.1:6421",
      account: "acme",
      source: "src-main",
      project_id: "proj-main",
      token_digest: "b".repeat(64),
      credential: { kind: "store" },
    };
    const previous = { ...profile, server: "https://127.0.0.1:6420", token_digest: "a".repeat(64) };
    const path = join(dir, "profiles.json");
    writeFileSync(
      path,
      JSON.stringify({ current: "team-a", profiles: [profile], previous }),
    );
    const file = loadRemoteProfiles(path);
    assert.equal(file.previous.server, "https://127.0.0.1:6420");
    // Previous is recoverable data, never an implicit selection.
    assert.equal(selectRemoteProfile(file).server, "https://127.0.0.1:6421");
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
