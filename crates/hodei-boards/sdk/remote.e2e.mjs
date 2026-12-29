// HDB-294 end-to-end harness: a consumer with NO local
// hodei-boards binary operates against a real `serve-team`
// process over loopback TLS, through the installed SDK build.
//
// It spawns serve-team itself (absolute binary path), copies the
// populated compat fixture as the served corpus, mints an
// ephemeral openssl certificate, writes an HDB-287-shaped
// profiles file (digest only, env-backed token) and then drives
// RemoteBoardsClient scenarios:
//
// - AC1: remote read, conditional edit bound to the read
//   revision, and a checked caller retry (reread + fresh
//   revision) after a conflict.
// - AC2: with a stale revision, a non-idempotent append edit is
//   issued exactly once (counting transport), the corpus file is
//   byte-identical afterwards, and retryEditTask refuses it
//   before any request.
// - Negatives: forged credential (REMOTE_UNAUTHENTICATED),
//   pre-aborted signal (CANCELLED before any request), dead
//   server (REMOTE_NETWORK).
//
// Run (serial, after `npm run build` and a debug binary build):
//   HODEI_BOARDS_BIN=/abs/target/debug/hodei-boards \
//     node remote.e2e.mjs
// Exit 0 only when every scenario passes. Synthetic tokens only.

import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  cpSync,
  existsSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

import { BoardsError, CliTransport } from "./dist/client.js";
import {
  NodeRemoteTransport,
  RemoteBoardsClient,
} from "./dist/remote.js";

const sdkDir = dirname(fileURLToPath(import.meta.url));
const repoRoot = join(sdkDir, "..", "..", "..");
const TOKEN = "hdb294-e2e-token-synthetic";
const FORGED = "hdb294-forged-token";

const POLICY = `
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteSource", resource == Boards::BacklogSource::"hrn:hodei:boards:global:acme:BacklogSource/src-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadProject", resource == Boards::Project::"hrn:hodei:boards:global:acme:Project/proj-main");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-1");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"ReadWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-13");
permit(principal == Iam::User::"hrn:hodei:iam:global:acme:User/alice", action == Boards::Action::"WriteWorkItem", resource == Boards::WorkItem::"hrn:hodei:boards:global:acme:WorkItem/TASK-13");
`;

function sha256(text) {
  return createHash("sha256").update(text).digest("hex");
}

function freePort() {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      server.close(() => resolve(port));
    });
  });
}

function resolveBinary() {
  const candidates = [
    process.env.HODEI_BOARDS_BIN,
    join(repoRoot, "target", "debug", "hodei-boards"),
    "/var/mnt/DiscoChino2-fast/cargo-targets/debug/hodei-boards",
  ].filter((candidate) => candidate !== undefined);
  for (const candidate of candidates) {
    if (existsSync(candidate)) {
      return candidate;
    }
  }
  return "hodei-boards";
}

const results = [];
function pass(name) {
  results.push({ name, ok: true });
  console.log(`PASS ${name}`);
}
function fail(name, error) {
  results.push({ name, ok: false, error: String(error) });
  console.log(`FAIL ${name}: ${error instanceof Error ? error.message : error}`);
}

class CountingTransport {
  constructor(inner) {
    this.inner = inner;
    this.puts = 0;
    this.requests = 0;
  }

  async request(req) {
    this.requests += 1;
    if (req.method === "PUT") {
      this.puts += 1;
    }
    return this.inner.request(req);
  }
}

async function expectCode(promise, code) {
  try {
    await promise;
  } catch (error) {
    assert.ok(error instanceof BoardsError, `expected BoardsError, got ${error}`);
    assert.equal(error.code, code, `expected ${code}, got ${error.code}: ${error.message}`);
    return error;
  }
  assert.fail(`expected rejection with ${code}`);
}

async function main() {
  const binary = resolveBinary();
  const version = spawnSync(binary, ["--version"], { encoding: "utf8" });
  assert.equal(version.status, 0, `binary not runnable: ${binary}`);
  console.log(`binary: ${binary} (${version.stdout.trim()})`);

  // Contrast: the local transport without a binary fails typed.
  const local = new CliTransport("/nonexistent/hodei-boards");
  try {
    local.run(["task", "list"], tmpdir());
    assert.fail("expected CLI_NOT_FOUND");
  } catch (error) {
    assert.equal(error.code, "CLI_NOT_FOUND");
  }
  pass("local-without-binary-cli-not-found");

  const root = mkdtempSync(join(tmpdir(), "hdb294-e2e-"));
  let server;
  try {
    const project = join(root, "project");
    cpSync(join(repoRoot, "compat", "fixtures", "hdb16-populated"), project, {
      recursive: true,
    });
    const taskFile = join(project, "backlog", "tasks", "task-1 - Alpha.md");
    assert.ok(existsSync(taskFile), "fixture TASK-1 present");

    const policyPath = join(root, "policy.cedar");
    writeFileSync(policyPath, POLICY);
    const identitiesPath = join(root, "identities.tsv");
    writeFileSync(
      identitiesPath,
      [
        `hrn:hodei:iam:global:acme:User/alice\tacme\tuser\t${sha256(TOKEN)}`,
        `hrn:hodei:iam:global:acme:ServiceAccount/admin\tacme\tadmin\t${sha256("hdb294-admin-synthetic")}`,
        "",
      ].join("\n"),
    );
    const certPath = join(root, "cert.pem");
    const keyPath = join(root, "key.pem");
    const openssl = spawnSync(
      "openssl",
      [
        "req", "-x509", "-newkey", "rsa:2048",
        "-keyout", keyPath, "-out", certPath, "-days", "1", "-nodes",
        "-subj", "/CN=127.0.0.1",
        "-addext", "subjectAltName=IP:127.0.0.1",
        "-addext", "basicConstraints=critical,CA:FALSE",
        "-addext", "keyUsage=critical,digitalSignature,keyEncipherment",
        "-addext", "extendedKeyUsage=serverAuth",
      ],
      { encoding: "utf8" },
    );
    assert.equal(openssl.status, 0, `openssl failed: ${openssl.stderr}`);

    const ca = readFileSync(certPath, "utf8");
    const publicPort = await freePort();
    const adminPort = await freePort();
    const auditPath = join(root, "audit.jsonl");
    server = spawn(
      binary,
      [
        "serve-team",
        "--host", "127.0.0.1", "--port", String(publicPort),
        "--public-host", "127.0.0.1",
        "--admin-host", "127.0.0.1", "--admin-port", String(adminPort),
        "--project", project,
        "--account", "acme", "--source", "src-main",
        "--project-id", "proj-main",
        "--policy", policyPath, "--policy-revision", "hdb294-e2e",
        "--identities", identitiesPath,
        "--tls-cert", certPath, "--tls-key", keyPath,
        "--audit-file", auditPath,
      ],
      { stdio: ["ignore", "pipe", "pipe"] },
    );
    let serverLog = "";
    server.stdout.on("data", (chunk) => { serverLog += chunk; });
    server.stderr.on("data", (chunk) => { serverLog += chunk; });

    // HDB-287-shaped profiles file: digest only, env-backed token.
    const profilesPath = join(root, "remote-profiles.json");
    writeFileSync(
      profilesPath,
      JSON.stringify({
        current: "team-a",
        profiles: [{
          name: "team-a",
          server: `https://127.0.0.1:${publicPort}`,
          account: "acme",
          source: "src-main",
          project_id: "proj-main",
          ca_cert: certPath,
          token_digest: sha256(TOKEN),
          credential: { kind: "env", var: "HDB294_TOKEN" },
        }],
      }),
      {mode: 0o600},
    );

    const counting = new CountingTransport(new NodeRemoteTransport());
    const client = new RemoteBoardsClient({
      profilesPath,
      env: { HDB294_TOKEN: TOKEN },
      transport: counting,
    });

    // Wait for the TLS listener (bounded poll).
    let ready = false;
    for (let attempt = 0; attempt < 100; attempt += 1) {
      if (server.exitCode !== null) {
        break;
      }
      try {
        await client.probe();
        ready = true;
        break;
      } catch {
        await new Promise((resolve) => setTimeout(resolve, 100));
      }
    }
    assert.ok(ready, `serve-team did not become ready:\n${serverLog}`);
    pass("server-ready-profile-client");

    // AC1 read: revision present; hosted list shows TASK-1.
    const first = await client.viewTask("TASK-1");
    assert.equal(first.id, "TASK-1");
    assert.ok(typeof first.revision === "string" && first.revision.length > 0);
    const listed = await client.listTasks();
    assert.ok(JSON.stringify(listed).includes("TASK-1"), "list shows TASK-1");
    pass("ac1-read-revision-and-list");

    // AC1 conditional change bound to the read revision.
    const edited = await client.editTask(
      "TASK-1",
      { status: "In Progress" },
      { expectedRevision: first.revision },
    );
    assert.notEqual(edited.revision, first.revision);
    const reread = await client.viewTask("TASK-1");
    assert.equal(reread.status, "In Progress");
    assert.equal(reread.revision, edited.revision);
    pass("ac1-conditional-edit");

    // AC1 checked retry: a racing edit moves the revision; the
    // stale attempt conflicts once; caller rereads and retries
    // with the fresh revision, succeeding.
    const seen = await client.viewTask("TASK-1");
    const racing = await client.editTask(
      "TASK-1",
      { status: "To Do" },
      { expectedRevision: seen.revision },
    );
    const putsBeforeStale = counting.puts;
    const staleError = await expectCode(
      client.editTask(
        "TASK-1",
        { status: "In Progress" },
        { expectedRevision: seen.revision },
      ),
      "REMOTE_CONFLICT",
    );
    assert.equal(staleError.currentRevision, racing.revision);
    assert.equal(counting.puts - putsBeforeStale, 1, "stale edit issued one PUT");
    pass("ac1-conflict-single-put");

    const fresh = await client.viewTask("TASK-1");
    const retried = await client.editTask(
      "TASK-1",
      { status: "In Progress" },
      { expectedRevision: fresh.revision },
    );
    assert.equal((await client.viewTask("TASK-1")).revision, retried.revision);
    pass("ac1-caller-retry-after-reread");

    // AC2 strict: a stale NON-idempotent append conflicts after
    // exactly one PUT; the corpus file stays byte-identical and
    // the appended text never lands. retryEditTask refuses the
    // same edit before issuing anything.
    const beforeAppend = await client.viewTask("TASK-1");
    const bump = await client.editTask(
      "TASK-1",
      { status: "To Do" },
      { expectedRevision: beforeAppend.revision },
    );
    const hashBefore = sha256(readFileSync(taskFile, "utf8"));
    const putsBeforeAppend = counting.puts;
    const appendError = await expectCode(
      client.editTask(
        "TASK-1",
        { commentsAppend: ["dup-comment-hdb294"], commentAuthor: "agent-1" },
        { expectedRevision: beforeAppend.revision },
      ),
      "REMOTE_CONFLICT",
    );
    assert.equal(appendError.nonIdempotent, true);
    assert.equal(appendError.retriable, false);
    assert.equal(appendError.currentRevision, bump.revision);
    assert.equal(counting.puts - putsBeforeAppend, 1, "append issued one PUT");
    const hashAfter = sha256(readFileSync(taskFile, "utf8"));
    assert.equal(hashAfter, hashBefore, "corpus untouched by stale append");
    assert.ok(
      !readFileSync(taskFile, "utf8").includes("dup-comment-hdb294"),
      "appended comment must not land",
    );
    pass("ac2-stale-append-single-put-corpus-untouched");

    const putsBeforeRefusal = counting.puts;
    const refused = await expectCode(
      client.retryEditTask("TASK-1", {
        commentsAppend: ["dup-comment-hdb294"],
        commentAuthor: "agent-1",
      }),
      "REMOTE_CONFLICT",
    );
    assert.equal(refused.nonIdempotent, true);
    assert.equal(counting.puts, putsBeforeRefusal, "refusal issued no PUT");
    pass("ac2-retry-helper-refuses-non-idempotent");

    // Negatives: forged credential, pre-aborted cancellation,
    // and a dead server each fail with their typed code.
    const forged = new RemoteBoardsClient({
      server: `https://127.0.0.1:${publicPort}`,
      account: "acme",
      source: "src-main",
      projectId: "proj-main",
      token: FORGED,
      ca,
      env: {},
    });
    const forgedError = await expectCode(forged.probe(), "REMOTE_UNAUTHENTICATED");
    assert.ok(!forgedError.message.includes(FORGED));
    pass("negative-forged-credential");

    const controller = new AbortController();
    controller.abort();
    const requestsBefore = counting.requests;
    await expectCode(
      client.viewTask("TASK-1", { signal: controller.signal }),
      "CANCELLED",
    );
    assert.equal(counting.requests, requestsBefore, "cancelled call sent nothing");
    pass("negative-pre-aborted-cancelled");

    const deadPort = await freePort();
    const dead = new RemoteBoardsClient({
      server: `https://127.0.0.1:${deadPort}`,
      account: "acme",
      source: "src-main",
      projectId: "proj-main",
      token: TOKEN,
      ca,
      env: {},
      timeoutMs: 3000,
    });
    await expectCode(dead.probe(), "REMOTE_NETWORK");
    pass("negative-dead-server");
  } catch (error) {
    fail("e2e-main", error);
  } finally {
    if (server !== undefined && server.exitCode === null) {
      server.kill("SIGTERM");
      await new Promise((resolve) => setTimeout(resolve, 300));
      if (server.exitCode === null) {
        server.kill("SIGKILL");
      }
    }
    if (process.env.HDB294_KEEP !== "1") {
      rmSync(root, { recursive: true, force: true });
    } else {
      console.log(`kept temp root: ${root}`);
    }
  }

  const failed = results.filter((result) => !result.ok);
  console.log(`SUMMARY pass=${results.length - failed.length} fail=${failed.length}`);
  if (failed.length > 0) {
    process.exit(1);
  }
}

await main();
