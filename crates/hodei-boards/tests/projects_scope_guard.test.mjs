// HDB-225 unit/contract tests for assets/hodei/projects.js.
// Runs the real client script in a minimal DOM + fake fetch harness
// to deterministically test out-of-order responses, scope invalidation,
// 503 handling, focus restoration, stableKey preservation, and request budget.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import vm from 'node:vm';

const here = dirname(fileURLToPath(import.meta.url));
const scriptPath = join(here, '../assets/hodei/projects.js');
const scriptSource = readFileSync(scriptPath, 'utf8');

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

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

  const app = makeElement('main', 'hodei-projects-app');
  if (options.accountAttr) app.setAttribute('data-account', options.accountAttr);
  const accountInput = options.withAccountInput ? makeElement('input', 'account') : null;
  const actorInput = makeElement('input', 'actor');
  const rootsInput = makeElement('textarea', 'project-roots');
  const loadButton = makeElement('button', 'load');
  const summary = makeElement('p', 'summary');
  const detailRoot = makeElement('section', 'detail');
  const lanesRoot = makeElement('section', 'lanes');

  const storage = new Map(Object.entries(options.storage || {}));
  const fetchCalls = [];
  const fetchImpl = options.fetch || (async (url) => {
    fetchCalls.push(url);
    return jsonResponse(200, { lanes: [] });
  });

  const windowObj = {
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
    set activeElement(el) {
      activeElement = el;
    },
  };

  const context = {
    window: windowObj,
    document: documentObj,
    URLSearchParams,
    fetch: (url, init) => {
      fetchCalls.push({ url, init });
      return fetchImpl(url, init);
    },
    console,
  };

  vm.runInNewContext(scriptSource, context, { filename: scriptPath });

  return {
    app,
    accountInput,
    actorInput,
    rootsInput,
    loadButton,
    summary,
    detailRoot,
    lanesRoot,
    storage,
    fetchCalls,
    getActiveElement: () => activeElement,
    setActiveElement: (el) => { activeElement = el; },
  };
}

function makeLane({ laneId, account, sourceId, projectId, displayName, repository, taskId, title, isHomonym = true }) {
  const stableKey = `${account}/${sourceId}/${projectId}/${taskId}`;
  const accessibleLabel = `${taskId} ${title} en ${displayName} (cuenta ${account}, fuente ${sourceId}, lane ${laneId})`;
  return {
    laneId,
    displayName,
    isHomonym,
    repository,
    accessibleLabel: `${displayName} (cuenta ${account}, fuente ${sourceId}, lane ${laneId})`,
    git: { state: 'confirmed', refs: [] },
    boards: { state: 'clean', pendingItems: 0 },
    tasks: [{
      taskId,
      title,
      stableKey,
      accessibleLabel,
      scope: { account, sourceId, projectId },
      status: 'To Do',
      deepLink: `/tasks?task=${taskId}`,
    }],
  };
}

test('AC1: inverted load responses for homonym scopes keep only B and focus its key', async () => {
  const loadA = deferred();
  const loadB = deferred();
  const detailB = deferred();
  const laneA = makeLane({
    laneId: 'lane-a',
    account: 'acct-a',
    sourceId: 'src-a',
    projectId: 'acme',
    displayName: 'Acme',
    repository: '/tmp/acme-a',
    taskId: 'TASK-1',
    title: 'Alpha homonym',
  });
  const laneB = makeLane({
    laneId: 'lane-b',
    account: 'acct-b',
    sourceId: 'src-b',
    projectId: 'acme',
    displayName: 'Acme',
    repository: '/tmp/acme-b',
    taskId: 'TASK-1',
    title: 'Beta homonym',
  });
  const taskB = laneB.tasks[0];

  const h = createHarness({
    storage: {
      'hodei-boards:parallel-work:actor': 'alice',
      'hodei-boards:parallel-work:roots': '/tmp/acme-b',
      'hodei-boards:parallel-work:selected': taskB.stableKey,
    },
    fetch: (url) => {
      if (url.startsWith('/api/work/projects/detail?')) {
        return detailB.promise;
      }
      if (url.includes('actor=alice-a')) return loadA.promise;
      if (url.includes('actor=alice-b')) return loadB.promise;
      return Promise.resolve(jsonResponse(200, { lanes: [] }));
    },
  });

  // Trigger A first, then switch to B before A resolves.
  h.storage.set('hodei-boards:parallel-work:selected', taskB.stableKey);
  h.actorInput.value = 'alice-a';
  h.actorInput.dispatch('input');
  h.rootsInput.value = '/tmp/acme-a';
  h.rootsInput.dispatch('input');
  h.loadButton.click();

  h.actorInput.value = 'alice-b';
  h.actorInput.dispatch('input');
  h.rootsInput.value = '/tmp/acme-b';
  h.rootsInput.dispatch('input');
  h.storage.set('hodei-boards:parallel-work:selected', taskB.stableKey);
  h.loadButton.click();

  // Resolve B before A.
  loadB.resolve(jsonResponse(200, { lanes: [laneB] }));
  await flush();
  detailB.resolve(jsonResponse(200, taskB));
  await flush();

  // Now late A resolves (must be discarded).
  loadA.resolve(jsonResponse(200, { lanes: [laneA] }));
  await flush();

  const lanes = h.lanesRoot.querySelectorAll('[data-testid="project-lane"]');
  assert.equal(lanes.length, 1, 'only lane B should be rendered');
  assert.equal(lanes[0].getAttribute('data-lane-id'), 'lane-b');
  assert.ok(!h.lanesRoot.textContent.includes('Alpha homonym'), 'stale A lane must not appear');
  assert.ok(h.detailRoot.textContent.includes('Beta homonym'), 'detail must show B');
  assert.ok(h.detailRoot.textContent.includes(taskB.stableKey), 'detail must include B stableKey');

  const active = h.getActiveElement();
  assert.ok(active, 'focus must return to a task button');
  assert.equal(active.getAttribute('data-stable-key'), taskB.stableKey, 'focus must be on B stableKey');
  assert.equal(active.getAttribute('aria-current'), 'true', 'B button must carry aria-current');
});

test('AC1: inverted detail responses between homonym tasks keep only B and focus its key', async () => {
  const detailA = deferred();
  const detailB = deferred();
  const laneA = makeLane({
    laneId: 'lane-a',
    account: 'local',
    sourceId: 'src-a',
    projectId: 'acme',
    displayName: 'Acme',
    repository: '/tmp/acme-a',
    taskId: 'TASK-1',
    title: 'Alpha work',
  });
  const laneB = makeLane({
    laneId: 'lane-b',
    account: 'local',
    sourceId: 'src-b',
    projectId: 'acme',
    displayName: 'Acme',
    repository: '/tmp/acme-b',
    taskId: 'TASK-1',
    title: 'Beta work',
  });
  const taskA = laneA.tasks[0];
  const taskB = laneB.tasks[0];

  const h = createHarness({
    fetch: (url) => {
      if (url.startsWith('/api/work/projects/detail?')) {
        if (url.includes(encodeURIComponent(taskA.stableKey))) return detailA.promise;
        if (url.includes(encodeURIComponent(taskB.stableKey))) return detailB.promise;
      }
      return Promise.resolve(jsonResponse(200, { lanes: [laneA, laneB] }));
    },
  });

  h.actorInput.value = 'alice';
  h.actorInput.dispatch('input');
  h.rootsInput.value = '/tmp/acme-a\n/tmp/acme-b';
  h.rootsInput.dispatch('input');
  h.loadButton.click();
  await flush();

  const buttons = h.lanesRoot.querySelectorAll('[data-testid="task-open"]');
  assert.equal(buttons.length, 2);

  // Click A, then click B; B resolves first, A resolves late.
  buttons[0].click();
  buttons[1].click();

  detailB.resolve(jsonResponse(200, taskB));
  await flush();
  detailA.resolve(jsonResponse(200, taskA));
  await flush();

  assert.ok(h.detailRoot.textContent.includes('Beta work'), 'detail must remain on B');
  assert.ok(!h.detailRoot.textContent.includes('Alpha work'), 'late A detail must be discarded');
  assert.equal(buttons[0].getAttribute('aria-current'), null, 'A button must not be current');
  assert.equal(buttons[1].getAttribute('aria-current'), 'true', 'B button must be current');
  assert.equal(h.getActiveElement().getAttribute('data-stable-key'), taskB.stableKey);
});

test('AC2: after 503 on B, A is neither readable nor operable and no blind retries happen', async () => {
  const laneA = makeLane({
    laneId: 'lane-a',
    account: 'local',
    sourceId: 'src-a',
    projectId: 'demo',
    displayName: 'Demo',
    repository: '/tmp/demo-a',
    taskId: 'TASK-2',
    title: 'Beta',
  });
  const taskA = laneA.tasks[0];

  const h = createHarness({
    fetch: (url) => {
      if (url.includes('actor=error')) {
        return Promise.resolve(jsonResponse(503, { code: 'SERVICE_UNAVAILABLE', error: 'Sin conexión' }));
      }
      if (url.startsWith('/api/work/projects/detail?')) {
        return Promise.resolve(jsonResponse(200, taskA));
      }
      return Promise.resolve(jsonResponse(200, { lanes: [laneA] }));
    },
  });

  // Load A and open its task detail.
  h.actorInput.value = 'alice';
  h.actorInput.dispatch('input');
  h.loadButton.click();
  await flush();
  h.lanesRoot.querySelector('[data-testid="task-open"]').click();
  await flush();
  assert.ok(h.detailRoot.textContent.includes('Beta'));

  // Switch actor to 'error' -> A must be cleared immediately before request.
  const callsBeforeB = h.fetchCalls.length;
  h.actorInput.value = 'error';
  h.actorInput.dispatch('input');

  assert.equal(h.lanesRoot.querySelectorAll('[data-testid="project-lane"]').length, 0, 'lanes must clear on actor change');
  assert.equal(h.lanesRoot.querySelectorAll('[data-testid="task-open"]').length, 0, 'A task buttons must be removed on actor change');
  assert.equal(h.lanesRoot.querySelectorAll('[data-testid="lane-refresh"]').length, 0, 'A refresh buttons must be removed on actor change');
  assert.ok(h.detailRoot.textContent.includes('Ninguna tarea abierta.'), 'detail must clear on actor change');
  assert.equal(h.storage.get('hodei-boards:parallel-work:selected'), undefined, 'selected key must clear on scope change');

  // Load B -> server returns 503.
  h.loadButton.click();
  await flush();

  const bCalls = h.fetchCalls.slice(callsBeforeB);
  assert.equal(bCalls.length, 1, 'exactly one request per load with no blind retries');
  assert.equal(h.lanesRoot.querySelectorAll('[data-testid="project-lane"]').length, 0, 'no stale lanes after 503');
  assert.equal(h.lanesRoot.querySelectorAll('[data-testid="task-open"]').length, 0, 'no operable A task button after 503');
  assert.equal(h.lanesRoot.querySelectorAll('[data-testid="lane-refresh"]').length, 0, 'no operable A refresh button after 503');
  assert.ok(!h.detailRoot.textContent.includes('Beta'), 'no stale A detail after 503');
  assert.ok(h.summary.textContent.includes('SERVICE_UNAVAILABLE: Sin conexión'), `unexpected summary: ${h.summary.textContent}`);
});

test('AC2: detail 503 clears previous task detail and aria-current with single request budget', async () => {
  const laneA = makeLane({
    laneId: 'lane-a',
    account: 'local',
    sourceId: 'src-a',
    projectId: 'acme',
    displayName: 'Acme',
    repository: '/tmp/acme-a',
    taskId: 'TASK-1',
    title: 'Alpha',
  });
  const laneB = makeLane({
    laneId: 'lane-b',
    account: 'local',
    sourceId: 'src-b',
    projectId: 'acme',
    displayName: 'Acme',
    repository: '/tmp/acme-b',
    taskId: 'TASK-1',
    title: 'Beta',
  });
  const taskA = laneA.tasks[0];
  const taskB = laneB.tasks[0];

  const h = createHarness({
    fetch: (url) => {
      if (url.startsWith('/api/work/projects/detail?')) {
        if (url.includes(encodeURIComponent(taskB.stableKey))) {
          return Promise.resolve(jsonResponse(503, { code: 'UNAVAILABLE', error: 'B no disponible' }));
        }
        return Promise.resolve(jsonResponse(200, taskA));
      }
      return Promise.resolve(jsonResponse(200, { lanes: [laneA, laneB] }));
    },
  });

  h.actorInput.value = 'alice';
  h.actorInput.dispatch('input');
  h.loadButton.click();
  await flush();

  const buttons = h.lanesRoot.querySelectorAll('[data-testid="task-open"]');
  buttons[0].click();
  await flush();
  assert.ok(h.detailRoot.textContent.includes('Alpha'));
  assert.equal(buttons[0].getAttribute('aria-current'), 'true');

  const beforeOpenB = h.fetchCalls.length;
  buttons[1].click();
  await flush();

  assert.equal(h.fetchCalls.length - beforeOpenB, 1, 'exactly one request per detail open');
  assert.ok(!h.detailRoot.textContent.includes('Alpha'), 'previous A detail must not remain after B 503');
  assert.equal(buttons[0].getAttribute('aria-current'), null, 'A button must lose aria-current after B 503');
  assert.ok(h.summary.textContent.includes('UNAVAILABLE: B no disponible'));
});

test('AC2: stale refresh response and account change discard previous scope', async () => {
  const refreshA = deferred();
  const laneA = makeLane({
    laneId: 'lane-a',
    account: 'acct-a',
    sourceId: 'src-a',
    projectId: 'acme',
    displayName: 'Acme A',
    repository: '/tmp/acme-a',
    taskId: 'TASK-1',
    title: 'Alpha',
  });
  const laneARefreshed = makeLane({
    laneId: 'lane-a',
    account: 'acct-a',
    sourceId: 'src-a',
    projectId: 'acme',
    displayName: 'Acme A Refreshed',
    repository: '/tmp/acme-a',
    taskId: 'TASK-1',
    title: 'Alpha refreshed',
  });

  const h = createHarness({
    withAccountInput: true,
    fetch: (url) => {
      if (url.startsWith('/api/work/projects/refresh')) return refreshA.promise;
      return Promise.resolve(jsonResponse(200, { lanes: [laneA] }));
    },
  });

  h.accountInput.value = 'acct-a';
  h.accountInput.dispatch('input');
  h.actorInput.value = 'alice';
  h.actorInput.dispatch('input');
  h.loadButton.click();
  await flush();

  // Start refresh for lane A, then change account to acct-b.
  h.lanesRoot.querySelector('[data-testid="lane-refresh"]').click();
  h.accountInput.value = 'acct-b';
  h.accountInput.dispatch('input');

  assert.equal(h.lanesRoot.querySelectorAll('[data-testid="project-lane"]').length, 0);

  // Late refresh response must be discarded.
  refreshA.resolve(jsonResponse(200, laneARefreshed));
  await flush();

  assert.equal(h.lanesRoot.querySelectorAll('[data-testid="project-lane"]').length, 0);
  assert.ok(!h.summary.textContent.includes('Proyecto refrescado'));
});

test('regression: same-scope reload preserves stableKey and restores detail', async () => {
  const laneA = makeLane({
    laneId: 'lane-a',
    account: 'local',
    sourceId: 'src-a',
    projectId: 'acme',
    displayName: 'Acme',
    repository: '/tmp/acme-a',
    taskId: 'TASK-1',
    title: 'Alpha persisted',
  });
  const taskA = laneA.tasks[0];

  const h = createHarness({
    storage: {
      'hodei-boards:parallel-work:actor': 'alice',
      'hodei-boards:parallel-work:roots': '/tmp/acme-a',
      'hodei-boards:parallel-work:selected': taskA.stableKey,
    },
    fetch: (url) => {
      if (url.startsWith('/api/work/projects/detail?')) {
        return Promise.resolve(jsonResponse(200, taskA));
      }
      return Promise.resolve(jsonResponse(200, { lanes: [laneA] }));
    },
  });

  await flush();
  assert.equal(h.storage.get('hodei-boards:parallel-work:selected'), taskA.stableKey);
  assert.ok(h.detailRoot.textContent.includes('Alpha persisted'));
  assert.equal(h.getActiveElement().getAttribute('data-stable-key'), taskA.stableKey);

  // Re-loading the same scope keeps stableKey intact.
  h.loadButton.click();
  await flush();
  assert.equal(h.storage.get('hodei-boards:parallel-work:selected'), taskA.stableKey);
  assert.ok(h.detailRoot.textContent.includes('Alpha persisted'));
});
