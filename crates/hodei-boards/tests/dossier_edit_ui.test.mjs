// Executable DOM/fetch tests for HDB-242 (UXLAB-S05):
//   - AC1/budget: 5 tabs (Detalle, Ejecución, Relaciones, Conversación, Expediente);
//                 Expediente and attachments stay deferred until opening that tab.
//   - AC2: Escape preserves draft keyed by actor AND scope; switching actor isolates
//          drafts; reopening on a new revision shows comparison before saving.
// Runs with `node --test crates/hodei-boards/tests/dossier_edit_ui.test.mjs`.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const changesHtml = fs.readFileSync(
  path.join(__dirname, '../assets/hodei/changes.html'),
  'utf8',
);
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
  };
}

class FakeElement {
  constructor(tag, doc, id = '') {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
    this.id = id;
    this.htmlFor = '';
    this.className = '';
    this.value = '';
    this.type = '';
    this.href = '';
    this.hidden = false;
    this.disabled = false;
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
    if (name === 'for') this.htmlFor = String(val);
    if (name === 'href') this.href = String(val);
    if (name === 'disabled') this.disabled = true;
  }
  removeAttribute(name) {
    this.attrs.delete(name);
    if (name === 'disabled') this.disabled = false;
  }
  getAttribute(name) {
    if (name === 'id' && this.id) return this.id;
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
  dispatch(type, extra = {}) {
    const list = this.listeners.get(type) || [];
    for (const fn of list) fn({ type, target: this, ...extra });
  }
  click() { this.dispatch('click'); }
  focus() {
    const prev = this.ownerDocument.activeElement;
    if (prev && prev !== this) prev.dispatch('blur');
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

function mountChanges({ localStorage, fetchHandler }) {
  const byId = new Map();
  const doc = {
    activeElement: null,
    getElementById(id) { return byId.get(id) || null; },
    createElement(tag) { return new FakeElement(tag, doc); },
  };
  for (const id of [
    'hodei-change-app', 'actor', 'back-to-origin', 'reload', 'redo',
    'apply', 'redo-note', 'origin-context', 'pending-decision', 'summary', 'items',
  ]) {
    const node = new FakeElement('div', doc, id);
    if (id === 'actor') node.value = 'alice';
    byId.set(id, node);
  }
  const calls = [];
  const win = {
    location: { pathname: '/hodei/changes/tok-s05', search: '' },
    localStorage: localStorage || createLocalStorage(),
    fetch(url, init) {
      calls.push({ url, method: (init && init.method) || 'GET' });
      return Promise.resolve(fetchHandler(url, init));
    },
  };
  vm.runInNewContext(changesJs, { window: win, document: doc, fetch: win.fetch, console });
  return { byId, calls, localStorage: win.localStorage };
}

function jsonRes(body, status = 200) {
  return { ok: status >= 200 && status < 300, status, json: async () => body };
}

async function flush() {
  for (let i = 0; i < 8; i += 1) await Promise.resolve();
}

test('HDB-242: five tabs defer Expediente and attachments until opened', async () => {
  const { byId, calls } = mountChanges({
    fetchHandler: (url) => {
      if (url.includes('/dossier?view=tabs')) {
        return jsonRes({
          dossier: {
            loaded: true,
            status: 'complete',
            evidenceCount: 2,
            attachmentsCount: 1,
            dossierRevision: 'rev-1',
          },
          detail: { acceptanceCriteria: [], definitionOfDone: [], unknownFieldKeys: ['custom_field'] },
          relations: { subtasks: ['TASK-2'], dependencies: [] },
          conversation: { comments: [], questions: [] },
        });
      }
      if (url.includes('/panels')) {
        return jsonRes({
          eligibility: { meta: { status: 'complete', revision: 'rev-1' }, section: { verdict: 'eligible' } },
          evidence: { meta: { status: 'complete', source: 'local-evidence-store', revision: 'rev-1' } },
          context: { meta: { status: 'complete', revision: 'rev-1' } },
        });
      }
      return jsonRes({
        binding: { tenant: 'local', scope: 'proj-a' },
        items: [{
          taskId: 'TASK-1',
          expectedRevision: 'rev-1',
          currentRevision: 'rev-1',
          original: 'original',
          proposed: 'proposed',
          changedFields: ['notes'],
        }],
      });
    },
  });
  await flush();

  const toggle = byId.get('items').querySelectorAll('[data-testid="inspector-toggle"]')[0];
  toggle.click();
  await flush();

  // Five tabs exist.
  const panel = byId.get('items').querySelectorAll('[data-testid="inspector-panel"]')[0];
  for (const tabId of ['detail', 'execution', 'relations', 'conversation', 'dossier']) {
    assert.equal(panel.querySelectorAll(`[data-testid="inspector-tab-${tabId}"]`).length, 1);
  }
  // Expediente and attachments are NOT fetched yet.
  assert.equal(calls.filter((c) => c.url.includes('/dossier?view=tabs')).length, 0);

  // Clicking Expediente lazily fetches it once and caches it.
  const dossierTab = panel.querySelectorAll('[data-testid="inspector-tab-dossier"]')[0];
  dossierTab.click();
  await flush();
  assert.equal(calls.filter((c) => c.url.includes('/dossier?view=tabs')).length, 1);
  assert.match(panel.textContent, /adjuntos: 1/);
  assert.match(panel.textContent, /evidencia: 2/);

  // Clicking Detail and back to Expediente uses cache (still 1 fetch).
  panel.querySelectorAll('[data-testid="inspector-tab-detail"]')[0].click();
  dossierTab.click();
  await flush();
  assert.equal(calls.filter((c) => c.url.includes('/dossier?view=tabs')).length, 1);
});

test('HDB-242 AC2: Escape preserves draft by actor and scope, and new revision compares before saving', async () => {
  const storage = createLocalStorage();
  const baseFetch = (revCurrent) => () => jsonRes({
    binding: { tenant: 'local', scope: 'proj-a' },
    items: [{
      taskId: 'TASK-1',
      expectedRevision: 'rev-1',
      currentRevision: revCurrent,
      original: 'base',
      proposed: 'proposed',
      changedFields: ['notes'],
    }],
  });

  // Alice edits and presses Escape -> draft saved under alice+scope.
  const aliceApp = mountChanges({ localStorage: storage, fetchHandler: baseFetch('rev-1') });
  await flush();
  aliceApp.byId.get('actor').value = 'alice';
  const aliceEditor = aliceApp.byId.get('items').querySelectorAll('[data-testid="change-item-draft"]')[0];
  aliceEditor.value = 'alice unsaved draft';
  aliceEditor.dispatch('keydown', { key: 'Escape' });
  assert.match(aliceApp.byId.get('summary').textContent, /Esc conserva el borrador para alice/);

  // Bob opens the same task/scope -> must NOT see Alice's draft.
  const bobApp = mountChanges({ localStorage: storage, fetchHandler: baseFetch('rev-1') });
  bobApp.byId.get('actor').value = 'bob';
  bobApp.byId.get('reload').click();
  await flush();
  const bobEditor = bobApp.byId.get('items').querySelectorAll('[data-testid="change-item-draft"]')[0];
  assert.equal(bobEditor.value, 'proposed');

  // Alice reopens on a NEW revision (rev-2) -> draft is recovered and comparison box is shown before saving.
  const aliceReopen = mountChanges({ localStorage: storage, fetchHandler: baseFetch('rev-2') });
  aliceReopen.byId.get('actor').value = 'alice';
  aliceReopen.byId.get('reload').click();
  await flush();
  const reopenEditor = aliceReopen.byId.get('items').querySelectorAll('[data-testid="change-item-draft"]')[0];
  assert.equal(reopenEditor.value, 'alice unsaved draft');
  const compareBox = aliceReopen.byId.get('items').querySelectorAll('[data-testid="draft-revision-compare"]')[0];
  assert.ok(compareBox, 'expected revision compare box before saving');
  assert.match(compareBox.textContent, /rev-1/);
  assert.match(compareBox.textContent, /rev-2/);
  assert.equal(aliceReopen.byId.get('apply').disabled, true);
  assert.match(changesHtml, /inspector-tabs/);
});
