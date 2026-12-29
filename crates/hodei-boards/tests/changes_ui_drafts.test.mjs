// Executable unit/DOM tests for Hodei change-proposal draft persistence (HDB-226).
// Runs directly with `node --test crates/hodei-boards/tests/changes_ui_drafts.test.mjs`.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const changesJs = fs.readFileSync(
  path.join(__dirname, '../assets/hodei/changes.js'),
  'utf8',
);

function createLocalStorage() {
  const data = new Map();
  return {
    get length() { return data.size; },
    key(index) { return Array.from(data.keys())[index] ?? null; },
    getItem(k) { return data.has(k) ? data.get(k) : null; },
    setItem(k, v) { data.set(String(k), String(v)); },
    removeItem(k) { data.delete(k); },
    clear() { data.clear(); },
    snapshot() { return Object.fromEntries(data.entries()); },
  };
}

class FakeElement {
  constructor(tag, doc, id = '') {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
    this.id = id;
    this.className = '';
    this.value = '';
    this.type = '';
    this.hidden = false;
    this.selectionStart = 0;
    this.selectionEnd = 0;
    this.attrs = new Map();
    this.children = [];
    this.listeners = new Map();
    this._text = '';
  }

  get textContent() {
    if (this.children.length === 0) return this._text;
    return this._text + this.children.map((c) => c.textContent).join('');
  }

  set textContent(val) {
    this._text = String(val ?? '');
    this.children = [];
  }

  setAttribute(name, val) {
    this.attrs.set(name, String(val));
    if (name === 'id') this.id = String(val);
  }

  getAttribute(name) {
    return this.attrs.has(name) ? this.attrs.get(name) : null;
  }

  appendChild(child) {
    this.children.push(child);
    return child;
  }

  addEventListener(type, fn) {
    if (!this.listeners.has(type)) this.listeners.set(type, []);
    this.listeners.get(type).push(fn);
  }

  dispatch(type) {
    const list = this.listeners.get(type) || [];
    for (const fn of list) fn({ type, target: this });
  }

  click() {
    this.dispatch('click');
  }

  focus() {
    this.ownerDocument.activeElement = this;
    this.dispatch('focus');
  }

  setSelectionRange(start, end) {
    this.selectionStart = start;
    this.selectionEnd = end;
  }

  querySelectorAll(selector) {
    const attrMatch = selector.match(/^\[([a-zA-Z0-9_-]+)="([^"]+)"\]$/);
    const matches = [];
    const visit = (node) => {
      for (const child of node.children) {
        if (attrMatch && child.getAttribute(attrMatch[1]) === attrMatch[2]) {
          matches.push(child);
        }
        visit(child);
      }
    };
    visit(this);
    return matches;
  }
}

function queryOne(root, testId) {
  const found = root.querySelectorAll(`[data-testid="${testId}"]`);
  return found[0] || null;
}

async function flush() {
  for (let i = 0; i < 6; i += 1) {
    await Promise.resolve();
  }
}

async function mountApp({ token = 'tok-1', localStorage, fetchImpl }) {
  const byId = new Map();
  const doc = {
    activeElement: null,
    createElement(tag) {
      return new FakeElement(tag, doc);
    },
    getElementById(id) {
      return byId.get(id) || null;
    },
  };
  const register = (tag, id, value = '') => {
    const el = new FakeElement(tag, doc, id);
    el.value = value;
    byId.set(id, el);
    return el;
  };
  const app = register('main', 'hodei-change-app');
  const actor = register('input', 'actor', 'local');
  const reloadBtn = register('button', 'reload');
  const redoBtn = register('button', 'redo');
  const applyBtn = register('button', 'apply');
  const decisionBar = register('section', 'pending-decision');
  decisionBar.hidden = true;
  const summary = register('section', 'summary');
  const items = register('section', 'items');
  app.appendChild(actor);
  app.appendChild(reloadBtn);
  app.appendChild(redoBtn);
  app.appendChild(applyBtn);
  app.appendChild(decisionBar);
  app.appendChild(summary);
  app.appendChild(items);

  const requests = [];
  const win = {
    location: { pathname: `/hodei/changes/${encodeURIComponent(token)}` },
    localStorage,
  };
  const fetchFn = async (url, init = {}) => {
    const body = init.body ? JSON.parse(init.body) : null;
    requests.push({ url, method: init.method || 'GET', body });
    const res = await fetchImpl(url, init.method || 'GET', body);
    return {
      ok: res.ok !== false,
      status: res.status || (res.ok === false ? 500 : 200),
      async json() { return res.json; },
    };
  };

  vm.runInNewContext(changesJs, {
    window: win,
    document: doc,
    fetch: fetchFn,
    encodeURIComponent,
    decodeURIComponent,
    Date,
    JSON,
    console,
  });

  await flush();
  return { doc, app, actor, reloadBtn, redoBtn, applyBtn, decisionBar, summary, items, requests };
}

function previewPayload({
  token = 'tok-1',
  scope = 'project/demo',
  tenant = 'local',
  items,
}) {
  return {
    capability: 'hodei-boards/change-proposal@1',
    token,
    binding: { tenant, actor: 'local', scope },
    items: items || [
      {
        taskId: 'TASK-1',
        expectedRevision: 'rev-1a',
        currentRevision: 'rev-1a',
        proposedRevision: 'rev-1p',
        changedFields: ['status'],
        original: 'Estado: To Do',
        proposed: 'Estado: In Progress',
        current: 'Estado: To Do',
      },
      {
        taskId: 'TASK-2',
        expectedRevision: 'rev-2a',
        currentRevision: 'rev-2a',
        proposedRevision: 'rev-2p',
        changedFields: ['title'],
        original: 'Titulo: Beta',
        proposed: 'Titulo: Beta 2',
        current: 'Titulo: Beta',
      },
    ],
  };
}

test('AC1: edit two items with zero server writes, reload keeps both drafts and focus', async () => {
  const storage = createLocalStorage();
  const payload = previewPayload({});
  const ui = await mountApp({
    localStorage: storage,
    fetchImpl: async () => ({ json: payload }),
  });

  const editors = ui.items.querySelectorAll('[data-testid="change-item-draft"]');
  assert.equal(editors.length, 2);

  editors[0].focus();
  editors[0].value = 'Borrador local tarea 1';
  editors[0].setSelectionRange(8, 8);
  editors[0].dispatch('input');

  editors[1].focus();
  editors[1].value = 'Borrador local tarea 2';
  editors[1].setSelectionRange(5, 10);
  editors[1].dispatch('input');

  // Zero server writes on typing.
  const writeCalls = ui.requests.filter((r) => r.method !== 'GET');
  assert.equal(writeCalls.length, 0, `unexpected write calls: ${JSON.stringify(writeCalls)}`);

  // Clicking Releer prompts keep/discard decision before reloading.
  ui.reloadBtn.click();
  assert.equal(ui.decisionBar.hidden, false);
  const keepBtn = queryOne(ui.decisionBar, 'decision-keep');
  assert.ok(keepBtn, 'keep button must be visible');
  keepBtn.click();
  await flush();

  assert.equal(ui.decisionBar.hidden, true);
  const afterReload = ui.items.querySelectorAll('[data-testid="change-item-draft"]');
  assert.equal(afterReload[0].value, 'Borrador local tarea 1');
  assert.equal(afterReload[1].value, 'Borrador local tarea 2');
  assert.equal(ui.doc.activeElement, afterReload[1], 'focus must return to TASK-2 editor');
  assert.equal(afterReload[1].selectionStart, 5);
  assert.equal(afterReload[1].selectionEnd, 10);

  // Simulated full browser reload (fresh DOM, same localStorage).
  const reloadedUi = await mountApp({
    localStorage: storage,
    fetchImpl: async () => ({ json: payload }),
  });
  const afterPageReload = reloadedUi.items.querySelectorAll('[data-testid="change-item-draft"]');
  assert.equal(afterPageReload[0].value, 'Borrador local tarea 1');
  assert.equal(afterPageReload[1].value, 'Borrador local tarea 2');
  assert.equal(reloadedUi.doc.activeElement, afterPageReload[1]);
});

test('AC1: drafts are isolated by scope, task, and revision', async () => {
  const storage = createLocalStorage();
  const demoUi = await mountApp({
    token: 'tok-demo',
    localStorage: storage,
    fetchImpl: async () => ({ json: previewPayload({ token: 'tok-demo', scope: 'project/demo' }) }),
  });
  const demoEditors = demoUi.items.querySelectorAll('[data-testid="change-item-draft"]');
  demoEditors[0].value = 'Solo demo';
  demoEditors[0].dispatch('input');

  const otherUi = await mountApp({
    token: 'tok-other',
    localStorage: storage,
    fetchImpl: async () => ({ json: previewPayload({ token: 'tok-other', scope: 'project/other' }) }),
  });
  const otherEditors = otherUi.items.querySelectorAll('[data-testid="change-item-draft"]');
  assert.equal(otherEditors[0].value, 'Estado: In Progress', 'other scope must not leak demo draft');
});

test('AC1: discarding drafts requires explicit confirmation (per-item and on reload)', async () => {
  const storage = createLocalStorage();
  const payload = previewPayload({});
  const ui = await mountApp({
    localStorage: storage,
    fetchImpl: async () => ({ json: payload }),
  });

  const editors = ui.items.querySelectorAll('[data-testid="change-item-draft"]');
  editors[0].value = 'Edit 1';
  editors[0].dispatch('input');
  editors[1].value = 'Edit 2';
  editors[1].dispatch('input');

  // Per-item cancel keeps draft.
  const discardItemBtns = ui.items.querySelectorAll('[data-testid="change-item-discard-draft"]');
  discardItemBtns[0].click();
  assert.ok(queryOne(ui.items, 'change-item-discard-confirm'));
  queryOne(ui.items, 'change-item-cancel-discard').click();
  assert.equal(editors[0].value, 'Edit 1');

  // Per-item confirm discards only TASK-1.
  discardItemBtns[0].click();
  queryOne(ui.items, 'change-item-confirm-discard').click();
  assert.equal(editors[0].value, 'Estado: In Progress');
  assert.equal(editors[1].value, 'Edit 2');

  // Reload discard also requires confirmation before wiping TASK-2.
  ui.reloadBtn.click();
  assert.equal(ui.decisionBar.hidden, false);
  queryOne(ui.decisionBar, 'decision-discard').click();
  assert.ok(queryOne(ui.decisionBar, 'decision-discard-confirm'));
  queryOne(ui.decisionBar, 'decision-confirm-discard').click();
  await flush();

  const afterDiscard = ui.items.querySelectorAll('[data-testid="change-item-draft"]');
  assert.equal(afterDiscard[1].value, 'Titulo: Beta 2');
});

test('AC2: revision change requires comparison and redo preserves previous revision draft', async () => {
  const storage = createLocalStorage();
  let currentPayload = previewPayload({});
  const ui = await mountApp({
    localStorage: storage,
    fetchImpl: async (url, method) => {
      if (url.startsWith('/api/tasks/changes/redo') && method === 'POST') {
        return {
          json: previewPayload({
            token: 'tok-2',
            items: [
              {
                taskId: 'TASK-1',
                expectedRevision: 'rev-1b',
                currentRevision: 'rev-1b',
                proposedRevision: 'rev-1p2',
                changedFields: ['status'],
                original: 'Estado: Done',
                proposed: 'Estado: Review',
                current: 'Estado: Done',
              },
            ],
          }),
        };
      }
      return { json: currentPayload };
    },
  });

  const editors = ui.items.querySelectorAll('[data-testid="change-item-draft"]');
  editors[0].value = 'Mi borrador sobre rev-1a';
  editors[0].dispatch('input');

  // Server moves task revision to rev-1b while user keeps draft on rev-1a.
  currentPayload = previewPayload({
    items: [
      {
        taskId: 'TASK-1',
        expectedRevision: 'rev-1a',
        currentRevision: 'rev-1b',
        proposedRevision: 'rev-1p',
        changedFields: ['status'],
        original: 'Estado: To Do',
        proposed: 'Estado: In Progress',
        current: 'Estado: Done',
      },
    ],
  });
  ui.reloadBtn.click();
  queryOne(ui.decisionBar, 'decision-keep').click();
  await flush();

  const compareOnReload = queryOne(ui.items, 'draft-revision-compare');
  assert.ok(compareOnReload, 'revision mismatch must render comparison panel');
  assert.equal(compareOnReload.getAttribute('data-revision-mismatch'), 'true');
  assert.match(compareOnReload.textContent, /Mi borrador sobre rev-1a/);
  assert.match(compareOnReload.textContent, /rev-1b/);

  // Redo asks keep/discard first; keeping preserves rev-1a draft and compares against rev-1b.
  ui.redoBtn.click();
  assert.equal(ui.decisionBar.hidden, false);
  queryOne(ui.decisionBar, 'decision-keep').click();
  await flush();

  const compareAfterRedo = queryOne(ui.items, 'draft-revision-compare');
  assert.ok(compareAfterRedo, 'redo with previous revision draft must show comparison panel');
  assert.match(compareAfterRedo.textContent, /Mi borrador sobre rev-1a/);
  assert.ok(queryOne(compareAfterRedo, 'draft-compare-adopt'));
});

test('AC2: apply by token never sends or drops unprepared local draft', async () => {
  const storage = createLocalStorage();
  const payload = previewPayload({});
  const ui = await mountApp({
    localStorage: storage,
    fetchImpl: async (url, method) => {
      if (url.startsWith('/api/tasks/changes/apply') && method === 'POST') {
        return {
          json: {
            receipt: {
              confirmed: 1,
              rejected: 0,
              failed: 0,
              indeterminate: 0,
              items: [
                {
                  taskId: 'TASK-1',
                  state: 'confirmed',
                  receiptId: 'rcpt-1234',
                  resultingRevision: 'a'.repeat(64),
                  operationId: 'op-1',
                  expectedRevision: 'rev-1a',
                },
              ],
            },
            conflicts: [],
          },
        };
      }
      return { json: payload };
    },
  });

  const editors = ui.items.querySelectorAll('[data-testid="change-item-draft"]');
  editors[0].value = 'Borrador NO preparado';
  editors[0].dispatch('input');

  ui.applyBtn.click();
  await flush();

  const applyCall = ui.requests.find((r) => r.url.startsWith('/api/tasks/changes/apply'));
  assert.ok(applyCall, 'apply endpoint must be called');
  assert.deepEqual(applyCall.body, { token: 'tok-1', actor: 'local' });
  assert.match(ui.summary.textContent, /no se incluyeron en esta aplicación/);
  assert.ok(
    Object.values(storage.snapshot()).some((v) => v.includes('Borrador NO preparado')),
    'unprepared draft must remain preserved in localStorage after apply',
  );
});
