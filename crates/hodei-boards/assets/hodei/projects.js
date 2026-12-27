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
  var actorInput = document.getElementById('actor');
  var rootsInput = document.getElementById('project-roots');
  var summary = document.getElementById('summary');
  var lanesRoot = document.getElementById('lanes');
  var detailRoot = document.getElementById('detail');
  var storageKeys = {
    actor: 'hodei-boards:parallel-work:actor',
    roots: 'hodei-boards:parallel-work:roots',
    selected: 'hodei-boards:parallel-work:selected'
  };

  function storageGet(key) {
    try { return window.localStorage.getItem(key); } catch (e) { return null; }
  }
  function storageSet(key, value) {
    try { window.localStorage.setItem(key, value); } catch (e) { /* private mode: selection simply does not persist */ }
  }

  function actor() { return actorInput ? actorInput.value.trim() : ''; }
  function roots() {
    if (!rootsInput) return [];
    return rootsInput.value.split('\n').map(function (line) { return line.trim(); }).filter(Boolean);
  }

  function projectsQuery() {
    var params = new URLSearchParams();
    params.set('actor', actor());
    roots().forEach(function (root) { params.append('project', root); });
    return params.toString();
  }

  function api(path, method, payload) {
    var query = projectsQuery();
    var url = path + (path.indexOf('?') >= 0 ? '&' : '?') + query;
    var init = { method: method || 'GET', headers: { 'Content-Type': 'application/json' } };
    if (payload) init.body = JSON.stringify(payload);
    return fetch(url, init).then(function (response) {
      return response.json().catch(function () { return {}; }).then(function (body) {
        if (!response.ok) {
          var message = body && body.error ? body.error : ('HTTP ' + response.status);
          if (body && body.code) message = body.code + ': ' + message;
          throw new Error(message);
        }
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

  function renderDetail(task) {
    detailRoot.textContent = '';
    detailRoot.appendChild(el('h2', null, 'Detalle de la tarea'));
    if (!task) {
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
    var buttons = lanesRoot.querySelectorAll('[data-testid="task-open"]');
    buttons.forEach(function (button) {
      if (button.getAttribute('data-stable-key') === task.stableKey) {
        button.setAttribute('aria-current', 'true');
      } else {
        button.removeAttribute('aria-current');
      }
    });
  }

  function openTask(stableKey) {
    storageSet(storageKeys.selected, stableKey);
    var params = new URLSearchParams(projectsQuery());
    params.set('key', stableKey);
    return fetch('/api/work/projects/detail?' + params.toString(), { headers: { 'Accept': 'application/json' } })
      .then(function (response) {
        return response.json().catch(function () { return {}; }).then(function (body) {
          if (!response.ok) throw new Error(body && body.error ? body.error : ('HTTP ' + response.status));
          return body;
        });
      })
      .then(function (task) {
        renderDetail(task);
        showSummary('Detalle abierto en su ámbito autorizado: ' + task.accessibleLabel);
      })
      .catch(function (error) {
        showSummary('No se pudo abrir el detalle: ' + error.message);
      });
  }

  function renderLane(lane) {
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
      api('/api/work/projects/refresh', 'POST', {
        actor: actor(),
        project: lane.repository || '',
        laneId: lane.laneId,
        projects: roots()
      }).then(function (refreshed) {
        var fresh = renderLane(refreshed);
        section.replaceWith(fresh);
        showSummary('Proyecto refrescado: ' + refreshed.accessibleLabel + '. El resto de carriles no se ha tocado.');
      }).catch(function (error) {
        showSummary('No se pudo refrescar este proyecto: ' + error.message);
      });
    });
    section.appendChild(refresh);
    return section;
  }

  function loadProjects() {
    storageSet(storageKeys.actor, actor());
    storageSet(storageKeys.roots, roots().join('\n'));
    return api('/api/work/projects', 'GET').then(function (view) {
      lanesRoot.textContent = '';
      (view.lanes || []).forEach(function (lane) {
        lanesRoot.appendChild(renderLane(lane));
      });
      var total = (view.lanes || []).reduce(function (acc, lane) { return acc + (lane.tasks || []).length; }, 0);
      showSummary((view.lanes || []).length + ' proyecto(s), ' + total + ' tarea(s) para ' + actor() + '.');
      var selected = storageGet(storageKeys.selected);
      if (selected) {
        var exists = (view.lanes || []).some(function (lane) {
          return (lane.tasks || []).some(function (task) { return task.stableKey === selected; });
        });
        if (exists) {
          return openTask(selected);
        }
        renderDetail(null);
      }
    }).catch(function (error) {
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

  document.getElementById('load').addEventListener('click', loadProjects);

  var savedActor = storageGet(storageKeys.actor);
  if (savedActor && actorInput) actorInput.value = savedActor;
  var savedRoots = storageGet(storageKeys.roots);
  if (savedRoots && rootsInput) rootsInput.value = savedRoots;
  if (actor()) loadProjects();
})();
