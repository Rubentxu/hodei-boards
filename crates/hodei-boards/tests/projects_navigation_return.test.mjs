// HDB-232 (UXLAB-H) contract tests for board <-> parallel-projects navigation
// and return-state preservation in assets/hodei/projects.js and projects.html.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

const here = dirname(fileURLToPath(import.meta.url));
const htmlPath = join(here, '../assets/hodei/projects.html');
const scriptPath = join(here, '../assets/hodei/projects.js');
const htmlSource = readFileSync(htmlPath, 'utf8');
const scriptSource = readFileSync(scriptPath, 'utf8');

function jsonResponse(status, body) {
  return {
    ok: status >= 200 && status < 300,
    status,
    json: async () => body,
  };
}

function flush() {
  return new Promise((resolve) => setTimeout(resolve, 0));
}

function createHarness(options = {}) {
  const listeners = new WeakMap();
  const byId = new Map();
  let activeElement = null;

  function makeElement(tag, id = '') {
    const attrs = new Map();
    const children = [];
    const node = {
      tagName: tag.toUpperCase(),
      id,
      className: '',
      value: '',
      type: '',
      hidden: false,
      parentNode: null,
      children,
      _text: '',
      get textContent() {
        if (children.length === 0) return this._text;
        return this._text + children.map((c) => c.textContent).join('');
      },
      set textContent(val) {
        this._text = val === null || val === undefined ? '' : String(val);
        children.forEach((c) => { c.parentNode = null; });
        children.length = 0;
      },
      setAttribute(name, val) {
        attrs.set(name, String(val));
      },
      getAttribute(name) {
        return attrs.has(name) ? attrs.get(name) : null;
      },
      removeAttribute(name) {
        attrs.delete(name);
      },
      appendChild(child) {
        child.parentNode = this;
        children.push(child);
        return child;
      },
      replaceWith(replacement) {
        if (!this.parentNode) return;
        const idx = this.parentNode.children.indexOf(this);
        if (idx >= 0) {
          this.parentNode.children[idx] = replacement;
          replacement.parentNode = this.parentNode;
          this.parentNode = null;
        }
      },
      addEventListener(type, fn) {
        if (!listeners.has(this)) listeners.set(this, new Map());
        const map = listeners.get(this);
        if (!map.has(type)) map.set(type, []);
        map.get(type).push(fn);
      },
      dispatch(type, event = {}) {
        const map = listeners.get(this);
        if (!map || !map.has(type)) return;
        const ev = { type, target: this, preventDefault() {}, ...event };
        for (const fn of map.get(type)) fn(ev);
      },
      click() {
        this.dispatch('click');
      },
      focus() {
        activeElement = this;
      },
      querySelectorAll(selector) {
        const out = [];
        const walk = (current) => {
          for (const child of current.children) {
            if (matches(child, selector)) out.push(child);
            walk(child);
          }
        };
        walk(this);
        return out;
      },
      querySelector(selector) {
        return this.querySelectorAll(selector)[0] || null;
      },
    };
    if (id) byId.set(id, node);
    return node;
  }

  function matches(node, selector) {
    const attrMatch = /^\[([a-zA-Z0-9_-]+)="([^"]+)"\]$/.exec(selector);
    if (attrMatch) {
      return node.getAttribute(attrMatch[1]) === attrMatch[2];
    }
    return false;
  }

  makeElement('main', 'hodei-projects-app');
  const actorInput = makeElement('input', 'actor');
  const rootsInput = makeElement('textarea', 'project-roots');
  const loadButton = makeElement('button', 'load');
  const summary = makeElement('p', 'summary');
  const detailRoot = makeElement('section', 'detail');
  const lanesRoot = makeElement('section', 'lanes');
  const backToBoardLink = makeElement('a', 'back-to-board');
  backToBoardLink.setAttribute('href', '/board');
  const navBoardLink = makeElement('a', 'nav-board');
  navBoardLink.setAttribute('href', '/board');
  const navToggle = makeElement('button', 'nav-toggle');
  navToggle.setAttribute('aria-expanded', 'false');
  const navLinks = makeElement('div', 'nav-links');
  navLinks.hidden = true;

  const storage = new Map(Object.entries(options.storage || {}));
  const fetchCalls = [];
  const fetchImpl = async (url) => {
    fetchCalls.push(url);
    if (options.fetch) return options.fetch(url);
    return jsonResponse(200, { lanes: [] });
  };

  const windowObj = {
    location: { search: options.search || '' },
    localStorage: {
      getItem: (k) => (storage.has(k) ? storage.get(k) : null),
      setItem: (k, v) => { storage.set(k, String(v)); },
      removeItem: (k) => { storage.delete(k); },
    },
  };

  const documentObj = {
    getElementById: (id) => byId.get(id) || null,
    createElement: (tag) => makeElement(tag),
    createTextNode: (text) => {
      const node = makeElement('#text');
      node._text = String(text);
      return node;
    },
    get activeElement() {
      return activeElement;
    },
  };

  const context = vm.createContext({
    window: windowObj,
    document: documentObj,
    fetch: fetchImpl,
    URLSearchParams,
    JSON,
    Promise,
    Error,
    setTimeout,
    clearTimeout,
  });

  vm.runInContext(scriptSource, context, { filename: 'projects.js' });

  return {
    actorInput,
    rootsInput,
    loadButton,
    summary,
    detailRoot,
    lanesRoot,
    backToBoardLink,
    navBoardLink,
    navToggle,
    navLinks,
    storage,
    fetchCalls,
    getActiveElement: () => activeElement,
  };
}

function makeHomonymTask({ laneId, taskId, title, displayName, repo }) {
  const stableKey = `local/git/Acme/${laneId}/${taskId}`;
  return {
    taskId,
    title,
    status: 'To Do',
    stableKey,
    deepLink: `boards://local/Acme/${laneId}/${taskId}`,
    accessibleLabel: `${taskId} ${title} en ${displayName} (${laneId})`,
    scope: { account: 'local', sourceId: 'git', projectId: 'Acme' },
    claimRole: { state: 'free' },
    repository: repo,
  };
}

test('AC1: unknown actor is requested before loading and triggers zero fetches', async () => {
  const h = createHarness({
    search: '?from=%2Fboard&task=TASK-2&status=To%20Do&text=beta',
  });
  await flush();
  assert.equal(h.fetchCalls.length, 0, 'must not fetch without actor on entry');
  assert.ok(h.summary.textContent.includes('actor'), `expected actor prompt, got: ${h.summary.textContent}`);

  h.loadButton.click();
  await flush();
  assert.equal(h.fetchCalls.length, 0, 'must not fetch without actor on Load click');
  assert.equal(h.getActiveElement(), h.actorInput, 'focus should move to actor input');
});

test('AC1: board to projects and return preserves filter, task, stableKey, and focus without reloading on nav toggle', async () => {
  const taskA = makeHomonymTask({
    laneId: 'lane-a',
    taskId: 'TASK-2',
    title: 'Beta work',
    displayName: 'Acme',
    repo: '/tmp/acme-a',
  });
  const laneA = {
    laneId: 'lane-a',
    displayName: 'Acme',
    isHomonym: false,
    accessibleLabel: 'Acme (lane-a)',
    repository: '/tmp/acme-a',
    git: { state: 'confirmed', refs: [] },
    boards: { state: 'pending', pendingItems: 1 },
    tasks: [taskA],
  };

  const h = createHarness({
    search: '?from=%2Fboard&actor=alice&task=TASK-2&status=To%20Do&text=beta&focus=TASK-2',
    fetch: (url) => {
      if (url.startsWith('/api/work/projects/detail?')) {
        return jsonResponse(200, taskA);
      }
      return jsonResponse(200, { lanes: [laneA] });
    },
  });
  await flush();
  await flush();

  // Filter forwarded to server API calls.
  assert.ok(h.fetchCalls.length >= 2, `expected projects + detail calls, got ${h.fetchCalls.length}`);
  const loadParams = new URLSearchParams(h.fetchCalls[0].split('?')[1]);
  assert.equal(loadParams.get('actor'), 'alice');
  assert.equal(loadParams.get('status'), 'To Do');
  assert.equal(loadParams.get('text'), 'beta');

  // Detail restored and return link carries task, key, focus, and filter.
  assert.ok(h.detailRoot.textContent.includes('Beta work'));
  const returnHref = h.backToBoardLink.getAttribute('href');
  assert.ok(returnHref.startsWith('/board?'), `unexpected return href: ${returnHref}`);
  const returnParams = new URLSearchParams(returnHref.split('?')[1]);
  assert.equal(returnParams.get('task'), 'TASK-2');
  assert.equal(returnParams.get('key'), taskA.stableKey);
  assert.equal(returnParams.get('focus'), 'TASK-2');
  assert.equal(returnParams.get('status'), 'To Do');
  assert.equal(returnParams.get('text'), 'beta');
  assert.equal(h.navBoardLink.getAttribute('href'), returnHref);

  // Opening/closing optional navigation issues zero corpus reloads.
  const callsBeforeNav = h.fetchCalls.length;
  h.navToggle.click();
  assert.equal(h.navLinks.hidden, false);
  assert.equal(h.navToggle.getAttribute('aria-expanded'), 'true');
  h.navToggle.click();
  assert.equal(h.navLinks.hidden, true);
  assert.equal(h.navToggle.getAttribute('aria-expanded'), 'false');
  assert.equal(h.fetchCalls.length, callsBeforeNav, 'toggling nav must not reload corpus');

  // Independent Git and Boards states stay visible.
  assert.ok(h.lanesRoot.querySelector('[data-testid="lane-git"]').textContent.includes('Git: confirmed'));
  assert.ok(h.lanesRoot.querySelector('[data-testid="lane-boards"]').textContent.includes('Boards: pending'));
});

test('AC1: unsafe return routes fail closed to /board', async () => {
  for (const badFrom of ['https://evil.example/x', '//evil.example', '/unknown-route']) {
    const h = createHarness({
      search: `?from=${encodeURIComponent(badFrom)}&task=TASK-1`,
    });
    const href = h.backToBoardLink.getAttribute('href');
    assert.ok(href.startsWith('/board?'), `unsafe from=${badFrom} produced ${href}`);
  }
});

test('AC2: homonym taskId ambiguity refuses to guess; pinned stableKey opens exact destination', async () => {
  const taskA = makeHomonymTask({
    laneId: 'lane-a',
    taskId: 'TASK-1',
    title: 'Alpha in A',
    displayName: 'Acme',
    repo: '/tmp/acme-a',
  });
  const taskB = makeHomonymTask({
    laneId: 'lane-b',
    taskId: 'TASK-1',
    title: 'Alpha in B',
    displayName: 'Acme',
    repo: '/tmp/acme-b',
  });
  const lanes = [
    {
      laneId: 'lane-a',
      displayName: 'Acme',
      isHomonym: true,
      accessibleLabel: 'Acme (lane-a)',
      repository: '/tmp/acme-a',
      git: { state: 'confirmed', refs: [] },
      boards: { state: 'clear', pendingItems: 0 },
      tasks: [taskA],
    },
    {
      laneId: 'lane-b',
      displayName: 'Acme',
      isHomonym: true,
      accessibleLabel: 'Acme (lane-b)',
      repository: '/tmp/acme-b',
      git: { state: 'not_recorded', refs: [] },
      boards: { state: 'pending', pendingItems: 2 },
      tasks: [taskB],
    },
  ];

  // Unpinned taskId matching both homonyms must NOT auto-open either.
  const hAmbig = createHarness({
    search: '?from=%2Fboard&actor=alice&task=TASK-1',
    fetch: () => jsonResponse(200, { lanes }),
  });
  await flush();
  await flush();
  assert.equal(
    hAmbig.fetchCalls.filter((u) => u.startsWith('/api/work/projects/detail?')).length,
    0,
    'ambiguous homonym taskId must not guess a destination'
  );
  assert.ok(hAmbig.detailRoot.textContent.includes('Ninguna tarea abierta'));

  // Pinned stableKey opens exactly lane B.
  const hPinned = createHarness({
    search: `?from=%2Fboard&actor=alice&task=TASK-1&key=${encodeURIComponent(taskB.stableKey)}`,
    fetch: (url) => {
      if (url.startsWith('/api/work/projects/detail?')) {
        return jsonResponse(200, taskB);
      }
      return jsonResponse(200, { lanes });
    },
  });
  await flush();
  await flush();
  assert.ok(hPinned.detailRoot.textContent.includes('Alpha in B'));
  assert.ok(!hPinned.detailRoot.textContent.includes('Alpha in A'));
});

test('AC2: projects.html preserves navigation links to board, my-work, docs, decisions, milestones, and trash', () => {
  for (const href of ['/board', '/my-work', '/documentation', '/decisions', '/milestones', '/archived']) {
    assert.ok(htmlSource.includes(`href="${href}"`), `missing navigation link ${href}`);
  }
  assert.ok(htmlSource.includes('data-testid="nav-toggle"'));
  assert.ok(htmlSource.includes('data-testid="workspace-nav"'));
});
