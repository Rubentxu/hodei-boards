import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const repoRoot = path.resolve(__dirname, "../../..");
const patchPath = path.join(
  repoRoot,
  "crates/hodei-boards/assets/web/patches/0012-feat-web-densidad-movimiento-teclado-y-dependencias-HDB.patch"
);
const jsBundlePath = path.join(
  repoRoot,
  "crates/hodei-boards/assets/web/chunk-sv6qq5ky.js"
);

const patchText = fs.readFileSync(patchPath, "utf8");
const jsBundle = fs.readFileSync(jsBundlePath, "utf8");

test("AC1: density toggle is client-side only with zero network GET requests and shared query", () => {
  assert.match(patchText, /TASK_DENSITY_STORAGE_KEY\s*=\s*'hodei\.taskDensity'/);
  assert.match(patchText, /data-testid="task-density-toggle"/);
  assert.match(patchText, /aria-pressed=\{density === "compact"\}/);
  // Ensure changeDensity only updates local state + localStorage, never calls fetch/onRefreshData/setSearchParams.
  const densityBlock = patchText.match(
    /const changeDensity = useCallback\(\(next: TaskDensity\) => \{[\s\S]*?\}, \[\]\);/
  );
  assert.ok(densityBlock, "changeDensity callback must exist");
  assert.doesNotMatch(densityBlock[0], /fetch|apiClient|onRefreshData|setSearchParams/);
  // Embedded bundle includes the density toggle and storage key.
  assert.ok(jsBundle.includes("hodei.taskDensity"), "bundle must include hodei.taskDensity");
  assert.ok(jsBundle.includes("task-density-toggle"), "bundle must include task-density-toggle");
});

test("AC1: keyboard move and reorder reuse the same apiClient mutations as drag and drop", () => {
  assert.match(patchText, /data-testid="task-move-trigger"/);
  assert.match(patchText, /data-testid="task-move-panel"/);
  assert.match(patchText, /data-testid="task-move-select"/);
  assert.match(patchText, /data-testid="task-move-confirm"/);
  assert.match(patchText, /data-testid="task-move-up"/);
  assert.match(patchText, /data-testid="task-move-down"/);
  // Quick move calls apiClient.moveTasks with the exact same contract as batch/drag move.
  assert.match(patchText, /apiClient\.moveTasks\(\{/);
  // Keyboard reorder builds a ReorderTaskPayload and delegates to onTaskReorder (same as drag).
  assert.match(patchText, /handleKeyboardReorder[\s\S]*?onTaskReorder\(\{/);
  // Embedded bundle includes the move controls.
  assert.ok(jsBundle.includes("task-move-trigger"), "bundle must include task-move-trigger");
  assert.ok(jsBundle.includes("task-move-panel"), "bundle must include task-move-panel");
});

test("AC2: cancel and Escape close without writing and restore focus to the trigger", () => {
  assert.match(patchText, /if \(event\.key === 'Escape'\)[\s\S]*?closeMovePanel\(true\)/);
  assert.match(patchText, /data-testid="task-move-cancel"[\s\S]*?closeMovePanel\(true\)/);
  assert.match(patchText, /moveTriggerRef\.current\?\.focus\(\)/);
  // Confirming without changing status performs no write.
  assert.match(patchText, /if \(moveTargetStatus && moveTargetStatus !== currentStatus\)/);
  assert.match(patchText, /resolveStatus\(task\.status\) === targetStatus/);
});

test("AC2: dependency badge expresses declared dependency without deducing blocking", () => {
  assert.match(patchText, /data-testid="task-dependency-badge"/);
  assert.match(patchText, /Depends on \$\{task\.dependencies\[0\]\}/);
  // Neutral tokens and wording: never claim "blocked" / "blocker" from a declared dependency.
  const badgeBlock = patchText.match(
    /data-testid="task-dependency-badge"[\s\S]*?<\/span>/
  );
  assert.ok(badgeBlock, "dependency badge markup must exist");
  assert.doesNotMatch(badgeBlock[0], /blocked|blocker/i);
  assert.ok(jsBundle.includes("task-dependency-badge"), "bundle must include task-dependency-badge");
});

test("AC2: dark-theme semantic tokens and reduced-motion classes are preserved", () => {
  assert.match(patchText, /motion-reduce:transition-none/);
  assert.match(patchText, /motion-reduce:transform-none/);
  assert.match(patchText, /focus-ring/);
  assert.match(patchText, /aria-label=\{`Move \$\{task\.id\}`\}/);
  assert.match(patchText, /aria-label=\{`Move \$\{task\.id\} up`\}/);
  assert.match(patchText, /aria-label=\{`Move \$\{task\.id\} down`\}/);
});
