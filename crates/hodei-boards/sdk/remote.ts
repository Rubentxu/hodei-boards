// Remote (team) transport for the generated Boards contracts
// (HDB-294 / KUBE-24), built on the HDB-287 Rust remote contract:
// the same user profiles (server + account + source + project,
// SHA-256 token digest only in the file, token in the system
// secret store or in the environment variable the profile names),
// the same hosted/gated-browser HTTP surface that `serve-team`
// serves on one TLS listener, the same protocol header and the
// same typed REMOTE_* codes. The local CLI transport in client.ts
// is untouched: this file is an additive async sibling for
// consumers that have no local binary.
//
// Cancellation: every operation accepts an AbortSignal. A signal
// aborted before the call starts rejects the pre-flight check; a
// signal aborted in flight destroys the HTTP request. Both paths
// surface as BoardsError with code CANCELLED, distinguishable from
// every server refusal.
//
// Retries: a single-attempt edit NEVER retries a mutation. When
// the server answers 409 TASK_CHANGED the SDK re-reads the record
// (a read, not a write) and throws REMOTE_CONFLICT carrying the
// current revision, leaving the retry to the caller. The only
// retry helper, retryEditTask, is explicit opt-in, rereads before
// every attempt, and refuses edits classified non-idempotent
// (comment/evidence/acceptance appends): replaying those after a
// conflict would duplicate the mutation. See AC2 in the tests.

import { readFileSync } from "node:fs";
import { request as httpRequest } from "node:http";
import { request as httpsRequest } from "node:https";
import { TextEncoder } from "node:util";

import {
  BOARDS_CANCELLED_CODE,
  BoardsAbortSignal,
  BoardsError,
  redactSensitiveText,
  throwIfAborted,
} from "./client.js";
import type { ChangeEditInput } from "./generated/boards.js";

/** Protocol version this client speaks (mirrors the Rust client). */
export const REMOTE_PROTOCOL_VERSION = 1;

/** Header carrying the protocol version in both directions. */
export const REMOTE_PROTOCOL_HEADER = "x-hodei-boards-protocol";

/** Path of the versioned discovery document (HDB-387). It answers
 * without credentials and enumerates no private space; with a
 * credential it names only the spaces the caller is authorized
 * for. A 404/401/403/405 answer means a legacy server whose
 * explicit login probe remains the contract. */
export const REMOTE_DISCOVERY_PATH = "/.well-known/hodei-boards";

/** Discovery schema version this client reads. */
export const REMOTE_DISCOVERY_SCHEMA_VERSION = 1;

/** `kind` value of a hodei-boards discovery document. */
export const REMOTE_DISCOVERY_KIND = "hodei-boards-discovery";

/** Hard cap on one server response, mirroring the Rust client. */
export const MAX_REMOTE_RESPONSE_BYTES = 64 * 1024 * 1024;

/** Default per-request timeout when the caller does not set one. */
export const DEFAULT_REMOTE_TIMEOUT_MS = 15_000;

/** Stable REMOTE_* codes, mirroring RemoteError in the Rust CLI. */
export const REMOTE_ERROR_CODES: ReadonlyArray<string> = [
  "REMOTE_NO_PROFILE",
  "REMOTE_INVALID_PROFILE",
  "REMOTE_INVALID_INPUT",
  "REMOTE_CREDENTIAL_REQUIRED",
  "REMOTE_CREDENTIAL_STORE_UNAVAILABLE",
  "REMOTE_NETWORK",
  "REMOTE_TLS",
  "REMOTE_UNAUTHENTICATED",
  "REMOTE_FORBIDDEN",
  "REMOTE_NOT_FOUND",
  "REMOTE_CONFLICT",
  "REMOTE_SERVER_ERROR",
  "REMOTE_PROTOCOL_INCOMPATIBLE",
  "REMOTE_DESTINATION_MISMATCH",
];

/** Where a profile token comes from at runtime. Neither form is
 * ever stored with the token itself (same shapes as Rust). */
export type RemoteCredentialRef =
  | { kind: "store" }
  | { kind: "env"; var: string };

/** One user remote profile as persisted by the Rust CLI login.
 * Only the token digest is present; never a raw token. */
export interface RemoteProfile {
  name: string;
  server: string;
  account: string;
  source: string;
  project_id: string;
  ca_cert?: string;
  token_digest: string;
  credential: RemoteCredentialRef;
}

/** On-disk profiles document (selection plus profiles). The
 * optional `previous` is the profile superseded by the last
 * replacement under its name (HDB-387), kept recoverable by the
 * Rust CLI's `remote restore-previous`; it is never selected
 * implicitly. Files written before it existed omit the field. */
export interface RemoteProfilesFile {
  current: string | null;
  profiles: RemoteProfile[];
  previous?: RemoteProfile | null;
}

/** Parsed and validated server base (scheme://authority). */
export interface RemoteServerAddress {
  scheme: string;
  host: string;
  port: number;
  authority: string;
  base: string;
}

const SEGMENT_PATTERN = /^[A-Za-z0-9._-]+$/;

function remoteFail(
  code: string,
  message: string,
  details?: ConstructorParameters<typeof BoardsError>[3],
): BoardsError {
  return new BoardsError(code, redactSensitiveText(message), [], details);
}

function cancelledError(message: string): BoardsError {
  return new BoardsError(BOARDS_CANCELLED_CODE, message);
}

function validateSegment(value: string, what: string): void {
  if (
    value.length === 0 ||
    value === "." ||
    value === ".." ||
    value.length > 128 ||
    !SEGMENT_PATTERN.test(value)
  ) {
    throw remoteFail(
      "REMOTE_INVALID_PROFILE",
      `${what} ${JSON.stringify(value)} must be a single safe segment`,
    );
  }
}

function isLoopbackHost(host: string): boolean {
  const bare = host.startsWith("[") && host.endsWith("]")
    ? host.slice(1, -1)
    : host;
  return (
    bare === "localhost" ||
    bare === "::1" ||
    /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(bare)
  );
}

/**
 * Parses a server base URL with the same fail-closed rules as the
 * Rust client: `scheme://host[:port]` with no userinfo, path,
 * query or fragment; plain HTTP is loopback-only because bearer
 * tokens must not cross cleartext.
 */
export function parseRemoteServer(raw: string): RemoteServerAddress {
  const invalid = (why: string): BoardsError =>
    remoteFail(
      "REMOTE_INVALID_PROFILE",
      `server ${JSON.stringify(raw)} is invalid: ${why}`,
    );
  const splitAt = raw.indexOf("://");
  if (splitAt < 0) {
    throw invalid("expected scheme://host[:port]");
  }
  const scheme = raw.slice(0, splitAt).toLowerCase();
  if (scheme !== "https" && scheme !== "http") {
    throw invalid("scheme must be https (http is loopback-only)");
  }
  const authority = raw.slice(splitAt + 3);
  if (
    authority.length === 0 ||
    authority.includes("/") ||
    authority.includes("?") ||
    authority.includes("#") ||
    authority.includes("@") ||
    /\s/.test(authority)
  ) {
    throw invalid(
      "expected a bare authority without userinfo, path, query or fragment",
    );
  }
  let host: string;
  let port: number;
  let explicitPort = false;
  if (authority.startsWith("[")) {
    const close = authority.indexOf("]");
    if (close < 0) {
      throw invalid("unterminated IPv6 host");
    }
    host = authority.slice(0, close + 1);
    const rest = authority.slice(close + 1);
    if (rest.length > 0) {
      if (!rest.startsWith(":")) {
        throw invalid("unexpected suffix after host");
      }
      explicitPort = true;
      port = Number(rest.slice(1));
    } else {
      port = scheme === "https" ? 443 : 80;
    }
  } else {
    const colon = authority.lastIndexOf(":");
    if (colon >= 0) {
      host = authority.slice(0, colon);
      explicitPort = true;
      port = Number(authority.slice(colon + 1));
    } else {
      host = authority;
      port = scheme === "https" ? 443 : 80;
    }
  }
  if (
    host.length === 0 ||
    !Number.isInteger(port) ||
    port < 1 ||
    port > 65535 ||
    !/^[A-Za-z0-9.\-[\]]+$/.test(host)
  ) {
    throw invalid("host or port is not valid");
  }
  if (scheme === "http" && !isLoopbackHost(host)) {
    throw invalid("plain http is loopback-only; use https for remote servers");
  }
  return {
    scheme,
    host,
    port,
    authority: explicitPort ? `${host}:${port}` : authority,
    base: `${scheme}://${explicitPort ? `${host}:${port}` : authority}`,
  };
}

const FORBIDDEN_PROFILE_KEYS: ReadonlyArray<string> = [
  "token",
  "password",
  "passwd",
  "api_key",
  "apikey",
  "secret",
  "authorization",
  "bearer",
  "access_token",
];

function rejectCredentialKeys(value: unknown): void {
  if (Array.isArray(value)) {
    for (const item of value) {
      rejectCredentialKeys(item);
    }
    return;
  }
  if (value !== null && typeof value === "object") {
    for (const key of Object.keys(value)) {
      if (FORBIDDEN_PROFILE_KEYS.includes(key.toLowerCase())) {
        throw remoteFail(
          "REMOTE_INVALID_PROFILE",
          `credential key ${JSON.stringify(key)} must not be stored in the ` +
            `profiles file; credentials come from the system secret store ` +
            `or the environment`,
        );
      }
      rejectCredentialKeys((value as Record<string, unknown>)[key]);
    }
  }
}

function validateProfile(profile: RemoteProfile): void {
  validateSegment(profile.name, "profile name");
  parseRemoteServer(profile.server);
  validateSegment(profile.account, "account");
  validateSegment(profile.source, "source");
  validateSegment(profile.project_id, "project");
  if (!/^[0-9a-f]{64}$/.test(profile.token_digest ?? "")) {
    throw remoteFail(
      "REMOTE_INVALID_PROFILE",
      `profile ${profile.name} token digest must be 64 lowercase hex characters`,
    );
  }
  if (profile.credential?.kind === "env") {
    const varName = profile.credential.var;
    if (!/^[A-Za-z0-9_]+$/.test(varName)) {
      throw remoteFail(
        "REMOTE_INVALID_PROFILE",
        `profile ${profile.name} names an invalid token environment variable`,
      );
    }
  } else if (profile.credential?.kind !== "store") {
    throw remoteFail(
      "REMOTE_INVALID_PROFILE",
      `profile ${profile.name} has an unknown credential kind`,
    );
  }
}

/**
 * Loads a profiles file with the Rust fail-closed rules: a missing
 * file is an empty selection; malformed JSON, credential-bearing
 * keys or invalid profiles fail typed and never fall back locally.
 */
export function loadRemoteProfiles(path: string): RemoteProfilesFile {
  let text: string;
  try {
    text = readFileSync(path, "utf8");
  } catch (error) {
    const code = (error as { code?: string }).code;
    if (code === "ENOENT") {
      return { current: null, profiles: [] };
    }
    throw remoteFail(
      "REMOTE_INVALID_PROFILE",
      `cannot read profiles file ${path}: ${redactSensitiveText(String(error))}`,
    );
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(text) as unknown;
  } catch {
    throw remoteFail(
      "REMOTE_INVALID_PROFILE",
      `profiles file ${path} is not valid JSON`,
    );
  }
  rejectCredentialKeys(parsed);
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw remoteFail(
      "REMOTE_INVALID_PROFILE",
      `profiles file ${path} must contain a JSON object`,
    );
  }
  const record = parsed as Record<string, unknown>;
  const profiles = (record.profiles ?? []) as RemoteProfile[];
  if (!Array.isArray(profiles)) {
    throw remoteFail(
      "REMOTE_INVALID_PROFILE",
      `profiles file ${path} has a non-array profiles field`,
    );
  }
  const names = new Set<string>();
  for (const profile of profiles) {
    validateProfile(profile);
    if (names.has(profile.name)) {
      throw remoteFail(
        "REMOTE_INVALID_PROFILE",
        `duplicate profile name ${profile.name}`,
      );
    }
    names.add(profile.name);
  }
  const current =
    typeof record.current === "string" ? record.current : null;
  if (current !== null && !names.has(current)) {
    throw remoteFail(
      "REMOTE_INVALID_PROFILE",
      `selected profile ${current} is not configured`,
    );
  }
  let previous: RemoteProfile | undefined;
  if (record.previous !== undefined && record.previous !== null) {
    previous = record.previous as RemoteProfile;
    validateProfile(previous);
  }
  return previous === undefined
    ? { current, profiles }
    : { current, profiles, previous };
}

/** Picks the named or currently selected profile; absence is typed. */
export function selectRemoteProfile(
  file: RemoteProfilesFile,
  named?: string,
): RemoteProfile {
  if (named !== undefined) {
    const found = file.profiles.find((profile) => profile.name === named);
    if (found === undefined) {
      throw remoteFail(
        "REMOTE_NO_PROFILE",
        `profile ${named} is not configured`,
      );
    }
    return found;
  }
  const selected =
    file.current === null
      ? undefined
      : file.profiles.find((profile) => profile.name === file.current);
  if (selected === undefined) {
    throw remoteFail(
      "REMOTE_NO_PROFILE",
      "no remote profile selected; log in with the hodei-boards CLI " +
        "('remote login') or pass an explicit profile",
    );
  }
  return selected;
}

/** One space named by an authenticated discovery document: the
 * served account/project/source triple the caller may act on. */
export interface RemoteDiscoveredSpace {
  account: string;
  project: string;
  source: string;
}

/** Parsed versioned discovery document (mirrors the Rust
 * `DiscoveryDocument`). `raw` keeps the document exactly as
 * received so callers can read the advertised api/sync/mcp
 * sections without this client modelling every field. */
export interface RemoteDiscoveryDocument {
  kind: string;
  schemaVersion: number;
  protocolVersion: number;
  authenticated: boolean;
  spaces: RemoteDiscoveredSpace[];
  raw: Record<string, unknown>;
}

/** What a discovery fetch found: a document, or a legacy server
 * that offers none (explicit login probe remains the contract). */
export type RemoteServerDiscovery =
  | { kind: "document"; document: RemoteDiscoveryDocument }
  | { kind: "legacy" };

function discoveryMalformed(why: string): BoardsError {
  return remoteFail(
    "REMOTE_SERVER_ERROR",
    `malformed discovery document: ${why}`,
  );
}

function discoverySegment(
  entry: Record<string, unknown>,
  key: string,
): string {
  const text = entry[key];
  if (
    typeof text !== "string" ||
    text.length === 0 ||
    text === "." ||
    text === ".." ||
    text.length > 128 ||
    !SEGMENT_PATTERN.test(text)
  ) {
    throw discoveryMalformed("space entry misses a safe segment");
  }
  return text;
}

/**
 * Parses one discovery document body with the Rust fail-closed
 * rules: malformed documents, unsupported schema/protocol
 * versions and — critically — an unauthenticated document that
 * enumerates spaces are typed errors; the client never trusts a
 * space list presented without an accepted identity.
 */
export function parseRemoteDiscovery(body: string): RemoteDiscoveryDocument {
  let parsed: unknown;
  try {
    parsed = JSON.parse(body) as unknown;
  } catch {
    throw discoveryMalformed("not JSON");
  }
  if (parsed === null || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw discoveryMalformed("document is not an object");
  }
  const record = parsed as Record<string, unknown>;
  if (record.kind !== REMOTE_DISCOVERY_KIND) {
    throw discoveryMalformed("unexpected kind");
  }
  const schemaVersion = record.schemaVersion;
  if (typeof schemaVersion !== "number") {
    throw discoveryMalformed("missing schemaVersion");
  }
  if (schemaVersion !== REMOTE_DISCOVERY_SCHEMA_VERSION) {
    throw remoteFail(
      "REMOTE_PROTOCOL_INCOMPATIBLE",
      `server discovery schema ${schemaVersion}; this client speaks ${REMOTE_DISCOVERY_SCHEMA_VERSION}`,
    );
  }
  const protocolVersion = record.protocolVersion;
  if (typeof protocolVersion !== "number" || !Number.isInteger(protocolVersion)) {
    throw discoveryMalformed("missing protocolVersion");
  }
  if (protocolVersion !== REMOTE_PROTOCOL_VERSION) {
    throw remoteFail(
      "REMOTE_PROTOCOL_INCOMPATIBLE",
      `server speaks remote protocol ${protocolVersion}; this client speaks ${REMOTE_PROTOCOL_VERSION}`,
    );
  }
  const authenticated = record.authenticated === true;
  const spaces: RemoteDiscoveredSpace[] = [];
  if (record.spaces !== undefined) {
    if (!Array.isArray(record.spaces)) {
      throw discoveryMalformed("spaces is not an array");
    }
    for (const entry of record.spaces as unknown[]) {
      if (entry === null || typeof entry !== "object" || Array.isArray(entry)) {
        throw discoveryMalformed("space entry is not an object");
      }
      const space = entry as Record<string, unknown>;
      spaces.push({
        account: discoverySegment(space, "account"),
        project: discoverySegment(space, "project"),
        source: discoverySegment(space, "source"),
      });
    }
  }
  if (!authenticated && spaces.length > 0) {
    throw remoteFail(
      "REMOTE_SERVER_ERROR",
      "unauthenticated discovery must not enumerate spaces",
    );
  }
  return {
    kind: REMOTE_DISCOVERY_KIND,
    schemaVersion,
    protocolVersion,
    authenticated,
    spaces,
    raw: record,
  };
}

/** Options for a standalone discovery fetch (HDB-387). Without
 * `token`, no Authorization header is sent at all; with one, the
 * credential is presented exactly once, to the discovery path. */
export interface RemoteDiscoveryFetchOptions {
  server: string;
  token?: string;
  ca?: string | Uint8Array;
  caCert?: string;
  transport?: RemoteTransport;
  timeoutMs?: number;
  signal?: BoardsAbortSignal;
}

function readDiscoveryCa(options: RemoteDiscoveryFetchOptions): string | Uint8Array | undefined {
  if (options.ca !== undefined) {
    return options.ca;
  }
  if (options.caCert === undefined) {
    return undefined;
  }
  try {
    return readFileSync(options.caCert, "utf8");
  } catch (error) {
    throw remoteFail(
      "REMOTE_TLS",
      `cannot read CA bundle ${options.caCert}: ${redactSensitiveText(String(error))}`,
    );
  }
}

/**
 * Fetches the discovery document of a team server, with or
 * without a credential (mirrors the Rust `fetch_discovery`). A
 * 404/401/403/405 answer reports `{ kind: "legacy" }` so callers
 * keep the explicit login probe against pre-discovery servers;
 * transport and TLS failures propagate typed.
 */
export async function fetchRemoteDiscovery(
  options: RemoteDiscoveryFetchOptions,
): Promise<RemoteServerDiscovery> {
  throwIfAborted(options.signal);
  if (options.token !== undefined) {
    validateToken(options.token);
  }
  const server = parseRemoteServer(options.server);
  const transport = options.transport ?? new NodeRemoteTransport();
  const headers: Record<string, string> = {
    [REMOTE_PROTOCOL_HEADER]: String(REMOTE_PROTOCOL_VERSION),
  };
  if (options.token !== undefined) {
    headers.authorization = `Bearer ${options.token}`;
  }
  let response: RemoteHttpResponse;
  try {
    response = await transport.request({
      method: "GET",
      url: `${server.base}${REMOTE_DISCOVERY_PATH}`,
      headers,
      signal: options.signal,
      timeoutMs: options.timeoutMs ?? DEFAULT_REMOTE_TIMEOUT_MS,
      ca: readDiscoveryCa(options),
    });
  } catch (error) {
    if (error instanceof BoardsError) {
      throw error;
    }
    if (options.signal?.aborted === true) {
      throw cancelledError("operation cancelled by the caller");
    }
    const name = (error as { name?: string }).name;
    if (name === "AbortError") {
      throw cancelledError("operation cancelled by the caller");
    }
    throw classifyTransportError(
      error as Error,
      server.base,
      options.token ?? "",
    );
  }
  const reported = response.headers[REMOTE_PROTOCOL_HEADER];
  if (reported !== undefined) {
    const version = Number(reported.trim());
    if (!Number.isInteger(version) || version !== REMOTE_PROTOCOL_VERSION) {
      throw remoteFail(
        "REMOTE_PROTOCOL_INCOMPATIBLE",
        `server speaks remote protocol ${redactToken(reported.trim(), options.token ?? "")}; ` +
          `this client speaks ${REMOTE_PROTOCOL_VERSION}`,
      );
    }
  }
  if (
    response.status === 404 ||
    response.status === 401 ||
    response.status === 403 ||
    response.status === 405
  ) {
    return { kind: "legacy" };
  }
  if (response.status < 200 || response.status >= 300) {
    const excerpt = redactToken(response.body, options.token ?? "")
      .split(/\s+/)
      .filter((part) => part.length > 0)
      .join(" ")
      .slice(0, 160);
    throw remoteFail(
      "REMOTE_SERVER_ERROR",
      `discovery failed with status ${response.status}${excerpt.length > 0 ? `: ${excerpt}` : ""}`,
      { httpStatus: response.status },
    );
  }
  return { kind: "document", document: parseRemoteDiscovery(response.body) };
}

/** Environment variable holding a runtime-only token override for
 * store-backed profiles (mirrors TOKEN_ENV_OVERRIDE in Rust). */
export const REMOTE_TOKEN_ENV_OVERRIDE = "HODEI_BOARDS_REMOTE_TOKEN";

/** Environment variable naming the profiles file directly. */
export const REMOTE_PROFILES_ENV = "HODEI_BOARDS_REMOTE_PROFILES";

/**
 * Resolves the runtime token for a profile with the Rust
 * precedence: an `env` profile reads the variable it names; a
 * `store` profile reads the HODEI_BOARDS_REMOTE_TOKEN override.
 * The SDK does not read the OS secret store itself (that stays
 * with the CLI login): a store profile without the override fails
 * with REMOTE_CREDENTIAL_REQUIRED naming the remedy, never with a
 * silently invented second credential format.
 */
export function resolveRemoteToken(
  profile: RemoteProfile,
  env: Record<string, string | undefined>,
): string {
  if (profile.credential.kind === "env") {
    const varName = profile.credential.var;
    const value = env[varName];
    if (value === undefined || value.trim() === "") {
      throw remoteFail(
        "REMOTE_CREDENTIAL_REQUIRED",
        `profile ${profile.name} reads its token from environment variable ` +
          `${varName}, which is unset or empty`,
      );
    }
    return value;
  }
  const override = env[REMOTE_TOKEN_ENV_OVERRIDE];
  if (override !== undefined && override.trim() !== "") {
    return override;
  }
  throw remoteFail(
    "REMOTE_CREDENTIAL_REQUIRED",
    `profile ${profile.name} is backed by the system secret store, which ` +
      `this SDK does not read directly; set ${REMOTE_TOKEN_ENV_OVERRIDE} for ` +
      `this process, use an env-backed profile, or supply tokenProvider`,
  );
}

function validateToken(token: string): void {
  if (token.trim() === "") {
    throw remoteFail("REMOTE_CREDENTIAL_REQUIRED", "token is empty");
  }
  if (/[\s\u0000-\u001f\u007f]/.test(token)) {
    throw remoteFail(
      "REMOTE_INVALID_INPUT",
      "token contains whitespace or control characters",
    );
  }
}

function redactToken(text: string, token: string): string {
  const withToken =
    token.length === 0 ? text : text.split(token).join("[redacted]");
  return redactSensitiveText(withToken);
}

/** One HTTP request to the team server. `url` is the full base+path. */
export interface RemoteHttpRequest {
  method: string;
  url: string;
  headers: Record<string, string>;
  body?: string;
  signal?: BoardsAbortSignal;
  timeoutMs: number;
  ca?: string | Uint8Array;
}

/** One HTTP response with normalized lowercase headers. */
export interface RemoteHttpResponse {
  status: number;
  headers: Record<string, string>;
  body: string;
}

/** Pluggable HTTP exchange; the default uses node:http/https. */
export interface RemoteTransport {
  request(request: RemoteHttpRequest): Promise<RemoteHttpResponse>;
}

function splitBaseUrl(url: string): {
  scheme: string;
  host: string;
  port: number;
  path: string;
} {
  const schemeEnd = url.indexOf("://");
  const scheme = url.slice(0, schemeEnd);
  const rest = url.slice(schemeEnd + 3);
  const slash = rest.indexOf("/");
  const authority = slash < 0 ? rest : rest.slice(0, slash);
  const path = slash < 0 ? "/" : rest.slice(slash);
  let host: string;
  let port: number;
  if (authority.startsWith("[")) {
    const close = authority.indexOf("]");
    host = authority.slice(0, close + 1);
    const tail = authority.slice(close + 1);
    port = tail.startsWith(":") ? Number(tail.slice(1)) : scheme === "https" ? 443 : 80;
  } else {
    const colon = authority.lastIndexOf(":");
    if (colon >= 0) {
      host = authority.slice(0, colon);
      port = Number(authority.slice(colon + 1));
    } else {
      host = authority;
      port = scheme === "https" ? 443 : 80;
    }
  }
  return { scheme, host, port, path };
}

function classifyTransportError(
  error: Error,
  serverBase: string,
  token: string,
): BoardsError {
  const code = (error as { code?: string }).code ?? "";
  const detail = redactToken(error.message, token);
  if (
    code.startsWith("ERR_TLS") ||
    code.startsWith("ERR_SSL") ||
    /certificate|tls|ssl|handshake/i.test(detail)
  ) {
    return remoteFail(
      "REMOTE_TLS",
      `TLS negotiation with ${serverBase} failed (${code || "tls error"}: ${detail})`,
    );
  }
  return remoteFail(
    "REMOTE_NETWORK",
    `cannot reach ${serverBase} (${code || "network error"}: ${detail})`,
  );
}

/**
 * Default transport over node:http/https with the same fail-closed
 * posture as the Rust client: certificate verification is always
 * on (a pinned CA replaces the store, never disables checks), the
 * response is capped at MAX_REMOTE_RESPONSE_BYTES, the caller's
 * AbortSignal destroys the request, and timeouts fail typed.
 */
export class NodeRemoteTransport implements RemoteTransport {
  request(input: RemoteHttpRequest): Promise<RemoteHttpResponse> {
    const parts = splitBaseUrl(input.url);
    const token = input.headers.authorization?.replace(/^Bearer\s+/i, "") ?? "";
    return new Promise<RemoteHttpResponse>((resolvePromise, rejectPromise) => {
      let settled = false;
      let abortedByCaller = false;
      let timedOut = false;
      const encoder = new TextEncoder();
      const finish = (error: BoardsError): void => {
        if (settled) {
          return;
        }
        settled = true;
        cleanup();
        rejectPromise(error);
      };
      const succeed = (response: RemoteHttpResponse): void => {
        if (settled) {
          return;
        }
        settled = true;
        cleanup();
        resolvePromise(response);
      };
      const onAbort = (): void => {
        abortedByCaller = true;
        req.destroy(new Error("aborted by caller"));
      };
      const timer = setTimeout(() => {
        timedOut = true;
        req.destroy(new Error("request timed out"));
      }, input.timeoutMs);
      const cleanup = (): void => {
        clearTimeout(timer);
        input.signal?.removeEventListener?.("abort", onAbort);
      };
      const doRequest = parts.scheme === "https" ? httpsRequest : httpRequest;
      const req = doRequest(
        {
          protocol: `${parts.scheme}:`,
          hostname: parts.host,
          port: parts.port,
          path: parts.path.length > 0 ? parts.path : "/",
          method: input.method,
          headers: input.headers,
          ca: input.ca,
          rejectUnauthorized: true,
        },
        (res) => {
          res.setEncoding("utf8");
          const chunks: string[] = [];
          let bytes = 0;
          res.on("data", (chunk: string) => {
            bytes += encoder.encode(chunk).length;
            if (bytes > MAX_REMOTE_RESPONSE_BYTES) {
              req.destroy(new Error("response too large"));
              finish(
                remoteFail(
                  "REMOTE_SERVER_ERROR",
                  `response exceeds the ${MAX_REMOTE_RESPONSE_BYTES}-byte ` +
                    `limit (possible hostile or broken server)`,
                ),
              );
              return;
            }
            chunks.push(chunk);
          });
          res.on("end", () => {
            const headers: Record<string, string> = {};
            for (const [name, value] of Object.entries(res.headers)) {
              headers[name.toLowerCase()] = Array.isArray(value)
                ? value.join(", ")
                : value ?? "";
            }
            succeed({
              status: res.statusCode ?? 0,
              headers,
              body: chunks.join(""),
            });
          });
          res.on("error", (error: Error) => {
            if (abortedByCaller) {
              finish(cancelledError("operation cancelled by the caller"));
            } else if (timedOut) {
              finish(
                remoteFail(
                  "REMOTE_NETWORK",
                  `timed out after ${input.timeoutMs} ms waiting for ${parts.scheme}://${parts.host}`,
                ),
              );
            } else {
              finish(classifyTransportError(error, parts.scheme + "://" + parts.host, token));
            }
          });
        },
      );
      req.on("error", (error: Error) => {
        if (abortedByCaller || input.signal?.aborted === true) {
          finish(cancelledError("operation cancelled by the caller"));
        } else if (timedOut) {
          finish(
            remoteFail(
              "REMOTE_NETWORK",
              `timed out after ${input.timeoutMs} ms contacting ${parts.scheme}://${parts.host}`,
            ),
          );
        } else if (/response too large/.test(error.message)) {
          finish(
            remoteFail(
              "REMOTE_SERVER_ERROR",
              `response exceeds the ${MAX_REMOTE_RESPONSE_BYTES}-byte limit ` +
                `(possible hostile or broken server)`,
            ),
          );
        } else {
          finish(classifyTransportError(error, parts.scheme + "://" + parts.host, token));
        }
      });
      input.signal?.addEventListener?.("abort", onAbort, { once: true });
      if (input.body !== undefined) {
        req.write(input.body);
      }
      req.end();
    });
  }
}

/** Options for RemoteBoardsClient (HDB-294). */
export interface RemoteBoardsClientOptions {
  /** Explicit profile object (for example loaded by the caller). */
  profile?: RemoteProfile;
  /** Profiles file path; defaults to HODEI_BOARDS_REMOTE_PROFILES. */
  profilesPath?: string;
  /** Profile name; defaults to the file selection. */
  profileName?: string;
  /** Explicit server coordinates, alternative to a profile. */
  server?: string;
  account?: string;
  source?: string;
  projectId?: string;
  /** Explicit runtime token (held in memory only). */
  token?: string;
  /** Name of the environment variable holding the token. */
  tokenEnv?: string;
  /** Host credential callback (for example a vault lookup). */
  tokenProvider?: () => string | undefined;
  /** PEM CA bundle path (loopback/self-signed servers). */
  caCert?: string;
  /** PEM CA contents directly (takes precedence over caCert). */
  ca?: string | Uint8Array;
  /** HTTP transport injection; defaults to NodeRemoteTransport. */
  transport?: RemoteTransport;
  /** Per-request timeout in ms (default 15000). */
  timeoutMs?: number;
  /** Environment source for token/profile resolution. */
  env?: Record<string, string | undefined>;
}

/** Per-call options for remote operations (HDB-294). */
export interface RemoteCallOptions {
  signal?: BoardsAbortSignal;
}

/** Task record view returned by remote reads. */
export interface RemoteTaskView {
  id: string;
  title?: string;
  status?: string;
  revision?: string | null;
  [key: string]: unknown;
}

/** Extracts the current revision of a fetched record, if present. */
export function remoteTaskRevision(task: unknown): string | undefined {
  if (task !== null && typeof task === "object" && !Array.isArray(task)) {
    const revision = (task as Record<string, unknown>).revision;
    if (typeof revision === "string" && revision.length > 0) {
      return revision;
    }
  }
  return undefined;
}

/** Edit fields whose replay would duplicate a mutation. Appends,
 * evidence acceptance and question/answer accumulation are
 * non-idempotent; plain field sets and set-union label/dependency
 * edits are idempotent and may be retried by retryEditTask only. */
export const NON_IDEMPOTENT_EDIT_FIELDS: ReadonlyArray<string> = [
  "commentsAppend",
  "addAcceptanceCriteria",
  "removeAcceptanceCriteria",
  "addDefinitionOfDone",
  "removeDefinitionOfDone",
  "appendImplementationPlan",
  "appendImplementationNotes",
  "appendFinalSummary",
  "askQuestion",
  "answerQuestion",
];

/** True when replaying `edit` after a conflict could duplicate. */
export function isNonIdempotentEdit(edit: ChangeEditInput): boolean {
  return NON_IDEMPOTENT_EDIT_FIELDS.some(
    (field) => edit[field as keyof ChangeEditInput] !== undefined,
  );
}

/** Resolved client configuration (token held in memory only). */
export interface ResolvedRemoteConfig {
  profileName: string;
  server: RemoteServerAddress;
  account: string;
  source: string;
  projectId: string;
  token: string;
  ca?: string | Uint8Array;
}

/**
 * Async team-server client over the HDB-287 contract. Selectable
 * next to the local BoardsClient; needs no local binary. Every
 * operation probes the selected project first (fail-closed, like
 * the Rust client), negotiates the protocol header, maps HTTP
 * statuses onto the REMOTE_* taxonomy, and honours the caller's
 * AbortSignal with the typed CANCELLED code.
 */
export class RemoteBoardsClient {
  readonly transport: RemoteTransport;
  private readonly options: RemoteBoardsClientOptions;
  private resolved: ResolvedRemoteConfig | undefined;

  constructor(options: RemoteBoardsClientOptions = {}) {
    this.options = options;
    this.transport = options.transport ?? new NodeRemoteTransport();
  }

  private env(): Record<string, string | undefined> {
    return this.options.env ?? process.env;
  }

  private readCaFile(path: string): string {
    try {
      return readFileSync(path, "utf8");
    } catch (error) {
      throw remoteFail(
        "REMOTE_TLS",
        `cannot read CA bundle ${path}: ${redactSensitiveText(String(error))}`,
      );
    }
  }

  private resolveConfig(): ResolvedRemoteConfig {
    if (this.resolved !== undefined) {
      return this.resolved;
    }
    const env = this.env();
    const options = this.options;
    let profile: RemoteProfile | undefined = options.profile;
    if (profile === undefined) {
      const path = options.profilesPath ?? env[REMOTE_PROFILES_ENV];
      if (path !== undefined || options.profileName !== undefined) {
        if (path === undefined) {
          throw remoteFail(
            "REMOTE_INVALID_PROFILE",
            `profile ${options.profileName} was named but no profiles file ` +
              `is configured; pass profilesPath or set ${REMOTE_PROFILES_ENV}`,
          );
        }
        profile = selectRemoteProfile(loadRemoteProfiles(path), options.profileName);
      }
    }
    const serverRaw = options.server ?? profile?.server;
    if (serverRaw === undefined) {
      throw remoteFail(
        "REMOTE_NO_PROFILE",
        "no remote server configured; pass a profile, profilesPath, or " +
          "explicit server/account/source/projectId coordinates",
      );
    }
    const server = parseRemoteServer(serverRaw);
    const account = options.account ?? profile?.account;
    const source = options.source ?? profile?.source;
    const projectId = options.projectId ?? profile?.project_id;
    if (account === undefined || source === undefined || projectId === undefined) {
      throw remoteFail(
        "REMOTE_INVALID_PROFILE",
        "account, source and projectId are all required for a remote client",
      );
    }
    validateSegment(account, "account");
    validateSegment(source, "source");
    validateSegment(projectId, "project");
    let token =
      options.token ??
      options.tokenProvider?.() ??
      (options.tokenEnv !== undefined ? env[options.tokenEnv] : undefined);
    if (token === undefined && profile !== undefined) {
      token = resolveRemoteToken(profile, env);
    }
    if (token === undefined) {
      throw remoteFail(
        "REMOTE_CREDENTIAL_REQUIRED",
        "no token available: pass token, tokenEnv, tokenProvider, or a " +
          "credential-backed profile",
      );
    }
    validateToken(token);
    let ca = options.ca;
    if (ca === undefined && options.caCert !== undefined) {
      ca = this.readCaFile(options.caCert);
    }
    if (ca === undefined && profile?.ca_cert !== undefined) {
      ca = this.readCaFile(profile.ca_cert);
    }
    this.resolved = {
      profileName: profile?.name ?? "<explicit>",
      server,
      account,
      source,
      projectId,
      token,
      ca,
    };
    return this.resolved;
  }

  /** Visible selection summary (never carries the token). */
  profileSummary(): {
    profileName: string;
    server: string;
    account: string;
    source: string;
    projectId: string;
  } {
    const cfg = this.resolveConfig();
    return {
      profileName: cfg.profileName,
      server: cfg.server.base,
      account: cfg.account,
      source: cfg.source,
      projectId: cfg.projectId,
    };
  }

  private checkProtocol(response: RemoteHttpResponse, token: string): void {
    const raw = response.headers[REMOTE_PROTOCOL_HEADER];
    if (raw === undefined) {
      return;
    }
    const reported = Number(raw.trim());
    if (!Number.isInteger(reported) || reported !== REMOTE_PROTOCOL_VERSION) {
      throw remoteFail(
        "REMOTE_PROTOCOL_INCOMPATIBLE",
        `server speaks remote protocol ${redactToken(raw.trim(), token)}; ` +
          `this client speaks ${REMOTE_PROTOCOL_VERSION}`,
      );
    }
  }

  private excerpt(response: RemoteHttpResponse, token: string): string {
    const singleLine = redactToken(response.body, token)
      .split(/\s+/)
      .filter((part) => part.length > 0)
      .join(" ");
    return singleLine.slice(0, 160);
  }

  private ensureSuccess(
    what: string,
    response: RemoteHttpResponse,
    token: string,
  ): void {
    const suffix = this.excerpt(response, token);
    const tail = suffix.length > 0 ? `: ${suffix}` : "";
    const details = { httpStatus: response.status };
    if (response.status >= 200 && response.status < 300) {
      return;
    }
    if (response.status === 401) {
      throw remoteFail(
        "REMOTE_UNAUTHENTICATED",
        `${what} refused: credential missing, invalid or expired${tail}`,
        details,
      );
    }
    if (response.status === 403) {
      throw remoteFail(
        "REMOTE_FORBIDDEN",
        `${what} refused: credential not authorized here${tail}`,
        details,
      );
    }
    if (response.status === 404) {
      throw remoteFail(
        "REMOTE_NOT_FOUND",
        `${what} not found${tail}`,
        details,
      );
    }
    if (response.status === 409) {
      throw remoteFail(
        "REMOTE_CONFLICT",
        `${what} conflict${tail}`,
        { ...details, retriable: false },
      );
    }
    throw remoteFail(
      "REMOTE_SERVER_ERROR",
      `${what} failed with status ${response.status}${tail}`,
      details,
    );
  }

  private parseBody(response: RemoteHttpResponse, token: string): unknown {
    try {
      return JSON.parse(response.body) as unknown;
    } catch {
      throw remoteFail(
        "REMOTE_SERVER_ERROR",
        `server returned invalid JSON: ${this.excerpt(response, token)}`,
        { httpStatus: response.status },
      );
    }
  }

  private async requestRaw(
    method: string,
    path: string,
    body: string | undefined,
    options: RemoteCallOptions,
  ): Promise<RemoteHttpResponse> {
    const cfg = this.resolveConfig();
    throwIfAborted(options.signal);
    const headers: Record<string, string> = {
      authorization: `Bearer ${cfg.token}`,
      [REMOTE_PROTOCOL_HEADER]: String(REMOTE_PROTOCOL_VERSION),
    };
    if (body !== undefined) {
      headers["content-type"] = "application/json";
      headers["content-length"] = String(new TextEncoder().encode(body).length);
    }
    let response: RemoteHttpResponse;
    try {
      response = await this.transport.request({
        method,
        url: `${cfg.server.base}${path}`,
        headers,
        body,
        signal: options.signal,
        timeoutMs: this.options.timeoutMs ?? DEFAULT_REMOTE_TIMEOUT_MS,
        ca: cfg.ca,
      });
    } catch (error) {
      if (error instanceof BoardsError) {
        throw error;
      }
      if (options.signal?.aborted === true) {
        throw cancelledError("operation cancelled by the caller");
      }
      const name = (error as { name?: string }).name;
      if (name === "AbortError") {
        throw cancelledError("operation cancelled by the caller");
      }
      const message = error instanceof Error ? error.message : String(error);
      throw remoteFail(
        "REMOTE_NETWORK",
        `cannot reach ${cfg.server.base}: ${redactToken(message, cfg.token)}`,
      );
    }
    this.checkProtocol(response, cfg.token);
    return response;
  }

  /** Fetches the server discovery document with this client's
   * credential (HDB-387). A legacy server without discovery
   * reports `{ kind: "legacy" }`; an authenticated document
   * names only the spaces this identity is authorized for. For
   * the anonymous pre-login fetch (no credential sent at all),
   * use the standalone `fetchRemoteDiscovery` without a token. */
  async discover(
    options: RemoteCallOptions = {},
  ): Promise<RemoteServerDiscovery> {
    const cfg = this.resolveConfig();
    const response = await this.requestRaw(
      "GET",
      REMOTE_DISCOVERY_PATH,
      undefined,
      options,
    );
    if (
      response.status === 404 ||
      response.status === 401 ||
      response.status === 403 ||
      response.status === 405
    ) {
      return { kind: "legacy" };
    }
    this.ensureSuccess("discovery", response, cfg.token);
    return { kind: "document", document: parseRemoteDiscovery(response.body) };
  }

  /** Probes the selected project: authentication, authorization,
   * protocol negotiation and reachability in one read. */
  async probe(options: RemoteCallOptions = {}): Promise<void> {
    const cfg = this.resolveConfig();
    const response = await this.requestRaw(
      "GET",
      `/projects/${encodeURIComponent(cfg.account)}/${encodeURIComponent(cfg.projectId)}`,
      undefined,
      options,
    );
    this.ensureSuccess("project probe", response, cfg.token);
  }

  /** Lists the visible tasks of the selected source (hosted API). */
  async listTasks(options: RemoteCallOptions = {}): Promise<unknown> {
    const cfg = this.resolveConfig();
    await this.probe(options);
    const response = await this.requestRaw(
      "GET",
      `/sources/${encodeURIComponent(cfg.account)}/${encodeURIComponent(cfg.source)}/tasks`,
      undefined,
      options,
    );
    this.ensureSuccess("task list", response, cfg.token);
    return this.parseBody(response, cfg.token);
  }

  private async fetchTaskRecord(
    id: string,
    options: RemoteCallOptions,
  ): Promise<RemoteTaskView> {
    const cfg = this.resolveConfig();
    const response = await this.requestRaw(
      "GET",
      `/api/tasks/${encodeURIComponent(id)}`,
      undefined,
      options,
    );
    this.ensureSuccess("task view", response, cfg.token);
    return this.parseBody(response, cfg.token) as RemoteTaskView;
  }

  private assertTaskId(id: string): void {
    if (
      id.length === 0 ||
      id === "." ||
      id === ".." ||
      id.length > 128 ||
      !SEGMENT_PATTERN.test(id)
    ) {
      throw remoteFail(
        "REMOTE_INVALID_INPUT",
        `task id ${JSON.stringify(id)} must be a single safe segment`,
      );
    }
  }

  /** Re-reads one task; the record carries its current revision. */
  async viewTask(id: string, options: RemoteCallOptions = {}): Promise<RemoteTaskView> {
    this.assertTaskId(id);
    await this.probe(options);
    return this.fetchTaskRecord(id, options);
  }

  /** Creates a task through the gated browser API. */
  async createTask(
    input: { title: string; description?: string },
    options: RemoteCallOptions = {},
  ): Promise<RemoteTaskView> {
    if (input.title.trim() === "") {
      throw remoteFail(
        "REMOTE_INVALID_INPUT",
        "task create requires a non-empty title",
      );
    }
    const cfg = this.resolveConfig();
    await this.probe(options);
    const payload: Record<string, string> = { title: input.title };
    if (input.description !== undefined) {
      payload.description = input.description;
    }
    const response = await this.requestRaw(
      "POST",
      "/api/tasks",
      JSON.stringify(payload),
      options,
    );
    this.ensureSuccess("task create", response, cfg.token);
    return this.parseBody(response, cfg.token) as RemoteTaskView;
  }

  /**
   * Conditional edit bound to `expectedRevision`: exactly one PUT
   * is issued. On a 409 TASK_CHANGED the SDK re-reads the record
   * (read-only) and throws REMOTE_CONFLICT carrying the current
   * revision — it never retries the mutation itself. Retrying
   * (or not) is the caller's explicit decision.
   */
  async editTask(
    id: string,
    edit: ChangeEditInput,
    options: RemoteCallOptions & { expectedRevision?: string } = {},
  ): Promise<RemoteTaskView> {
    this.assertTaskId(id);
    const expectedRevision = options.expectedRevision ?? edit.expectedRevision;
    if (expectedRevision === undefined || expectedRevision === "") {
      throw remoteFail(
        "REMOTE_INVALID_INPUT",
        "conditional edit requires expectedRevision (the revision last read)",
        { taskId: id },
      );
    }
    const cfg = this.resolveConfig();
    await this.probe(options);
    const response = await this.requestRaw(
      "PUT",
      `/api/tasks/${encodeURIComponent(id)}`,
      JSON.stringify({ ...edit, expectedRevision }),
      options,
    );
    if (response.status === 409) {
      let currentRevision: string | undefined;
      try {
        const current = await this.fetchTaskRecord(id, options);
        currentRevision = remoteTaskRevision(current);
      } catch (error) {
        if (
          error instanceof BoardsError &&
          error.code === BOARDS_CANCELLED_CODE
        ) {
          throw error;
        }
      }
      const nonIdempotent = isNonIdempotentEdit(edit);
      throw remoteFail(
        "REMOTE_CONFLICT",
        `task ${id} changed since revision ${expectedRevision}` +
          (currentRevision !== undefined
            ? `; current revision is ${currentRevision}`
            : "") +
          `; the mutation was not retried` +
          (nonIdempotent
            ? " and the edit is non-idempotent, so replaying it could duplicate state"
            : ""),
        {
          httpStatus: 409,
          currentRevision,
          expectedRevision,
          taskId: id,
          nonIdempotent,
          retriable: false,
        },
      );
    }
    this.ensureSuccess("task edit", response, cfg.token);
    return this.parseBody(response, cfg.token) as RemoteTaskView;
  }

  /**
   * Explicit opt-in retry for IDEMPOTENT edits only: rereads the
   * current revision before every attempt and issues one
   * conditional PUT per attempt. Non-idempotent edits are refused
   * before any request; single-attempt callers should use
   * editTask and decide themselves.
   */
  async retryEditTask(
    id: string,
    edit: ChangeEditInput,
    options: RemoteCallOptions & { maxAttempts?: number } = {},
  ): Promise<RemoteTaskView> {
    if (isNonIdempotentEdit(edit)) {
      throw remoteFail(
        "REMOTE_CONFLICT",
        `refusing to auto-retry non-idempotent edit on task ${id}: ` +
          `replaying appended state would duplicate it; re-read and ` +
          `decide explicitly instead`,
        { taskId: id, nonIdempotent: true, retriable: false },
      );
    }
    const maxAttempts = options.maxAttempts ?? 3;
    if (!Number.isInteger(maxAttempts) || maxAttempts < 1) {
      throw remoteFail(
        "REMOTE_INVALID_INPUT",
        "maxAttempts must be a positive integer",
        { taskId: id },
      );
    }
    let lastConflict: BoardsError | undefined;
    for (let attempt = 1; attempt <= maxAttempts; attempt += 1) {
      throwIfAborted(options.signal);
      const current = await this.viewTask(id, options);
      const revision = remoteTaskRevision(current);
      if (revision === undefined) {
        throw remoteFail(
          "REMOTE_SERVER_ERROR",
          `task ${id} view carries no revision; cannot edit conditionally`,
          { taskId: id },
        );
      }
      try {
        return await this.editTask(id, edit, {
          signal: options.signal,
          expectedRevision: revision,
        });
      } catch (error) {
        if (
          error instanceof BoardsError &&
          error.code === "REMOTE_CONFLICT" &&
          attempt < maxAttempts
        ) {
          lastConflict = error;
          continue;
        }
        throw error;
      }
    }
    throw lastConflict as BoardsError;
  }
}

