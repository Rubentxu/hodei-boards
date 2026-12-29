// Package entry point (HDB-284/KUBE-08): re-exports the
// hand-written runtime, the versioned recipe composition and
// the generated Boards contracts so external consumers repair
// one import surface ("hodei-boards-sdk") instead of reaching
// into dist/ paths. Subpath exports ./recipe and
// ./generated/boards remain available for tree-shaken imports.

export * from "./client.js";
export * from "./recipe.js";
export * from "./remote.js";
export * from "./generated/boards.js";
