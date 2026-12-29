// Executable DOM/ARIA/CSS tests for Hodei change-proposal review UI (HDB-230).
// Runs directly with `node --test crates/hodei-boards/tests/changes_ui_a11y.test.mjs`.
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
    if (name === 'for') this.htmlFor = String(val);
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

  click() {
    this.dispatch('click');
  }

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
    const tagOnly = /^[a-zA-Z0-9]+$/.test(selector) ? selector.toUpperCase() : null;
    const matches = [];
    const visit = (node) => {
      for (const child of node.children) {
        if (attrMatch && child.getAttribute(attrMatch[1]) === attrMatch[2]) {
          matches.push(child);
        } else if (tagOnly && child.tagName === tagOnly) {
          matches.push(child);
        }
        visit(child);
      }
    };
    visit(this);
    return matches;
  }
}

function findById(root, id) {
  let found = null;
  const visit = (node) => {
    if (found) return;
    if (node.id === id) {
      found = node;
      return;
    }
    for (const child of node.children) visit(child);
  };
  visit(root);
  return found;
}

async function flush() {
  for (let i = 0; i < 6; i += 1) {
    await Promise.resolve();
  }
}

function contrastRatio(hexA, hexB) {
  const lum = (hex) => {
    const h = hex.replace('#', '');
    const full = h.length === 3 ? h.split('').map((c) => c + c).join('') : h;
    const rgb = [0, 2, 4].map((i) => {
      const v = parseInt(full.slice(i, i + 2), 16) / 255;
      return v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
    });
    return 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2];
  };
  const l1 = lum(hexA);
  const l2 = lum(hexB);
  return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
}

async function mountApp({ token = 'tok-ux', localStorage = createLocalStorage(), fetchImpl }) {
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
    addEventListener(type) {
      if (type === 'resize') {
        throw new Error('resize handler must not be registered to fetch data');
      }
    },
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

const LONG_REV_A = 'a'.repeat(64);
const LONG_REV_B = 'b'.repeat(64);
const LONG_REV_C = 'c'.repeat(64);
const LONG_REV_D = 'd'.repeat(64);

function twoTaskPreview() {
  return {
    capability: 'hodei-boards/change-proposal@1',
    token: 'tok-ux',
    binding: { tenant: 'local', actor: 'local', scope: 'project/ux' },
    items: [
      {
        taskId: 'TASK-1',
        expectedRevision: LONG_REV_A,
        currentRevision: LONG_REV_A,
        proposedRevision: LONG_REV_B,
        changedFields: ['status'],
        original: 'Estado: To Do\nDescripcion: original 1',
        proposed: 'Estado: In Progress\nDescripcion: propuesta 1',
        current: 'Estado: To Do\nDescripcion: vigente 1',
      },
      {
        taskId: 'TASK-2',
        expectedRevision: LONG_REV_C,
        currentRevision: LONG_REV_C,
        proposedRevision: LONG_REV_D,
        changedFields: ['title', 'status'],
        original: 'Titulo: Beta\nEstado: To Do',
        proposed: 'Titulo: Beta revisada\nEstado: Done',
        current: 'Titulo: Beta\nEstado: To Do',
      },
    ],
  };
}

test('AC1: CSP-safe, no innerHTML, responsive 320px CSS and no resize fetches', () => {
  assert.match(changesHtml, /<script src="\/hodei\/changes\.js"><\/script>/);
  assert.doesNotMatch(changesJs, /innerHTML|outerHTML|document\.write/);
  assert.doesNotMatch(changesHtml, /innerHTML|outerHTML|document\.write/);
  assert.doesNotMatch(changesJs, /addEventListener\(['"]resize['"]/);

  assert.match(changesHtml, /box-sizing:border-box/);
  assert.match(changesHtml, /overflow-wrap:anywhere/);
  assert.match(changesHtml, /min-width:0/);
  assert.match(changesHtml, /minmax\(min\(100%,18rem\),1fr\)/);
  assert.match(changesHtml, /@media \(max-width:30rem\)/);
  assert.match(changesHtml, /grid-template-columns:1fr/);
  assert.match(changesHtml, /:focus-visible\{outline:3px solid #0b57d0/);
  assert.match(changesHtml, /<label for="actor">Actor local:<\/label>/);
  assert.match(changesHtml, /role="toolbar" aria-label="Acciones de revisión"/);
  assert.match(changesHtml, /role="status" aria-live="polite" aria-atomic="true"/);
});

test('AC1: key foreground/background color pairs meet WCAG AA (>= 4.5:1)', () => {
  const pairs = [
    ['body', '#1b1b1b', '#fafafa'],
    ['meta on card', '#4a4a4a', '#fff'],
    ['meta on body', '#4a4a4a', '#fafafa'],
    ['pre code', '#f5f5f5', '#111'],
    ['confirmed on card', '#046a38', '#fff'],
    ['error on card', '#b00020', '#fff'],
    ['error on conflict', '#b00020', '#fff5f5'],
    ['error on compare', '#b00020', '#fff8ef'],
    ['draft badge', '#4d3500', '#fff8e1'],
    ['button text', '#1b1b1b', '#f2f2f2'],
  ];
  for (const [name, fg, bg] of pairs) {
    const ratio = contrastRatio(fg, bg);
    assert.ok(ratio >= 4.5, `${name} (${fg} on ${bg}) contrast ${ratio.toFixed(2)} < 4.5`);
  }
});

test('AC1 & AC2: two tasks expose accessible labels, descriptions, three revision-linked texts, and preserve focus on reload', async () => {
  const payload = twoTaskPreview();
  const ui = await mountApp({
    fetchImpl: async () => ({ json: payload }),
  });

  const articles = ui.items.querySelectorAll('[data-testid="change-item"]');
  assert.equal(articles.length, 2);

  const seenIds = new Set();
  for (let i = 0; i < articles.length; i += 1) {
    const item = payload.items[i];
    const article = articles[i];
    assert.equal(article.getAttribute('data-task-id'), item.taskId);

    const titleId = article.getAttribute('aria-labelledby');
    assert.ok(titleId && !seenIds.has(titleId), 'each task needs a unique aria-labelledby');
    seenIds.add(titleId);
    const titleEl = findById(article, titleId);
    assert.equal(titleEl?.textContent, item.taskId);

    const label = article.querySelectorAll('label')[0];
    const editor = article.querySelectorAll('[data-testid="change-item-draft"]')[0];
    assert.ok(label && editor);
    assert.equal(label.getAttribute('for'), editor.id);
    assert.match(label.textContent, new RegExp(item.taskId));

    const describedBy = (editor.getAttribute('aria-describedby') || '').split(/\s+/).filter(Boolean);
    assert.equal(describedBy.length, 2);
    for (const refId of describedBy) {
      assert.ok(findById(article, refId), `aria-describedby target ${refId} must exist inside task card`);
    }

    const versionCols = article.querySelectorAll('section');
    assert.equal(versionCols.length, 3);
    const headings = versionCols.map((c) => c.querySelectorAll('h4')[0].textContent);
    const pres = versionCols.map((c) => c.querySelectorAll('pre')[0]);
    assert.equal(headings[0], `Original (${item.expectedRevision})`);
    assert.equal(headings[1], `Propuesta (${item.proposedRevision})`);
    assert.equal(headings[2], `Vigente (${item.currentRevision})`);
    assert.equal(pres[0].textContent, item.original);
    assert.equal(pres[1].textContent, item.proposed);
    assert.equal(pres[2].textContent, item.current);
    for (const col of versionCols) {
      const hId = col.getAttribute('aria-labelledby');
      assert.ok(hId && findById(col, hId));
      const pre = col.querySelectorAll('pre')[0];
      assert.equal(pre.getAttribute('tabindex'), '0');
      assert.equal(pre.getAttribute('aria-labelledby'), hId);
    }

    const saveBtn = article.querySelectorAll('[data-testid="change-item-save-draft"]')[0];
    const discardBtn = article.querySelectorAll('[data-testid="change-item-discard-draft"]')[0];
    assert.equal(saveBtn.getAttribute('aria-label'), `Guardar borrador de ${item.taskId}`);
    assert.equal(discardBtn.getAttribute('aria-label'), `Descartar borrador de ${item.taskId}`);
  }

  // Focus TASK-2 editor, move caret, click Releer (browser blurs editor before click), verify focus & selection preserved.
  const editors = ui.items.querySelectorAll('[data-testid="change-item-draft"]');
  editors[1].focus();
  editors[1].setSelectionRange(3, 9);
  const requestsBefore = ui.requests.length;
  ui.reloadBtn.focus();
  ui.reloadBtn.click();
  await flush();

  assert.equal(ui.requests.length, requestsBefore + 1);
  const afterReload = ui.items.querySelectorAll('[data-testid="change-item-draft"]');
  assert.equal(ui.doc.activeElement, afterReload[1]);
  assert.equal(afterReload[1].selectionStart, 3);
  assert.equal(afterReload[1].selectionEnd, 9);
});

test('AC2: renderReceipt degrades confirmed entries without valid resultingRevision to indeterminate', async () => {
  const payload = twoTaskPreview();
  const validRev = '0123456789abcdef'.repeat(4);
  const ui = await mountApp({
    fetchImpl: async (url, method) => {
      if (url.startsWith('/api/tasks/changes/apply') && method === 'POST') {
        return {
          json: {
            receipt: {
              confirmed: 2,
              rejected: 0,
              failed: 0,
              indeterminate: 0,
              items: [
                {
                  taskId: 'TASK-1',
                  state: 'confirmed',
                  receiptId: 'rcpt-valid-1',
                  resultingRevision: validRev,
                  operationId: 'op-1',
                  expectedRevision: LONG_REV_A,
                },
                {
                  taskId: 'TASK-2',
                  state: 'confirmed',
                  receiptId: 'rcpt-missing-rev',
                  operationId: 'op-2',
                  expectedRevision: LONG_REV_C,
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

  ui.applyBtn.click();
  await flush();

  const cards = ui.items.querySelectorAll('[data-testid="change-item"]');
  assert.equal(cards.length, 2);

  const okStatus = findById(cards[0], cards[0].getAttribute('aria-describedby').split(/\s+/)[0]);
  assert.equal(okStatus.className, 'state-confirmed');
  assert.equal(okStatus.getAttribute('role'), 'status');
  assert.match(okStatus.textContent, new RegExp(validRev));

  const badStatus = findById(cards[1], cards[1].getAttribute('aria-describedby').split(/\s+/)[0]);
  assert.equal(badStatus.className, 'state-indeterminate');
  assert.equal(badStatus.getAttribute('role'), 'alert');
  assert.match(badStatus.textContent, /indeterminate/);
  assert.match(badStatus.textContent, /MISSING_RECEIPT_EVIDENCE/);

  assert.match(ui.summary.textContent, /Lote con elementos no confirmados/);
  assert.match(ui.summary.textContent, /confirmados 1/);
  assert.match(ui.summary.textContent, /indeterminados 1/);
  assert.notEqual(ui.summary.className, 'state-confirmed');
});
