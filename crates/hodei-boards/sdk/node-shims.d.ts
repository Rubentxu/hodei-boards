// Minimal ambient declarations for the Node builtins the SDK
// uses, so `tsc` can type-check the example without installing
// @types/node. Only the exercised surface is declared.

declare module "node:child_process" {
  export interface SpawnSyncResult {
    status: number | null;
    stdout: string;
    stderr: string;
    error?: Error & { code?: string };
  }
  export function spawnSync(
    command: string,
    args: string[],
    options: { cwd: string; encoding: "utf8"; maxBuffer?: number },
  ): SpawnSyncResult;
  export interface SpawnStdioLike {
    on(event: "data", listener: (chunk: Uint8Array) => void): void;
    on(event: "end", listener: () => void): void;
    destroy?: () => void;
  }
  export interface ChildProcessLike {
    pid?: number;
    kill(signal?: string): boolean;
    on(
      event: "error",
      listener: (error: Error & { code?: string }) => void,
    ): void;
    on(event: "close" | "exit", listener: (code: number | null) => void): void;
    stdout: SpawnStdioLike;
    stderr: SpawnStdioLike;
  }
  export function spawn(
    command: string,
    args: string[],
    options: { cwd: string },
  ): ChildProcessLike;
}

declare module "node:fs" {
  export function mkdtempSync(prefix: string): string;
  export function writeFileSync(path: string, data: string): void;
  export function rmSync(
    path: string,
    options: { recursive: boolean; force: boolean },
  ): void;
  export function readFileSync(path: string, encoding: "utf8"): string;
}

declare module "node:os" {
  export function tmpdir(): string;
}

declare module "node:path" {
  export function join(...parts: string[]): string;
}

declare const process: {
  argv: string[];
  cwd(): string;
  env: Record<string, string | undefined>;
  exit(code?: number): never;
};

declare const console: {
  log(...args: unknown[]): void;
  error(...args: unknown[]): void;
};

declare function setTimeout(handler: () => void, timeout?: number): number;
declare function clearTimeout(handle: number): void;

declare module "node:util" {
  export class TextDecoder {
    decode(input?: Uint8Array): string;
  }
  export class TextEncoder {
    encode(input?: string): Uint8Array;
  }
}

declare module "node:http" {
  export interface HttpRequestOptions {
    protocol?: string;
    hostname?: string;
    port?: number | string;
    path?: string;
    method?: string;
    headers?: Record<string, string>;
    ca?: string | Uint8Array;
    rejectUnauthorized?: boolean;
  }
  export interface HttpResponseLike {
    statusCode?: number;
    headers: Record<string, string | string[] | undefined>;
    setEncoding(encoding: "utf8"): void;
    on(event: "data", listener: (chunk: string) => void): void;
    on(event: "end", listener: () => void): void;
    on(event: "error", listener: (error: Error) => void): void;
  }
  export interface ClientRequestLike {
    write(data: string): boolean;
    end(): void;
    destroy(error?: Error): void;
    on(event: "error", listener: (error: Error) => void): void;
  }
  export function request(
    options: HttpRequestOptions,
    callback: (response: HttpResponseLike) => void,
  ): ClientRequestLike;
}

declare module "node:https" {
  export type HttpRequestOptions =
    import("node:http").HttpRequestOptions;
  export type HttpResponseLike = import("node:http").HttpResponseLike;
  export type ClientRequestLike = import("node:http").ClientRequestLike;
  export function request(
    options: HttpRequestOptions,
    callback: (response: HttpResponseLike) => void,
  ): ClientRequestLike;
}
