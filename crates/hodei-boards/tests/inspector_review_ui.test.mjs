// Executable DOM/fetch tests for HDB-236 (UXLAB-I):
//   - AC1: open, compare, cancel and return to origin task with focus;
//          block confirmation when revision changes;
//          never query evidence/panels for closed cards.
//   - AC2: continue proposal after explicit redo, verify receipt;
//          redo is never labeled as undo ("deshacer").
// Runs directly with `node --test crates/hodei-boards/tests/inspector_review_ui.test.mjs`.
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

  dispatch(type) {
    const list = this.listeners.get(type) || [];
    for (const fn of list) fn({ type, target: this });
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

function mountChanges({ search = '', fetchHandler }) {
  const byId = new Map();
  const doc = {
    activeElement: null,
    createElement(tag) { return new FakeElement(tag, doc); },
    getElementById(id) { return byId.get(id) ?? null; },
  };
  for (const [id, tag] of [
    ['hodei-change-app', 'main'],
    ['actor', 'input'],
    ['back-to-origin', 'a'],
    ['reload', 'button'],
    ['redo', 'button'],
    ['apply', 'button'],
    ['redo-note', 'p'],
    ['origin-context', 'p'],
    ['pending-decision', 'section'],
    ['summary', 'section'],
    ['items', 'section'],
  ]) {
    const node = new FakeElement(tag, doc, id);
    if (id === 'actor') node.value = 'alice';
    if (id === 'back-to-origin' || id === 'origin-context' || id === 'pending-decision') {
      node.hidden = true;
    }
    byId.set(id, node);
  }
  byId.get('redo').textContent = 'Rehacer propuesta';
  byId.get('redo').setAttribute('aria-describedby', 'redo-note');

  const calls = [];
  const win = {
    location: { pathname: '/hodei/changes/tok-1', search },
    localStorage: createLocalStorage(),
    fetch(url, init) {
      calls.push({ url, method: init?.method || 'GET', body: init?.body });
      return Promise.resolve(fetchHandler(url, init));
    },
  };

  const sandbox = { window: win, document: doc, fetch: win.fetch, console };
  vm.runInNewContext(changesJs, sandbox, { filename: 'changes.js' });
  return { doc, byId, calls };
}

async function flush() {
  for (let i = 0; i < 6; i += 1) {
    await new Promise((resolve) => setImmediate(resolve));
  }
}

function jsonRes(body, status = 200) {
  return { ok: status >= 200 && status < 300, status, json: async () => body };
}

const REV_A = 'a'.repeat(64);
const REV_B = 'b'.repeat(64);
const REV_C = 'c'.repeat(64);

test('AC1: origin context return link preserves task/focus and fails closed on unsafe returnTo', async () => {
  const safe = mountChanges({
    search: '?returnTo=/board&task=TASK-1&focus=card-TASK-1',
    fetchHandler: () => jsonRes({
      binding: { tenant: 'local', scope: 'demo' },
      items: [{
        taskId: 'TASK-1',
        expectedRevision: REV_A,
        currentRevision: REV_A,
        proposedRevision: REV_B,
        changedFields: ['title'],
        original: 'old',
        proposed: 'new',
        current: 'old',
      }],
    }),
  });
  await flush();

  const back = safe.byId.get('back-to-origin');
  assert.equal(back.hidden, false);
  assert.equal(back.href, '/board?task=TASK-1&focus=card-TASK-1');
  assert.match(safe.byId.get('origin-context').textContent, /TASK-1/);
  assert.match(safe.byId.get('origin-context').textContent, /card-TASK-1/);

  const unsafe = mountChanges({
    search: '?returnTo=https://evil.example/steal&task=TASK-1&focus=card-TASK-1',
    fetchHandler: () => jsonRes({ binding: { tenant: 'local', scope: 'demo' }, items: [] }),
  });
  await flush();
  assert.equal(unsafe.byId.get('back-to-origin').href, '/board?task=TASK-1&focus=card-TASK-1');
});

test('AC1: lazy inspector does not fetch panels/evidence for closed cards and restores focus on close', async () => {
  const { doc, byId, calls } = mountChanges({
    search: '?returnTo=/board&task=TASK-1',
    fetchHandler: (url) => {
      if (url.includes('/panels')) {
        return jsonRes({
          context: { meta: { status: 'complete', revision: REV_A } },
          eligibility: { meta: { status: 'complete', revision: REV_A }, section: { verdict: 'eligible' } },
          evidence: { meta: { status: 'complete', source: 'local-evidence-store', revision: REV_A } },
        });
      }
      return jsonRes({
        binding: { tenant: 'local', scope: 'demo' },
        items: [{
          taskId: 'TASK-1',
          expectedRevision: REV_A,
          currentRevision: REV_A,
          proposedRevision: REV_B,
          changedFields: ['title'],
          original: 'old',
          proposed: 'new',
          current: 'old',
        }],
      });
    },
  });
  await flush();

  // Closed card: zero calls to /panels or evidence.
  assert.equal(calls.filter((c) => c.url.includes('/panels')).length, 0);

  const toggle = byId.get('items').querySelectorAll('[data-testid="inspector-toggle"]')[0];
  assert.equal(toggle.getAttribute('aria-expanded'), 'false');

  // Open inspector: fetches panels once with include list.
  toggle.click();
  await flush();
  const panelCalls = calls.filter((c) => c.url.includes('/panels'));
  assert.equal(panelCalls.length, 1);
  assert.match(panelCalls[0].url, /include=context,eligibility,evidence,dossier,criteria,claim/);
  assert.equal(toggle.getAttribute('aria-expanded'), 'true');

  const panel = byId.get('items').querySelectorAll('[data-testid="inspector-panel"]')[0];
  assert.equal(panel.hidden, false);
  assert.match(panel.textContent, /local-evidence-store/);
  assert.match(panel.textContent, /eligible/);

  // Close inspector: restores focus to toggle without re-fetching.
  toggle.click();
  assert.equal(panel.hidden, true);
  assert.equal(toggle.getAttribute('aria-expanded'), 'false');
  assert.equal(doc.activeElement, toggle);

  // Reopen uses cache: still only 1 fetch.
  toggle.click();
  await flush();
  assert.equal(calls.filter((c) => c.url.includes('/panels')).length, 1);
});

test('AC1 & AC2: revision mismatch blocks apply until explicit redo; receipt renders cleanly', async () => {
  let applyCalls = 0;
  let redoCalls = 0;
  const { byId } = mountChanges({
    search: '?returnTo=/board&task=TASK-1&focus=card-TASK-1',
    fetchHandler: (url) => {
      if (url.includes('/api/tasks/changes/redo')) {
        redoCalls += 1;
        return jsonRes({
          token: 'tok-2',
          binding: { tenant: 'local', scope: 'demo' },
          items: [{
            taskId: 'TASK-1',
            expectedRevision: REV_B,
            currentRevision: REV_B,
            proposedRevision: REV_C,
            changedFields: ['title'],
            original: 'current',
            proposed: 'next',
            current: 'current',
          }],
        });
      }
      if (url.includes('/api/tasks/changes/apply')) {
        applyCalls += 1;
        return jsonRes({
          receipt: {
            items: [{
              taskId: 'TASK-1',
              state: 'confirmed',
              receiptId: 'rcpt-123',
              operationId: 'op-1',
              expectedRevision: REV_B,
              resultingRevision: REV_C,
            }],
          },
        });
      }
      return jsonRes({
        binding: { tenant: 'local', scope: 'demo' },
        items: [{
          taskId: 'TASK-1',
          expectedRevision: REV_A,
          currentRevision: REV_B,
          proposedRevision: REV_C,
          changedFields: ['title'],
          original: 'old',
          proposed: 'next',
          current: 'current',
          conflict: {
            code: 'TASK_CHANGED',
            taskId: 'TASK-1',
            original: 'old',
            proposed: 'next',
            current: 'current',
            expectedRevision: REV_A,
            currentRevision: REV_B,
            preservedCandidate: true,
            canRedo: true,
          },
        }],
      });
    },
  });
  await flush();

  const applyBtn = byId.get('apply');
  assert.equal(applyBtn.disabled, true);
  assert.equal(applyBtn.getAttribute('aria-disabled'), 'true');
  assert.match(byId.get('summary').textContent, /bloqueada/i);

  // Clicking apply while blocked must NOT issue POST /api/tasks/changes/apply.
  applyBtn.click();
  await flush();
  assert.equal(applyCalls, 0);

  // Explicit redo refreshes token & revisions, unlocking apply.
  byId.get('redo').click();
  await flush();
  assert.equal(redoCalls, 1);
  assert.equal(applyBtn.disabled, false);
  assert.match(byId.get('summary').textContent, /no deshace/i);

  applyBtn.click();
  await flush();
  assert.equal(applyCalls, 1);
  assert.match(byId.get('items').textContent, /rcpt-123/);
  assert.match(byId.get('items').textContent, new RegExp(REV_C));
});

test('AC2: redo button and help note never label redo as undo ("deshacer")', () => {
  const redoMatch = changesHtml.match(/<button[^>]*id="redo"[^>]*>([^<]+)<\/button>/i);
  assert.ok(redoMatch, 'redo button must exist');
  assert.equal(redoMatch[1].trim(), 'Rehacer propuesta');
  assert.doesNotMatch(redoMatch[1], /\bdeshacer\b|\bundo\b/i);

  const noteMatch = changesHtml.match(/id="redo-note"[^>]*>([^<]+)</i);
  assert.ok(noteMatch, 'redo explanatory note must exist');
  assert.match(noteMatch[1], /no deshace cambios/i);
});
