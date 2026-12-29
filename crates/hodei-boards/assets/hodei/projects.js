// Hodei parallel-projects work view (HDB-95 / DIST-UX1).
// External self-hosted script: compatible with the hosted CSP (script-src 'self').
// Each project is a labelled region; every task is a native button whose
// accessible name carries the full destination (account, source, project,
// lane), so keyboard and screen-reader users can tell homonym projects
// apart without a mouse. The selected task and the actor/roots persist in
// localStorage and are restored on reload; the data itself always comes
// from the server, so a reload coincides with the CLI for the same roots.
(function () {
  'use strict';
  var app = document.getElementById('hodei-projects-app');
  if (!app) return;
  var accountInput = document.getElementById('account');
  var actorInput = document.getElementById('actor');
  var rootsInput = document.getElementById('project-roots');
  var summary = document.getElementById('summary');
  var lanesRoot = document.getElementById('lanes');
  var detailRoot = document.getElementById('detail');
  var backToBoardLink = document.getElementById('back-to-board');
  var navBoardLink = document.getElementById('nav-board');
  var navToggle = document.getElementById('nav-toggle');
  var navLinks = document.getElementById('nav-links');
  var storageKeys = {
    actor: 'hodei-boards:parallel-work:actor',
    roots: 'hodei-boards:parallel-work:roots',
    selected: 'hodei-boards:parallel-work:selected',
    nav: 'hodei-boards:parallel-work:nav'
  };
  var allowedReturnRoutes = [
    '/', '/board', '/tasks', '/my-work',
    '/documentation', '/decisions', '/milestones', '/archived'
  ];
  var filterParamKeys = [
    'status', 'assignee', 'label', 'milestone',
    'text', 'team', 'workType', 'iteration', 'unassigned'
  ];
  var navState = {
    from: '/board',
    filter: {},
    task: '',
    key: '',
    focus: ''
  };
  var generation = 0;
  var detailGeneration = 0;
  var activeScopeKey = null;

  function storageGet(key) {
    try { return window.localStorage.getItem(key); } catch (e) { return null; }
  }
  function storageSet(key, value) {
    try { window.localStorage.setItem(key, value); } catch (e) { /* private mode: selection simply does not persist */ }
  }
  function storageRemove(key) {
    try { window.localStorage.removeItem(key); } catch (e) { /* private mode */ }
  }

  function account() {
    if (accountInput) return accountInput.value.trim();
    return (app.getAttribute('data-account') || '').trim();
  }
  function actor() { return actorInput ? actorInput.value.trim() : ''; }
  function roots() {
    if (!rootsInput) return [];
    return rootsInput.value.split('\n').map(function (line) { return line.trim(); }).filter(Boolean);
  }

  function scopeKey() {
    return JSON.stringify({
      account: account(),
      actor: actor(),
      roots: roots()
    });
  }

  function isCurrentRequest(requestGen, requestScope) {
    return requestGen === generation && requestScope === scopeKey();
  }

  function isCurrentDetail(requestGen, requestDetailGen, requestScope) {
    return isCurrentRequest(requestGen, requestScope) && requestDetailGen === detailGeneration;
  }

  function sanitizeReturnRoute(candidate) {
    if (!candidate) return '/board';
    var trimmed = String(candidate).trim();
    var path = trimmed.split('?')[0].split('#')[0];
    if (!path || path.charAt(0) !== '/' || path.indexOf('//') === 0 || path.indexOf('\\') >= 0) {
      return '/board';
    }
    return allowedReturnRoutes.indexOf(path) >= 0 ? path : '/board';
  }

  function readNavFromStorage() {
    var raw = storageGet(storageKeys.nav);
    if (!raw) return null;
    try {
      var parsed = JSON.parse(raw);
      return parsed && typeof parsed === 'object' ? parsed : null;
    } catch (e) {
      return null;
    }
  }

  function persistNavState() {
    storageSet(storageKeys.nav, JSON.stringify(navState));
  }

  function buildReturnHref(state) {
    var base = sanitizeReturnRoute(state.from);
    var params = new URLSearchParams();
    if (state.task) params.set('task', state.task);
    if (state.key) params.set('key', state.key);
    if (state.focus) params.set('focus', state.focus);
    var filter = state.filter || {};
    filterParamKeys.forEach(function (name) {
      if (filter[name]) params.set(name, filter[name]);
    });
    var qs = params.toString();
    return qs ? (base + '?' + qs) : base;
  }

  function updateReturnLinks() {
    var href = buildReturnHref(navState);
    if (backToBoardLink) backToBoardLink.setAttribute('href', href);
    if (navBoardLink) navBoardLink.setAttribute('href', href);
  }

  function initNavState() {
    var stored = readNavFromStorage();
    if (stored) {
      navState.from = sanitizeReturnRoute(stored.from);
      navState.filter = (stored.filter && typeof stored.filter === 'object') ? stored.filter : {};
      navState.task = stored.task ? String(stored.task) : '';
      navState.key = stored.key ? String(stored.key) : '';
      navState.focus = stored.focus ? String(stored.focus) : '';
    }
    var search = (window.location && typeof window.location.search === 'string') ? window.location.search : '';
    if (search) {
      var params = new URLSearchParams(search);
      if (params.has('from')) {
        navState.from = sanitizeReturnRoute(params.get('from'));
      }
      var hasFilter = false;
      var urlFilter = {};
      filterParamKeys.forEach(function (name) {
        var val = params.get(name);
        if (val) {
          urlFilter[name] = val;
          hasFilter = true;
        }
      });
      if (hasFilter) navState.filter = urlFilter;
      if (params.has('task')) navState.task = (params.get('task') || '').trim();
      if (params.has('key')) navState.key = (params.get('key') || '').trim();
      if (params.has('focus')) navState.focus = (params.get('focus') || '').trim();
      if (params.has('actor') && actorInput) {
        actorInput.value = (params.get('actor') || '').trim();
      }
      var urlRoots = params.getAll('project').concat(params.getAll('source')).map(function (v) { return v.trim(); }).filter(Boolean);
      if (urlRoots.length > 0 && rootsInput) {
        rootsInput.value = urlRoots.join('\n');
      }
      persistNavState();
    }
    updateReturnLinks();
  }

  function projectsQuery() {
    var params = new URLSearchParams();
    params.set('actor', actor());
    roots().forEach(function (root) { params.append('project', root); });
    var filter = navState.filter || {};
    filterParamKeys.forEach(function (name) {
      if (filter[name]) params.set(name, filter[name]);
    });
    return params.toString();
  }

  function parseError(response, body) {
    var message = body && body.error ? body.error : ('HTTP ' + response.status);
    if (body && body.code) message = body.code + ': ' + message;
    return new Error(message);
  }

  function api(path, method, payload) {
    var query = projectsQuery();
    var url = path + (path.indexOf('?') >= 0 ? '&' : '?') + query;
    var init = { method: method || 'GET', headers: { 'Content-Type': 'application/json' } };
    if (payload) init.body = JSON.stringify(payload);
    return fetch(url, init).then(function (response) {
      return response.json().catch(function () { return {}; }).then(function (body) {
        if (!response.ok) throw parseError(response, body);
        return body;
      });
    });
  }

  function el(tag, className, text) {
    var node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function showSummary(text) { summary.textContent = text; }

  function renderDetail(task, options) {
    detailRoot.textContent = '';
    detailRoot.appendChild(el('h2', null, 'Detalle de la tarea'));
    var buttons = lanesRoot.querySelectorAll('[data-testid="task-open"]');
    if (!task) {
      buttons.forEach(function (button) {
        button.removeAttribute('aria-current');
      });
      detailRoot.appendChild(el('p', 'meta', 'Ninguna tarea abierta.'));
      return;
    }
    detailRoot.appendChild(el('h3', null, task.taskId + ': ' + task.title));
    detailRoot.appendChild(el('p', null, task.accessibleLabel));
    var scope = task.scope || {};
    detailRoot.appendChild(el('p', 'meta',
      'ámbito ' + (scope.account || '-') + ' / ' + (scope.sourceId || '-') + ' / ' +
      (scope.projectId || '-') + ' · estado ' + (task.status || '-') +
      ' · claim ' + ((task.claimRole && task.claimRole.state) || '-')));
    if (task.session) detailRoot.appendChild(el('p', 'meta', 'sesión: ' + task.session));
    if (task.worktree) detailRoot.appendChild(el('p', 'meta', 'worktree: ' + task.worktree));
    if (task.repository) detailRoot.appendChild(el('p', 'meta', 'repositorio: ' + task.repository));
    detailRoot.appendChild(el('p', 'meta', 'clave estable: ' + task.stableKey));
    detailRoot.appendChild(el('p', 'meta', 'enlace: ' + task.deepLink));
    var activeButton = null;
    buttons.forEach(function (button) {
      if (button.getAttribute('data-stable-key') === task.stableKey) {
        button.setAttribute('aria-current', 'true');
        activeButton = button;
      } else {
        button.removeAttribute('aria-current');
      }
    });
    if (options && options.focus && activeButton && typeof activeButton.focus === 'function') {
      var focused = document.activeElement;
      var inScopeControl = Boolean(
        focused && (focused === actorInput || focused === rootsInput || focused === accountInput)
      );
      if (!inScopeControl) {
        activeButton.focus();
      }
    }
  }

  function clearScopeViews() {
    lanesRoot.textContent = '';
    renderDetail(null);
  }

  function invalidateScope(nextScope, preserveSelected) {
    generation += 1;
    detailGeneration += 1;
    activeScopeKey = nextScope;
    clearScopeViews();
    if (!preserveSelected) {
      storageRemove(storageKeys.selected);
    }
  }

  function handleScopeChange() {
    var nextScope = scopeKey();
    if (nextScope === activeScopeKey) return;
    invalidateScope(nextScope, false);
    showSummary('Ámbito cambiado. Carga los proyectos para ver este ámbito.');
  }

  function openTask(stableKey, options) {
    var currentScope = scopeKey();
    if (currentScope !== activeScopeKey) {
      invalidateScope(currentScope, false);
      showSummary('Ámbito cambiado. Carga los proyectos para ver este ámbito.');
      return Promise.resolve();
    }
    var requestGen = generation;
    var requestDetailGen = ++detailGeneration;
    var requestScope = currentScope;
    var restore = options && options.restore;
    storageSet(storageKeys.selected, stableKey);
    renderDetail(null);
    var params = new URLSearchParams(projectsQuery());
    params.set('key', stableKey);
    return fetch('/api/work/projects/detail?' + params.toString(), { headers: { 'Accept': 'application/json' } })
      .then(function (response) {
        return response.json().catch(function () { return {}; }).then(function (body) {
          if (!response.ok) throw parseError(response, body);
          return body;
        });
      })
      .then(function (task) {
        if (!isCurrentDetail(requestGen, requestDetailGen, requestScope)) return;
        navState.key = task.stableKey;
        navState.task = task.taskId;
        navState.focus = task.taskId;
        persistNavState();
        updateReturnLinks();
        renderDetail(task, { focus: true });
        showSummary('Detalle abierto en su ámbito autorizado: ' + task.accessibleLabel);
      })
      .catch(function (error) {
        if (!isCurrentDetail(requestGen, requestDetailGen, requestScope)) return;
        renderDetail(null);
        showSummary((restore ? 'No se pudo restaurar el detalle: ' : 'No se pudo abrir el detalle: ') + error.message);
      });
  }

  function renderLane(lane, requestGen, requestScope) {
    var section = el('section', 'lane');
    section.setAttribute('role', 'region');
    section.setAttribute('aria-label', lane.accessibleLabel);
    section.setAttribute('data-testid', 'project-lane');
    section.setAttribute('data-lane-id', lane.laneId);

    var heading = el('h2', null, lane.displayName);
    if (lane.isHomonym) {
      var badge = el('span', 'homonym', 'nombre homónimo');
      heading.appendChild(document.createTextNode(' '));
      heading.appendChild(badge);
    }
    section.appendChild(heading);
    if (lane.repository) {
      section.appendChild(el('p', 'meta', 'repositorio: ' + lane.repository));
    }
    var gitLine = el('p', 'git-' + lane.git.state, 'Git: ' + lane.git.state);
    gitLine.setAttribute('data-testid', 'lane-git');
    if (lane.git.detail) gitLine.appendChild(el('span', 'meta', ' — ' + lane.git.detail));
    section.appendChild(gitLine);
    (lane.git.refs || []).forEach(function (ref) {
      section.appendChild(el('p', 'meta', 'ref ' + ref.remoteRef + ': ' + ref.state + (ref.expectedCommit ? ' @' + ref.expectedCommit : '')));
    });
    var boardsLine = el('p', 'boards-' + lane.boards.state,
      'Boards: ' + lane.boards.state + (lane.boards.pendingItems ? ' (' + lane.boards.pendingItems + ' pendiente(s))' : ''));
    boardsLine.setAttribute('data-testid', 'lane-boards');
    if (lane.boards.detail) boardsLine.appendChild(el('span', 'meta', ' — ' + lane.boards.detail));
    section.appendChild(boardsLine);

    var list = el('ul');
    list.setAttribute('role', 'list');
    (lane.tasks || []).forEach(function (task) {
      var item = el('li');
      var button = el('button', null, task.taskId + ': ' + task.title);
      button.type = 'button';
      button.className += ' task-open';
      button.setAttribute('data-testid', 'task-open');
      button.setAttribute('data-stable-key', task.stableKey);
      button.setAttribute('aria-label', task.accessibleLabel);
      button.addEventListener('click', function () { openTask(task.stableKey); });
      item.appendChild(button);
      if (task.session) item.appendChild(el('span', 'meta', ' sesión: ' + task.session));
      if (task.worktree) item.appendChild(el('span', 'meta', ' worktree: ' + task.worktree));
      list.appendChild(item);
    });
    if (!lane.tasks || lane.tasks.length === 0) {
      list.appendChild(el('li', 'meta', 'Sin trabajo para este actor en este proyecto.'));
    }
    section.appendChild(list);

    var refresh = el('button', null, 'Resolver y refrescar este proyecto');
    refresh.type = 'button';
    refresh.setAttribute('data-testid', 'lane-refresh');
    refresh.setAttribute('aria-label', 'Resolver y refrescar solo este proyecto: ' + lane.accessibleLabel);
    refresh.addEventListener('click', function () {
      if (!isCurrentRequest(requestGen, requestScope)) return;
      api('/api/work/projects/refresh', 'POST', {
        actor: actor(),
        project: lane.repository || '',
        laneId: lane.laneId,
        projects: roots()
      }).then(function (refreshed) {
        if (!isCurrentRequest(requestGen, requestScope)) return;
        var fresh = renderLane(refreshed, requestGen, requestScope);
        if (section.parentNode) {
          section.replaceWith(fresh);
        }
        showSummary('Proyecto refrescado: ' + refreshed.accessibleLabel + '. El resto de carriles no se ha tocado.');
      }).catch(function (error) {
        if (!isCurrentRequest(requestGen, requestScope)) return;
        showSummary('No se pudo refrescar este proyecto: ' + error.message);
      });
    });
    section.appendChild(refresh);
    return section;
  }

  function loadProjects() {
    if (!actor()) {
      generation += 1;
      detailGeneration += 1;
      activeScopeKey = scopeKey();
      clearScopeViews();
      showSummary('Indica un actor antes de cargar los proyectos.');
      if (actorInput && typeof actorInput.focus === 'function') actorInput.focus();
      return Promise.resolve();
    }
    var nextScope = scopeKey();
    var scopeChanged = nextScope !== activeScopeKey;
    invalidateScope(nextScope, !scopeChanged);
    var requestGen = generation;
    var requestScope = nextScope;
    storageSet(storageKeys.actor, actor());
    storageSet(storageKeys.roots, roots().join('\n'));
    return api('/api/work/projects', 'GET').then(function (view) {
      if (!isCurrentRequest(requestGen, requestScope)) return;
      lanesRoot.textContent = '';
      var lanes = view.lanes || [];
      lanes.forEach(function (lane) {
        lanesRoot.appendChild(renderLane(lane, requestGen, requestScope));
      });
      var total = lanes.reduce(function (acc, lane) { return acc + (lane.tasks || []).length; }, 0);
      showSummary(lanes.length + ' proyecto(s), ' + total + ' tarea(s) para ' + actor() + '.');
      var selected = storageGet(storageKeys.selected) || navState.key;
      if (selected) {
        var exists = lanes.some(function (lane) {
          return (lane.tasks || []).some(function (task) { return task.stableKey === selected; });
        });
        if (exists) {
          return openTask(selected, { restore: true });
        }
      }
      if (navState.task) {
        var matches = [];
        lanes.forEach(function (lane) {
          (lane.tasks || []).forEach(function (task) {
            if (task.taskId === navState.task) matches.push(task.stableKey);
          });
        });
        if (matches.length === 1) {
          return openTask(matches[0], { restore: true });
        }
      }
      renderDetail(null);
    }).catch(function (error) {
      if (!isCurrentRequest(requestGen, requestScope)) return;
      clearScopeViews();
      showSummary('Error al cargar los proyectos: ' + error.message);
    });
  }

  // Arrow-key movement between task buttons follows DOM order across
  // lanes; activation stays the native button behaviour (Enter/Space).
  lanesRoot.addEventListener('keydown', function (event) {
    if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
    var buttons = Array.prototype.slice.call(lanesRoot.querySelectorAll('[data-testid="task-open"]'));
    var index = buttons.indexOf(document.activeElement);
    if (index < 0) return;
    event.preventDefault();
    var next = event.key === 'ArrowDown' ? index + 1 : index - 1;
    if (next < 0) next = 0;
    if (next >= buttons.length) next = buttons.length - 1;
    buttons[next].focus();
  });

  if (accountInput) {
    accountInput.addEventListener('input', handleScopeChange);
    accountInput.addEventListener('change', handleScopeChange);
  }
  if (actorInput) {
    actorInput.addEventListener('input', handleScopeChange);
    actorInput.addEventListener('change', handleScopeChange);
  }
  if (rootsInput) {
    rootsInput.addEventListener('input', handleScopeChange);
    rootsInput.addEventListener('change', handleScopeChange);
  }
  if (navToggle && navLinks) {
    navToggle.addEventListener('click', function () {
      var expanded = navToggle.getAttribute('aria-expanded') === 'true';
      navToggle.setAttribute('aria-expanded', expanded ? 'false' : 'true');
      navLinks.hidden = expanded;
    });
  }

  document.getElementById('load').addEventListener('click', loadProjects);

  var savedActor = storageGet(storageKeys.actor);
  if (savedActor && actorInput) actorInput.value = savedActor;
  var savedRoots = storageGet(storageKeys.roots);
  if (savedRoots && rootsInput) rootsInput.value = savedRoots;
  initNavState();
  activeScopeKey = scopeKey();
  if (actor()) {
    loadProjects();
  } else if (navState.task || navState.key || Object.keys(navState.filter || {}).length > 0) {
    showSummary('Indica un actor antes de cargar los proyectos.');
  }
})();
