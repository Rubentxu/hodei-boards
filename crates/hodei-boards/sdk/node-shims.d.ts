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
    options: { cwd: string; encoding: "utf8" },
  ): SpawnSyncResult;
}

declare module "node:fs" {
  export function mkdtempSync(prefix: string): string;
  export function writeFileSync(path: string, data: string): void;
  export function rmSync(
    path: string,
    options: { recursive: boolean; force: boolean },
  ): void;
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
