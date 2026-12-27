// HDB-95 browser journey driver (DIST-UX1): drives the real
// /hodei/projects page in headless Chromium over CDP with keyboard
// input only for navigation/activation. Invoked by
// tests/browser_projects_work.rs with HB_URL, HB_CDP_PORT,
// HB_CHROMIUM, HB_ROOT_A and HB_ROOT_B in the environment.
// Exits non-zero on the first failed observable assertion.
import { spawn } from 'node:child_process';
import { readFileSync, writeFileSync } from 'node:fs';

const base = process.env.HB_URL;
const cdpPort = Number(process.env.HB_CDP_PORT);
const chromium = process.env.HB_CHROMIUM;
const rootA = process.env.HB_ROOT_A;
const rootB = process.env.HB_ROOT_B;
if (!base || !cdpPort || !chromium || !rootA || !rootB) {
  console.error('missing HB_* environment');
  process.exit(2);
}

const browser = spawn(chromium, [
  '--headless',
  '--no-sandbox',
  '--disable-gpu',
  `--remote-debugging-port=${cdpPort}`,
  'about:blank',
], { stdio: 'ignore' });

function fail(message) {
  console.error(`FAIL: ${message}`);
  try { browser.kill('SIGKILL'); } catch {}
  process.exit(1);
}
function ok(message) { console.log(`ok: ${message}`); }
function assert(condition, message) { if (!condition) fail(message); }

async function waitJson(url, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  let lastError = null;
  while (Date.now() < deadline) {
    try {
      const response = await fetch(url);
      if (response.ok) return await response.json();
      lastError = new Error(`HTTP ${response.status}`);
    } catch (error) { lastError = error; }
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  throw new Error(`timeout waiting for ${url}: ${lastError}`);
}

let socket;
let nextId = 1;
const pending = new Map();
function send(method, params = {}) {
  const id = nextId++;
  socket.send(JSON.stringify({ id, method, params }));
  return new Promise((resolve, reject) => {
    pending.set(id, { resolve, reject });
    setTimeout(() => {
      if (pending.delete(id)) reject(new Error(`CDP timeout: ${method}`));
    }, 15000);
  });
}

async function evaluate(expression) {
  const result = await send('Runtime.evaluate', {
    expression, returnByValue: true, awaitPromise: true,
  });
  if (result.exceptionDetails) {
    throw new Error(result.exceptionDetails.text || 'evaluate failed');
  }
  return result.result ? result.result.value : undefined;
}

async function waitFor(expression, label, timeoutMs = 15000) {
  const deadline = Date.now() + timeoutMs;
  let last = undefined;
  while (Date.now() < deadline) {
    last = await evaluate(expression).catch(() => undefined);
    if (last) return last;
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
  fail(`timeout waiting for ${label}; last value: ${JSON.stringify(last)}`);
}

async function keyEvent(key, code, vk) {
  const text = key === 'Enter' ? '\r' : key === ' ' ? ' ' : undefined;
  await send('Input.dispatchKeyEvent', { type: 'keyDown', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk, text, unmodifiedText: text });
  await send('Input.dispatchKeyEvent', { type: 'keyUp', key, code, windowsVirtualKeyCode: vk, nativeVirtualKeyCode: vk });
}

try {
  const targets = await waitJson(`http://127.0.0.1:${cdpPort}/json/list`, 15000);
  const page = targets.find((t) => t.type === 'page');
  assert(page && page.webSocketDebuggerUrl, 'no page target from Chromium');
  socket = new WebSocket(page.webSocketDebuggerUrl);
  await new Promise((resolve, reject) => {
    socket.addEventListener('open', resolve, { once: true });
    socket.addEventListener('error', reject, { once: true });
  });
  socket.addEventListener('message', (event) => {
    const message = JSON.parse(event.data);
    if (message.id && pending.has(message.id)) {
      const { resolve, reject } = pending.get(message.id);
      pending.delete(message.id);
      if (message.error) reject(new Error(JSON.stringify(message.error)));
      else resolve(message.result);
    }
  });
  await send('Page.enable');
  await send('Runtime.enable');
  await send('Page.navigate', { url: `${base}/hodei/projects` });
  await waitFor(`document.querySelector('[data-testid="hodei-projects-app"]') !== null`, 'app landmark');

  // Fill actor + roots through the public controls and load.
  await evaluate(`(() => {
    const actor = document.querySelector('[data-testid="actor-input"]');
    actor.value = 'alice';
    actor.dispatchEvent(new Event('input', { bubbles: true }));
    const roots = document.querySelector('[data-testid="project-roots-input"]');
    roots.value = ${JSON.stringify(rootA)} + '\\n' + ${JSON.stringify(rootB)};
    roots.dispatchEvent(new Event('input', { bubbles: true }));
    document.querySelector('[data-testid="load-projects"]').click();
    return true;
  })()`);
  const laneCount = await waitFor(`document.querySelectorAll('[data-testid="project-lane"]').length`, 'two lanes');
  assert(laneCount === 2, `expected 2 lanes, got ${laneCount}`);
  ok('two project lanes rendered');

  // Roles and accessible names: homonym regions must announce differently.
  const labels = await evaluate(`Array.from(document.querySelectorAll('[data-testid="project-lane"]')).map((s) => s.getAttribute('aria-label'))`);
  assert(Array.isArray(labels) && labels.length === 2, `lane aria-labels missing: ${labels}`);
  assert(labels[0] !== labels[1], `homonym lanes announce identically: ${labels[0]}`);
  assert(labels[0].includes('lane '), `lane label lacks disambiguator: ${labels[0]}`);
  ok(`distinct accessible labels: ${labels[0]} | ${labels[1]}`);

  const badge = await evaluate(`document.querySelector('[data-testid="project-lane"] .homonym') !== null`);
  assert(badge, 'homonym badge missing');
  ok('homonym badge visible');

  // Git published and Boards pending simultaneously in lane A.
  const laneAId = await evaluate(`document.querySelectorAll('[data-testid="project-lane"]')[0].dataset.laneId`);
  const gitText = await evaluate(`document.querySelector('[data-lane-id="${laneAId}"] [data-testid="lane-git"]').textContent`);
  const boardsText = await evaluate(`document.querySelector('[data-lane-id="${laneAId}"] [data-testid="lane-boards"]').textContent`);
  assert(gitText.includes('Git: confirmed'), `lane A git line: ${gitText}`);
  assert(boardsText.includes('Boards: pending'), `lane A boards line: ${boardsText}`);
  ok(`lane A shows ${gitText.trim()} + ${boardsText.trim()}`);

  // Keyboard journey: focus first task button, ArrowDown crosses to
  // the homonym lane's task, Enter opens the pinned detail.
  const keys = await evaluate(`Array.from(document.querySelectorAll('[data-testid="task-open"]')).map((b) => b.dataset.stableKey)`);
  assert(Array.isArray(keys) && keys.length === 2 && keys[0] !== keys[1], `task buttons/keys: ${JSON.stringify(keys)}`);
  await evaluate(`document.querySelector('[data-testid="task-open"]').focus()`);
  await keyEvent('ArrowDown', 'ArrowDown', 40);
  const focusedKey = await evaluate(`document.activeElement && document.activeElement.dataset ? document.activeElement.dataset.stableKey : null`);
  assert(focusedKey === keys[1], `ArrowDown should focus second destination ${keys[1]}, got ${focusedKey}`);
  ok('ArrowDown moved focus to the homonym destination');
  await keyEvent('Enter', 'Enter', 13);
  await new Promise((resolve) => setTimeout(resolve, 1500));
  const afterEnter = await evaluate(`({
    summary: document.querySelector('[data-testid="projects-summary"]').textContent,
    detail: document.querySelector('[data-testid="task-detail"]').textContent,
    active: document.activeElement && document.activeElement.dataset ? document.activeElement.dataset.stableKey : null,
  })`);
  console.log(`info: after Enter summary=${JSON.stringify(afterEnter.summary)} active=${afterEnter.active}`);
  await waitFor(`document.querySelector('[data-testid="task-detail"]').textContent.includes('Beta work')`, 'pinned Beta detail');
  const detailText = await evaluate(`document.querySelector('[data-testid="task-detail"]').textContent`);
  assert(detailText.includes(keys[1]), `detail does not carry the pinned stable key: ${detailText}`);
  ok('Enter opened the pinned homonym detail (Beta work)');

  // Selective refresh: retitle Alpha on disk, refresh only lane A.
  const laneBBefore = await evaluate(`document.querySelectorAll('[data-testid="project-lane"]')[1].textContent`);
  const taskFile = `${rootA}/backlog/tasks/task-1 - Alpha work.md`;
  const original = readFileSync(taskFile, 'utf8');
  writeFileSync(taskFile, original.replace('title: Alpha work', 'title: Alpha work revised'));
  await evaluate(`document.querySelector('[data-lane-id="${laneAId}"] [data-testid="lane-refresh"]').click()`);
  await waitFor(`document.querySelector('[data-lane-id="${laneAId}"]').textContent.includes('Alpha work revised')`, 'refreshed lane A title');
  const laneBAfter = await evaluate(`document.querySelectorAll('[data-testid="project-lane"]')[1].textContent`);
  assert(laneBAfter === laneBBefore, 'lane B changed during lane A refresh');
  ok('refresh updated only lane A; lane B untouched');
  // The homonym badge must survive the refresh of its own lane.
  const badgeAfter = await evaluate(`document.querySelector('[data-lane-id="${laneAId}"] .homonym') !== null`);
  assert(badgeAfter, 'homonym badge disappeared after refreshing lane A');
  ok('homonym badge preserved after lane refresh');

  // Reload: selection and server state survive; detail restored.
  await send('Page.reload', {});
  await waitFor(`document.querySelectorAll('[data-testid="project-lane"]').length === 2`, 'lanes after reload');
  await waitFor(`document.querySelector('[data-testid="task-detail"]').textContent.includes('Beta work')`, 'restored detail after reload');
  const actorAfter = await evaluate(`document.querySelector('[data-testid="actor-input"]').value`);
  assert(actorAfter === 'alice', `actor not persisted after reload: ${actorAfter}`);
  const gitAfter = await evaluate(`document.querySelector('[data-lane-id="${laneAId}"] [data-testid="lane-git"]').textContent`);
  assert(gitAfter.includes('Git: confirmed'), `git state after reload: ${gitAfter}`);
  ok('reload restored actor, selection and states');

  console.log('BROWSER_JOURNEY_PASS');
  try { browser.kill('SIGKILL'); } catch {}
  process.exit(0);
} catch (error) {
  fail(error && error.message ? error.message : String(error));
}
