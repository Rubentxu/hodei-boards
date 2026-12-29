// Hodei change-proposal review UI (AG-04 / HDB-34 / HDB-226).
// External self-hosted script: compatible with the hosted CSP (script-src 'self').
// Local draft edits are stored in browser localStorage keyed by scope, taskId
// and base revision so typing performs zero server writes, reloads keep text
// and focus, revision changes require explicit comparison, and applying by
// token never includes unprepared drafts.
(function () {
  'use strict';
  var app = document.getElementById('hodei-change-app');
  if (!app) return;
  var parts = window.location.pathname.split('/').filter(Boolean);
  var token = decodeURIComponent(parts[parts.length - 1] || '');
  var currentToken = token;
  var currentBinding = null;
  var lastItems = [];
  var lastFocusedTaskId = null;
  var actorInput = document.getElementById('actor');
  var summary = document.getElementById('summary');
  var itemsRoot = document.getElementById('items');
  var decisionBar = document.getElementById('pending-decision');
  var applyButton = document.getElementById('apply');
  var backLink = document.getElementById('back-to-origin');
  var originContextBar = document.getElementById('origin-context');
  var hasRevisionMismatch = false;
  var inspectorCache = {};

  var ALLOWED_RETURN_ROUTES = [
    '/', '/board', '/tasks', '/my-work', '/documentation',
    '/decisions', '/milestones', '/archived', '/hodei/projects'
  ];

  function sanitizeReturnRoute(candidate) {
    if (!candidate) return '/board';
    var raw = String(candidate).trim();
    if (!raw) return '/board';
    var pathPart = raw.split('?')[0].split('#')[0];
    if (pathPart.indexOf('/') !== 0 || pathPart.indexOf('//') === 0 || pathPart.indexOf('\\') >= 0) {
      return '/board';
    }
    if (/[\x00-\x1f\x7f]/.test(pathPart)) return '/board';
    return ALLOWED_RETURN_ROUTES.indexOf(pathPart) >= 0 ? pathPart : '/board';
  }

  function parseOriginContext() {
    var search = (window.location && window.location.search) || '';
    if (!search || search.charAt(0) !== '?') return null;
    var params = {};
    search.slice(1).split('&').forEach(function (pair) {
      if (!pair) return;
      var eq = pair.indexOf('=');
      var k = eq >= 0 ? pair.slice(0, eq) : pair;
      var v = eq >= 0 ? pair.slice(eq + 1) : '';
      try {
        params[decodeURIComponent(k)] = decodeURIComponent(v.replace(/\+/g, ' '));
      } catch (e) { /* ignore malformed pair */ }
    });
    var hasOrigin = Boolean(params.returnTo || params.task || params.focus || params.key);
    if (!hasOrigin) return null;
    var base = sanitizeReturnRoute(params.returnTo);
    var queryPairs = [];
    ['task', 'key', 'focus', 'status', 'assignee', 'label', 'milestone', 'text'].forEach(function (name) {
      if (params[name]) {
        queryPairs.push(encodeURIComponent(name) + '=' + encodeURIComponent(params[name]));
      }
    });
    return {
      returnTo: base,
      task: params.task || '',
      focus: params.focus || '',
      key: params.key || '',
      href: base + (queryPairs.length ? '?' + queryPairs.join('&') : '')
    };
  }

  var originContext = parseOriginContext();

  function renderOriginContext() {
    if (!originContext) return;
    if (backLink) {
      backLink.setAttribute('href', originContext.href);
      backLink.href = originContext.href;
      backLink.hidden = false;
    }
    if (originContextBar) {
      var parts = ['Origen: ' + (originContext.task || originContext.returnTo)];
      if (originContext.focus) parts.push('foco: ' + originContext.focus);
      if (originContext.key) parts.push('clave: ' + originContext.key);
      originContextBar.textContent = parts.join(' · ');
      originContextBar.hidden = false;
    }
  }

  function itemHasRevisionMismatch(item) {
    if (!item) return false;
    if (item.conflict) return true;
    return Boolean(
      item.expectedRevision &&
      item.currentRevision &&
      item.expectedRevision !== item.currentRevision
    );
  }

  function setApplyBlocked(blocked) {
    hasRevisionMismatch = Boolean(blocked);
    if (!applyButton) return;
    applyButton.disabled = hasRevisionMismatch;
    if (hasRevisionMismatch) {
      applyButton.setAttribute('disabled', 'disabled');
      applyButton.setAttribute('aria-disabled', 'true');
      applyButton.setAttribute('title',
        'No se puede confirmar: la revisión cambió. Usa Rehacer propuesta o vuelve al origen.');
    } else if (typeof applyButton.removeAttribute === 'function') {
      applyButton.removeAttribute('disabled');
      applyButton.removeAttribute('aria-disabled');
      applyButton.removeAttribute('title');
    } else if (applyButton.attrs && typeof applyButton.attrs.delete === 'function') {
      applyButton.attrs.delete('disabled');
      applyButton.attrs.delete('aria-disabled');
      applyButton.attrs.delete('title');
    }
  }

  renderOriginContext();

  var DRAFT_PREFIX = 'hodei-boards:change-draft:v1:';
  var FOCUS_PREFIX = 'hodei-boards:change-focus:v1:';
  var domIdCounter = 0;

  function nextId(prefix) {
    domIdCounter += 1;
    return 'hodei-' + prefix + '-' + domIdCounter;
  }

  function storageGet(key) {
    try { return window.localStorage.getItem(key); } catch (e) { return null; }
  }
  function storageSet(key, value) {
    try { window.localStorage.setItem(key, value); } catch (e) { /* private mode: draft stays in memory */ }
  }
  function storageRemove(key) {
    try { window.localStorage.removeItem(key); } catch (e) { /* ignore */ }
  }
  function storageKeys() {
    var keys = [];
    try {
      for (var i = 0; i < window.localStorage.length; i += 1) {
        var k = window.localStorage.key(i);
        if (k) keys.push(k);
      }
    } catch (e) { /* ignore */ }
    return keys;
  }

  function actor() {
    return actorInput ? actorInput.value.trim() : '';
  }

  function bindingOf(binding) {
    var b = binding || currentBinding || {};
    return {
      tenant: b.tenant || 'local',
      scope: b.scope || ('token:' + currentToken)
    };
  }

  function scopeId(binding) {
    var b = bindingOf(binding);
    var currentActor = actor() || 'local';
    return encodeURIComponent(b.tenant) + '::' +
      encodeURIComponent(b.scope) + '::' +
      encodeURIComponent(currentActor);
  }

  function draftKey(binding, taskId, revision) {
    return DRAFT_PREFIX + scopeId(binding) + '::' +
      encodeURIComponent(taskId) + '::' +
      encodeURIComponent(revision || 'none');
  }

  function focusKey(binding) {
    return FOCUS_PREFIX + scopeId(binding);
  }

  function readJson(key) {
    var raw = storageGet(key);
    if (!raw) return null;
    try { return JSON.parse(raw); } catch (e) { return null; }
  }

  function readDraft(binding, taskId, revision) {
    return readJson(draftKey(binding, taskId, revision));
  }

  function writeDraft(binding, item, content) {
    var b = bindingOf(binding);
    var rev = item.expectedRevision || 'none';
    var entry = {
      tenant: b.tenant,
      scope: b.scope,
      taskId: item.taskId,
      baseRevision: rev,
      token: currentToken,
      content: content,
      updatedAt: Date.now()
    };
    storageSet(draftKey(b, item.taskId, rev), JSON.stringify(entry));
    return entry;
  }

  function removeDraft(binding, taskId, revision) {
    storageRemove(draftKey(binding, taskId, revision));
  }

  function findOtherRevisionDrafts(binding, taskId, excludeRevision) {
    var prefix = DRAFT_PREFIX + scopeId(binding) + '::' + encodeURIComponent(taskId) + '::';
    var exclude = encodeURIComponent(excludeRevision || 'none');
    var results = [];
    storageKeys().forEach(function (key) {
      if (key.indexOf(prefix) !== 0) return;
      var suffix = key.slice(prefix.length);
      if (suffix === exclude) return;
      var entry = readJson(key);
      if (entry && typeof entry.content === 'string') {
        entry._storageKey = key;
        results.push(entry);
      }
    });
    results.sort(function (a, b) { return (b.updatedAt || 0) - (a.updatedAt || 0); });
    return results;
  }

  function listScopeDrafts(binding) {
    var prefix = DRAFT_PREFIX + scopeId(binding) + '::';
    var results = [];
    storageKeys().forEach(function (key) {
      if (key.indexOf(prefix) !== 0) return;
      var entry = readJson(key);
      if (entry && typeof entry.content === 'string') {
        entry._storageKey = key;
        results.push(entry);
      }
    });
    return results;
  }

  function saveFocus(binding, taskId, editor) {
    lastFocusedTaskId = taskId;
    var payload = { taskId: taskId, selectionStart: null, selectionEnd: null };
    try {
      if (editor && typeof editor.selectionStart === 'number') {
        payload.selectionStart = editor.selectionStart;
        payload.selectionEnd = editor.selectionEnd;
      }
    } catch (e) { /* ignore */ }
    storageSet(focusKey(binding), JSON.stringify(payload));
  }

  function readFocus(binding) {
    return readJson(focusKey(binding));
  }

  function clearFocus(binding) {
    lastFocusedTaskId = null;
    storageRemove(focusKey(binding));
  }

  function baselineContent(item) {
    return item.proposed || item.original || '';
  }

  function dirtyDraftsForCurrentItems() {
    var dirty = [];
    (lastItems || []).forEach(function (item) {
      var draft = readDraft(currentBinding, item.taskId, item.expectedRevision);
      if (draft && draft.content !== baselineContent(item)) {
        dirty.push({ item: item, draft: draft });
      }
    });
    return dirty;
  }

  function discardCurrentDrafts() {
    (lastItems || []).forEach(function (item) {
      removeDraft(currentBinding, item.taskId, item.expectedRevision);
    });
    clearFocus(currentBinding);
  }

  function api(path, method, payload) {
    var url = path + (path.indexOf('?') >= 0 ? '&' : '?') + 'actor=' + encodeURIComponent(actor());
    var init = { method: method || 'GET', headers: { 'Content-Type': 'application/json' } };
    if (payload) {
      payload.actor = actor();
      init.body = JSON.stringify(payload);
    }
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

  function showSummary(text, className) {
    summary.className = className || '';
    summary.textContent = text;
  }

  function hideDecisionBar() {
    if (!decisionBar) return;
    decisionBar.textContent = '';
    decisionBar.hidden = true;
  }

  function restoreLastFocus() {
    var focusInfo = readFocus(currentBinding);
    var targetTaskId = (focusInfo && focusInfo.taskId) || lastFocusedTaskId;
    if (!targetTaskId) return false;
    var editors = itemsRoot.querySelectorAll('[data-testid="change-item-draft"]');
    for (var i = 0; i < editors.length; i += 1) {
      if (editors[i].getAttribute('data-task-id') === targetTaskId) {
        editors[i].focus();
        try {
          if (focusInfo && typeof focusInfo.selectionStart === 'number') {
            editors[i].setSelectionRange(focusInfo.selectionStart, focusInfo.selectionEnd);
          }
        } catch (e) { /* ignore */ }
        return true;
      }
    }
    return false;
  }

  function askPendingDecision(actionLabel, onKeep, onDiscard) {
    var dirty = dirtyDraftsForCurrentItems();
    if (!dirty.length) {
      onKeep();
      return;
    }
    var taskNames = dirty.map(function (entry) { return entry.item.taskId; }).join(', ');
    decisionBar.textContent = '';
    decisionBar.appendChild(el('p', null,
      'Tienes ' + dirty.length + ' borrador(es) local(es) sin preparar (' + taskNames + ') antes de ' + actionLabel + '. ' +
      'Elige conservarlos o descartarlos.'));
    var actions = el('div', 'draft-actions');
    var keepBtn = el('button', null, 'Conservar borradores y continuar');
    keepBtn.type = 'button';
    keepBtn.setAttribute('data-testid', 'decision-keep');
    keepBtn.addEventListener('click', function () {
      hideDecisionBar();
      onKeep();
    });

    var discardBtn = el('button', null, 'Descartar borradores');
    discardBtn.type = 'button';
    discardBtn.setAttribute('data-testid', 'decision-discard');

    var cancelBtn = el('button', null, 'Cancelar');
    cancelBtn.type = 'button';
    cancelBtn.setAttribute('data-testid', 'decision-cancel');
    cancelBtn.addEventListener('click', function () {
      hideDecisionBar();
      restoreLastFocus();
    });

    discardBtn.addEventListener('click', function () {
      actions.textContent = '';
      var confirmWrap = el('span', 'inline-confirm');
      confirmWrap.setAttribute('data-testid', 'decision-discard-confirm');
      confirmWrap.appendChild(el('span', null, '¿Confirmar descarte de ' + taskNames + '?'));
      var yesBtn = el('button', null, 'Confirmar descarte');
      yesBtn.type = 'button';
      yesBtn.setAttribute('data-testid', 'decision-confirm-discard');
      yesBtn.addEventListener('click', function () {
        discardCurrentDrafts();
        hideDecisionBar();
        onDiscard();
      });
      var noBtn = el('button', null, 'Volver');
      noBtn.type = 'button';
      noBtn.setAttribute('data-testid', 'decision-cancel-discard');
      noBtn.addEventListener('click', function () {
        hideDecisionBar();
        restoreLastFocus();
      });
      confirmWrap.appendChild(yesBtn);
      confirmWrap.appendChild(noBtn);
      actions.appendChild(confirmWrap);
      yesBtn.focus();
    });

    actions.appendChild(keepBtn);
    actions.appendChild(discardBtn);
    actions.appendChild(cancelBtn);
    decisionBar.appendChild(actions);
    decisionBar.hidden = false;
    keepBtn.focus();
  }

  function renderVersionColumns(entries, taskId) {
    var cols = el('div', 'columns');
    cols.setAttribute('role', 'group');
    cols.setAttribute('aria-label', 'Comparación de tres versiones para ' + taskId);
    entries.forEach(function (entry) {
      var col = el('section', 'version-col');
      var headingId = nextId('ver-h');
      var headingText = entry[2] ? (entry[0] + ' (' + entry[2] + ')') : entry[0];
      var heading = el('h4', null, headingText);
      heading.id = headingId;
      col.setAttribute('aria-labelledby', headingId);
      var pre = el('pre', null, entry[1] || '(sin cambios)');
      pre.setAttribute('tabindex', '0');
      pre.setAttribute('aria-labelledby', headingId);
      col.appendChild(heading);
      col.appendChild(pre);
      cols.appendChild(col);
    });
    return cols;
  }

  function renderConflict(item) {
    var conflict = item.conflict;
    if (!conflict) return null;
    var box = el('div', 'conflict');
    box.setAttribute('role', 'alert');
    var headingId = nextId('conflict-h');
    var heading = el('p', 'state-rejected', conflict.code + ': la tarea cambió tras la previsualización');
    heading.id = headingId;
    box.setAttribute('aria-labelledby', headingId);
    box.appendChild(heading);
    box.appendChild(renderVersionColumns([
      ['Original', conflict.original, conflict.expectedRevision || ''],
      ['Propuesta', conflict.proposed, ''],
      ['Vigente', conflict.current, conflict.currentRevision || '']
    ], item.taskId || conflict.taskId || 'tarea'));
    var meta = el('p', 'meta',
      'revisión esperada ' + conflict.expectedRevision + ' · revisión vigente ' + conflict.currentRevision +
      ' · candidato preservado: ' + (conflict.preservedCandidate ? 'sí' : 'no') +
      ' · se puede rehacer: ' + (conflict.canRedo ? 'sí' : 'no'));
    meta.id = nextId('conflict-meta');
    box.setAttribute('aria-describedby', meta.id);
    box.appendChild(meta);
    return box;
  }

  function renderRevisionCompare(item, draft, isCurrentMismatch, onUseDraft, onDiscardDraft) {
    var box = el('div', 'compare-box');
    box.setAttribute('role', 'region');
    box.setAttribute('data-testid', 'draft-revision-compare');
    box.setAttribute('data-revision-mismatch', 'true');
    box.setAttribute('data-task-id', item.taskId);
    var headingId = nextId('compare-h');
    var heading = el('p', 'state-rejected', isCurrentMismatch
      ? 'Cambio de revisión detectado: compara tu borrador local (revisión ' + draft.baseRevision + ') con la vigente (' + item.currentRevision + ') antes de decidir.'
      : 'Existe un borrador previo de otra revisión (' + draft.baseRevision + '). Compara antes de incorporarlo a la revisión esperada (' + item.expectedRevision + ').');
    heading.id = headingId;
    box.setAttribute('aria-labelledby', headingId);
    box.appendChild(heading);
    box.appendChild(renderVersionColumns([
      ['Borrador local', draft.content, draft.baseRevision],
      ['Propuesta', baselineContent(item), item.expectedRevision],
      ['Vigente', item.current || '(sin cambios)', item.currentRevision]
    ], item.taskId));

    var actions = el('div', 'draft-actions');
    if (!isCurrentMismatch && onUseDraft) {
      var useBtn = el('button', null, 'Copiar borrador a revisión actual');
      useBtn.type = 'button';
      useBtn.setAttribute('data-testid', 'draft-compare-adopt');
      useBtn.addEventListener('click', onUseDraft);
      actions.appendChild(useBtn);
    }
    var discardBtn = el('button', null, 'Descartar borrador de otra revisión');
    discardBtn.type = 'button';
    discardBtn.setAttribute('data-testid', 'draft-compare-discard');
    discardBtn.addEventListener('click', function () {
      actions.textContent = '';
      var confirmWrap = el('span', 'inline-confirm');
      confirmWrap.appendChild(el('span', null, '¿Confirmar descarte del borrador de ' + draft.baseRevision + '?'));
      var yesBtn = el('button', null, 'Confirmar descarte');
      yesBtn.type = 'button';
      yesBtn.setAttribute('data-testid', 'draft-compare-confirm-discard');
      yesBtn.addEventListener('click', onDiscardDraft);
      var noBtn = el('button', null, 'Cancelar');
      noBtn.type = 'button';
      noBtn.addEventListener('click', function () {
        renderPreview({ binding: currentBinding, items: lastItems });
      });
      confirmWrap.appendChild(yesBtn);
      confirmWrap.appendChild(noBtn);
      actions.appendChild(confirmWrap);
      yesBtn.focus();
    });
    actions.appendChild(discardBtn);
    box.appendChild(actions);
    return box;
  }

  function updateSummaryForDrafts(dirtyCount, mismatchCount) {
    if (dirtyCount > 0 || mismatchCount > 0 || hasRevisionMismatch) {
      var partsText = [hasRevisionMismatch
        ? 'Confirmación bloqueada: la revisión cambió tras la previsualización. Rehace la propuesta (no deshace cambios previos) o cancela y vuelve al origen.'
        : 'Previsualización cargada. Sin efectos aplicados todavía.'];
      if (dirtyCount > 0) {
        partsText.push(dirtyCount + ' borrador(es) local(es) conservado(s) sin preparar (no se incluyen al aplicar por token ni desde CLI).');
      }
      if (mismatchCount > 0) {
        partsText.push('Cambio de revisión pendiente de comparar (' + mismatchCount + ').');
      }
      showSummary(partsText.join(' '), hasRevisionMismatch ? 'state-rejected' : '');
    } else {
      showSummary('Previsualización cargada. Sin efectos aplicados todavía.', '');
    }
  }

  var DOSSIER_TABS = [
    { id: 'detail', label: 'Detalle' },
    { id: 'execution', label: 'Ejecución' },
    { id: 'relations', label: 'Relaciones' },
    { id: 'conversation', label: 'Conversación' },
    { id: 'dossier', label: 'Expediente' }
  ];

  function renderDossierTabBody(host, item, tabId, data, dossierState) {
    host.textContent = '';
    if (tabId === 'detail') {
      var detail = (dossierState && dossierState.detail) || {};
      var criteria = detail.acceptanceCriteria || [];
      var dod = detail.definitionOfDone || [];
      var unknownKeys = detail.unknownFieldKeys || [];
      host.appendChild(el('p', 'meta',
        'Detalle · AC: ' + criteria.length + ' · DoD: ' + dod.length +
        ' · campos desconocidos preservados: ' + (unknownKeys.length ? unknownKeys.join(', ') : 'ninguno')));
      return;
    }
    if (tabId === 'execution') {
      var elig = (data && data.eligibility) || {};
      var eligMeta = elig.meta || {};
      var eligBody = elig.section || {};
      host.appendChild(el('p', 'meta',
        'Ejecución · estado: ' + (eligMeta.status || 'unknown') +
        ' · veredicto: ' + (eligBody.verdict || '-') +
        ' · revisión esperada: ' + (item.expectedRevision || '-')));
      return;
    }
    if (tabId === 'relations') {
      var rel = (dossierState && dossierState.relations) || {};
      var subtasks = rel.subtasks || [];
      var deps = rel.dependencies || [];
      host.appendChild(el('p', 'meta',
        'Relaciones · subtareas: ' + subtasks.length +
        ' · dependencias: ' + deps.length +
        ' · padre: ' + (rel.parentTaskId || 'ninguno')));
      return;
    }
    if (tabId === 'conversation') {
      var conv = (dossierState && dossierState.conversation) || {};
      var comments = conv.comments || [];
      var questions = conv.questions || [];
      host.appendChild(el('p', 'meta',
        'Conversación · comentarios: ' + comments.length +
        ' · preguntas: ' + questions.length));
      return;
    }
    var dossier = (dossierState && dossierState.dossier) || {};
    if (!dossier.loaded) {
      host.appendChild(el('p', 'meta', 'Expediente y adjuntos diferidos hasta abrir esta pestaña.'));
      return;
    }
    host.appendChild(el('p', 'meta',
      'Expediente cargado · estado: ' + (dossier.status || 'complete') +
      ' · evidencia: ' + (dossier.evidenceCount !== undefined ? dossier.evidenceCount : '-') +
      ' · adjuntos: ' + (dossier.attachmentsCount !== undefined ? dossier.attachmentsCount : '-') +
      ' · revisión: ' + (dossier.dossierRevision || '-')));
  }

  function renderInspectorContent(panel, item, data) {
    panel.textContent = '';
    var header = el('p', 'meta',
      'Inspector cargado bajo demanda · revisión esperada: ' + (item.expectedRevision || '-') +
      ' · revisión vigente: ' + (item.currentRevision || '-') +
      ' · Esc conserva la edición en esta pestaña');
    panel.appendChild(header);

    var tablist = el('div', 'inspector-tabs');
    tablist.setAttribute('role', 'tablist');
    tablist.setAttribute('aria-label', 'Secciones del expediente de ' + item.taskId);
    var tabpanel = el('div', 'inspector-tabpanel');
    tabpanel.setAttribute('role', 'tabpanel');
    tabpanel.setAttribute('data-testid', 'inspector-tabpanel');
    var cacheKey = item.taskId + '::' + (item.currentRevision || item.expectedRevision || 'none');
    var tabButtons = [];

    function selectTab(tabId) {
      tabButtons.forEach(function (entry) {
        var active = entry.id === tabId;
        entry.button.setAttribute('aria-selected', active ? 'true' : 'false');
      });
      tabpanel.setAttribute('data-active-tab', tabId);
      if (tabId === 'dossier' && !inspectorCache['dossier::' + cacheKey]) {
        tabpanel.textContent = '';
        tabpanel.appendChild(el('p', 'meta', 'Cargando expediente y adjuntos de ' + item.taskId + '...'));
        api(
          '/api/work/tasks/' + encodeURIComponent(item.taskId) + '/dossier?view=tabs&tab=dossier&include=dossier,attachments',
          'GET'
        ).then(function (dossierData) {
          inspectorCache['dossier::' + cacheKey] = dossierData;
          renderDossierTabBody(tabpanel, item, tabId, data, dossierData);
        }).catch(function (error) {
          tabpanel.textContent = '';
          tabpanel.appendChild(el('p', 'state-failed', 'No se pudo cargar el expediente: ' + error.message));
        });
        return;
      }
      renderDossierTabBody(tabpanel, item, tabId, data, inspectorCache['dossier::' + cacheKey]);
    }

    DOSSIER_TABS.forEach(function (tab, index) {
      var btn = el('button', 'inspector-tab', tab.label);
      btn.type = 'button';
      btn.setAttribute('role', 'tab');
      btn.setAttribute('data-testid', 'inspector-tab-' + tab.id);
      btn.setAttribute('aria-selected', index === 0 ? 'true' : 'false');
      btn.addEventListener('click', function () { selectTab(tab.id); });
      tablist.appendChild(btn);
      tabButtons.push({ id: tab.id, button: btn });
    });

    panel.appendChild(tablist);
    panel.appendChild(tabpanel);
    renderDossierTabBody(tabpanel, item, 'detail', data, inspectorCache['dossier::' + cacheKey]);

    var grid = el('div', 'inspector-grid');

    var elig = (data && data.eligibility) || {};
    var eligMeta = elig.meta || {};
    var eligSec = el('section', 'inspector-section');
    eligSec.appendChild(el('h4', null, 'Reserva y elegibilidad'));
    var eligBody = elig.section || {};
    eligSec.appendChild(el('p', 'meta',
      'estado: ' + (eligMeta.status || 'unknown') +
      ' · veredicto: ' + (eligBody.verdict || '-') +
      ' · revisión: ' + (eligMeta.revision || '-')));
    grid.appendChild(eligSec);

    var ev = (data && data.evidence) || {};
    var evMeta = ev.meta || {};
    var evSec = el('section', 'inspector-section');
    evSec.appendChild(el('h4', null, 'Evidencia por criterio'));
    evSec.appendChild(el('p', 'meta',
      'estado: ' + (evMeta.status || 'unknown') +
      ' · fuente: ' + (evMeta.source || '-') +
      ' · revisión: ' + (evMeta.revision || '-')));
    grid.appendChild(evSec);

    var ctx = (data && data.context) || {};
    var ctxMeta = ctx.meta || {};
    var ctxSec = el('section', 'inspector-section');
    ctxSec.appendChild(el('h4', null, 'Expediente / cápsula'));
    ctxSec.appendChild(el('p', 'meta',
      'estado: ' + (ctxMeta.status || 'unknown') +
      ' · revisión: ' + (ctxMeta.revision || '-')));
    grid.appendChild(ctxSec);

    panel.appendChild(grid);
  }

  function buildLazyInspector(item) {
    var wrap = el('div', 'inspector-wrap');
    var panelId = nextId('inspector-panel');
    var toggle = el('button', null, 'Abrir inspector de ' + item.taskId);
    toggle.type = 'button';
    toggle.setAttribute('data-testid', 'inspector-toggle');
    toggle.setAttribute('data-task-id', item.taskId);
    toggle.setAttribute('aria-expanded', 'false');
    toggle.setAttribute('aria-controls', panelId);

    var panel = el('div', 'inspector-panel');
    panel.id = panelId;
    panel.hidden = true;
    panel.setAttribute('role', 'region');
    panel.setAttribute('data-testid', 'inspector-panel');
    panel.setAttribute('data-task-id', item.taskId);
    panel.setAttribute('aria-label', 'Inspector de ' + item.taskId);

    toggle.addEventListener('click', function () {
      var isOpen = !panel.hidden;
      if (isOpen) {
        panel.hidden = true;
        toggle.setAttribute('aria-expanded', 'false');
        toggle.textContent = 'Abrir inspector de ' + item.taskId;
        toggle.focus();
        return;
      }
      panel.hidden = false;
      toggle.setAttribute('aria-expanded', 'true');
      toggle.textContent = 'Cerrar inspector de ' + item.taskId;
      var cacheKey = item.taskId + '::' + (item.currentRevision || item.expectedRevision || 'none');
      if (inspectorCache[cacheKey]) {
        renderInspectorContent(panel, item, inspectorCache[cacheKey]);
        return;
      }
      panel.textContent = '';
      panel.appendChild(el('p', 'meta', 'Cargando expediente, criterios, reserva y evidencia de ' + item.taskId + '...'));
      api(
        '/api/work/tasks/' + encodeURIComponent(item.taskId) + '/panels?include=context,eligibility,evidence,dossier,criteria,claim',
        'GET'
      ).then(function (data) {
        inspectorCache[cacheKey] = data;
        renderInspectorContent(panel, item, data);
      }).catch(function (error) {
        panel.textContent = '';
        panel.appendChild(el('p', 'state-failed', 'No se pudo cargar el inspector: ' + error.message));
      });
    });

    wrap.appendChild(toggle);
    wrap.appendChild(panel);
    return wrap;
  }

  function renderPreview(data) {
    if (data.binding) currentBinding = data.binding;
    lastItems = data.items || [];
    itemsRoot.textContent = '';
    var dirtyCount = 0;
    var mismatchCount = 0;
    var blockedByRevision = lastItems.some(itemHasRevisionMismatch);
    setApplyBlocked(blockedByRevision);

    lastItems.forEach(function (item) {
      var section = el('article', 'item' + (item.conflict ? ' conflict' : ''));
      var titleId = nextId('task-title');
      var metaId = nextId('task-meta');
      var badgeId = nextId('task-badge');
      var editorId = nextId('task-editor');
      section.setAttribute('data-testid', 'change-item');
      section.setAttribute('data-task-id', item.taskId);
      section.setAttribute('aria-labelledby', titleId);
      var title = el('h3', null, item.taskId);
      title.id = titleId;
      section.appendChild(title);
      var meta = el('p', 'meta',
        'esperada ' + item.expectedRevision + ' · vigente ' + item.currentRevision +
        ' · propuesta ' + (item.proposedRevision || '(sin cambios)') +
        ' · campos: ' + (item.changedFields || []).join(', '));
      meta.id = metaId;
      section.appendChild(meta);
      var conflictBox = renderConflict(item);
      if (conflictBox) section.appendChild(conflictBox);
      section.appendChild(renderVersionColumns([
        ['Original', item.original, item.expectedRevision || 'sin revisión'],
        ['Propuesta', item.proposed, item.proposedRevision || 'sin cambios'],
        ['Vigente', item.current, item.currentRevision || 'sin revisión']
      ], item.taskId));
      section.appendChild(buildLazyInspector(item));

      var base = baselineContent(item);
      var savedDraft = readDraft(currentBinding, item.taskId, item.expectedRevision);
      var isDirty = Boolean(savedDraft && savedDraft.content !== base);
      var revisionChanged = Boolean(isDirty && item.currentRevision && item.expectedRevision && item.currentRevision !== item.expectedRevision);
      var otherDrafts = findOtherRevisionDrafts(currentBinding, item.taskId, item.expectedRevision);

      var badge = el('span', 'draft-badge');
      badge.id = badgeId;
      badge.setAttribute('role', 'status');
      badge.setAttribute('aria-live', 'polite');
      badge.setAttribute('data-testid', 'change-item-draft-status');
      badge.hidden = !isDirty;
      if (isDirty) {
        dirtyCount += 1;
        badge.textContent = revisionChanged
          ? 'Borrador local en revisión anterior · requiere comparación · no incluido al aplicar'
          : 'Borrador local sin preparar · no incluido al aplicar por token';
      }

      if (revisionChanged) {
        mismatchCount += 1;
        section.appendChild(renderRevisionCompare(item, savedDraft, true, null, function () {
          removeDraft(currentBinding, item.taskId, item.expectedRevision);
          renderPreview({ binding: currentBinding, items: lastItems });
          showSummary('Borrador descartado para ' + item.taskId + '.', '');
        }));
      }

      otherDrafts.forEach(function (other) {
        mismatchCount += 1;
        section.appendChild(renderRevisionCompare(item, other, false, function () {
          writeDraft(currentBinding, item, other.content);
          storageRemove(other._storageKey);
          saveFocus(currentBinding, item.taskId, null);
          renderPreview({ binding: currentBinding, items: lastItems });
          showSummary('Borrador copiado para comparar en ' + item.taskId + '. Sin preparar ni aplicar.', '');
        }, function () {
          storageRemove(other._storageKey);
          renderPreview({ binding: currentBinding, items: lastItems });
          showSummary('Borrador de revisión anterior descartado para ' + item.taskId + '.', '');
        }));
      });

      var editorLabel = el('label', 'draft-label', 'Borrador propuesto local para ' + item.taskId);
      editorLabel.htmlFor = editorId;
      editorLabel.setAttribute('for', editorId);

      var editor = el('textarea');
      editor.id = editorId;
      editor.setAttribute('aria-describedby', metaId + ' ' + badgeId);
      editor.setAttribute('data-testid', 'change-item-draft');
      editor.setAttribute('data-task-id', item.taskId);
      editor.setAttribute('data-base-revision', item.expectedRevision || '');
      editor.value = isDirty ? savedDraft.content : base;

      section.appendChild(editorLabel);
      section.appendChild(badge);
      section.appendChild(editor);

      var actions = el('div', 'draft-actions');
      var save = el('button', null, 'Guardar borrador');
      save.setAttribute('data-testid', 'change-item-save-draft');
      save.setAttribute('aria-label', 'Guardar borrador de ' + item.taskId);
      save.type = 'button';
      save.addEventListener('click', function () {
        api('/api/tasks/changes/draft', 'POST', {
          token: currentToken, taskId: item.taskId, proposedContent: editor.value, reason: 'manual-draft'
        }).then(function (result) {
          showSummary('Borrador preservado localmente: ' + result.draft.draftId +
            ' (no incluido al aplicar por token sin volver a preparar).', 'state-confirmed');
        }).catch(function (error) { showSummary('No se pudo preservar el borrador: ' + error.message, 'state-failed'); });
      });

      var discard = el('button', null, 'Descartar borrador');
      discard.setAttribute('data-testid', 'change-item-discard-draft');
      discard.setAttribute('aria-label', 'Descartar borrador de ' + item.taskId);
      discard.type = 'button';
      discard.hidden = !isDirty;

      var confirmHost = el('span');

      function syncDraftState() {
        if (editor.value !== base) {
          writeDraft(currentBinding, item, editor.value);
          badge.textContent = 'Borrador local sin preparar · no incluido al aplicar por token';
          badge.hidden = false;
          discard.hidden = false;
        } else {
          removeDraft(currentBinding, item.taskId, item.expectedRevision);
          badge.hidden = true;
          discard.hidden = true;
          confirmHost.textContent = '';
        }
        saveFocus(currentBinding, item.taskId, editor);
        var currentDirty = dirtyDraftsForCurrentItems().length;
        updateSummaryForDrafts(currentDirty, mismatchCount);
      }

      editor.addEventListener('input', syncDraftState);
      editor.addEventListener('keydown', function (event) {
        if (!event || event.key !== 'Escape') return;
        if (editor.value !== base) {
          writeDraft(currentBinding, item, editor.value);
          badge.textContent = 'Borrador conservado con Esc para ' + (actor() || 'local') + ' · no incluido al aplicar por token';
          badge.hidden = false;
          discard.hidden = false;
        }
        saveFocus(currentBinding, item.taskId, editor);
        showSummary('Esc conserva el borrador para ' + (actor() || 'local') + ' en esta pestaña.', '');
      });
      editor.addEventListener('focus', function () {
        saveFocus(currentBinding, item.taskId, editor);
      });
      editor.addEventListener('blur', function () {
        saveFocus(currentBinding, item.taskId, editor);
      });

      discard.addEventListener('click', function () {
        confirmHost.textContent = '';
        var confirmWrap = el('span', 'inline-confirm');
        confirmWrap.setAttribute('data-testid', 'change-item-discard-confirm');
        confirmWrap.appendChild(el('span', null, '¿Descartar borrador de ' + item.taskId + '?'));
        var yesBtn = el('button', null, 'Confirmar descarte');
        yesBtn.type = 'button';
        yesBtn.setAttribute('data-testid', 'change-item-confirm-discard');
        yesBtn.addEventListener('click', function () {
          removeDraft(currentBinding, item.taskId, item.expectedRevision);
          editor.value = base;
          badge.hidden = true;
          discard.hidden = true;
          confirmHost.textContent = '';
          editor.focus();
          saveFocus(currentBinding, item.taskId, editor);
          var currentDirty = dirtyDraftsForCurrentItems().length;
          updateSummaryForDrafts(currentDirty, mismatchCount);
        });
        var noBtn = el('button', null, 'Cancelar');
        noBtn.type = 'button';
        noBtn.setAttribute('data-testid', 'change-item-cancel-discard');
        noBtn.addEventListener('click', function () {
          confirmHost.textContent = '';
          editor.focus();
        });
        confirmWrap.appendChild(yesBtn);
        confirmWrap.appendChild(noBtn);
        confirmHost.appendChild(confirmWrap);
        yesBtn.focus();
      });

      actions.appendChild(save);
      actions.appendChild(discard);
      actions.appendChild(confirmHost);
      section.appendChild(actions);
      itemsRoot.appendChild(section);
    });

    updateSummaryForDrafts(dirtyCount, mismatchCount);
    restoreLastFocus();
  }

  var HEX_64_RE = /^[0-9a-f]{64}$/i;

  function receiptConfirmed(entry) {
    return Boolean(entry && entry.state === 'confirmed' &&
      typeof entry.receiptId === 'string' && entry.receiptId.indexOf('rcpt-') === 0 &&
      typeof entry.resultingRevision === 'string' && HEX_64_RE.test(entry.resultingRevision));
  }

  function effectiveReceiptState(entry) {
    if (receiptConfirmed(entry)) return 'confirmed';
    if (!entry || !entry.state || entry.state === 'confirmed') return 'indeterminate';
    return entry.state;
  }

  function renderReceipt(data) {
    itemsRoot.textContent = '';
    var receipt = data.receipt || { items: [] };
    var receiptItems = receipt.items || [];
    var confirmedCount = 0;
    var rejectedCount = 0;
    var failedCount = 0;
    var indeterminateCount = 0;

    receiptItems.forEach(function (entry) {
      var section = el('article', 'item');
      var titleId = nextId('rcpt-title');
      var statusId = nextId('rcpt-status');
      var metaId = nextId('rcpt-meta');
      section.setAttribute('data-testid', 'change-item');
      section.setAttribute('data-task-id', entry.taskId || '');
      section.setAttribute('aria-labelledby', titleId);
      section.setAttribute('aria-describedby', statusId + ' ' + metaId);

      var title = el('h3', null, entry.taskId);
      title.id = titleId;
      section.appendChild(title);

      var state = effectiveReceiptState(entry);
      var statusEl;
      if (state === 'confirmed') {
        confirmedCount += 1;
        // A confirmation is only announced with a pertinent receipt:
        // state, receipt identity and resulting revision.
        statusEl = el('p', 'state-confirmed',
          'Confirmado · recibo ' + entry.receiptId + ' · revisión resultante ' + entry.resultingRevision +
          (entry.reconciled ? ' (reconciliado por identidad de operación)' : ''));
        statusEl.setAttribute('role', 'status');
      } else {
        if (state === 'rejected') rejectedCount += 1;
        else if (state === 'failed') failedCount += 1;
        else indeterminateCount += 1;

        var degraded = entry && entry.state === 'confirmed';
        var code = degraded ? (entry.code || 'MISSING_RECEIPT_EVIDENCE') : entry.code;
        var message = degraded
          ? (entry.message || 'confirmación sin recibo válido ni revisión resultante')
          : entry.message;
        statusEl = el('p', 'state-' + state,
          state + (code ? ' · ' + code : '') + (message ? ' · ' + message : ''));
        statusEl.setAttribute('role', 'alert');
      }
      statusEl.id = statusId;
      section.appendChild(statusEl);

      var meta = el('p', 'meta', 'operación ' + (entry.operationId || '-') + ' · esperada ' + (entry.expectedRevision || '-'));
      meta.id = metaId;
      section.appendChild(meta);
      itemsRoot.appendChild(section);
    });
    (data.conflicts || []).forEach(function (conflict) {
      var section = el('article', 'item conflict');
      var titleId = nextId('rcpt-conflict-title');
      section.setAttribute('data-testid', 'change-item');
      section.setAttribute('data-task-id', conflict.taskId || '');
      section.setAttribute('aria-labelledby', titleId);
      var title = el('h3', null, conflict.taskId);
      title.id = titleId;
      section.appendChild(title);
      section.appendChild(renderConflict({ conflict: conflict }));
      itemsRoot.appendChild(section);
    });
    var counts = 'confirmados ' + confirmedCount + ' · rechazados ' + rejectedCount +
      ' · fallidos ' + failedCount + ' · indeterminados ' + indeterminateCount;
    var allConfirmed = receiptItems.length > 0 && receiptItems.every(receiptConfirmed);
    var remaining = listScopeDrafts(currentBinding).length;
    var suffix = remaining > 0
      ? ' · ' + remaining + ' borrador(es) local(es) sin preparar no se incluyeron en esta aplicación.'
      : '';
    showSummary((allConfirmed ? 'Lote confirmado con recibos · ' + counts : 'Lote con elementos no confirmados · ' + counts) + suffix,
      allConfirmed ? 'state-confirmed' : '');
  }

  function reloadNow() {
    return api('/api/tasks/changes/' + encodeURIComponent(currentToken), 'GET').then(renderPreview)
      .catch(function (error) { showSummary('Error al releer: ' + error.message, 'state-failed'); });
  }

  function reload() {
    askPendingDecision('releer', reloadNow, reloadNow);
  }

  function redoNow() {
    return api('/api/tasks/changes/redo', 'POST', { token: currentToken }).then(function (data) {
      if (data.token) currentToken = data.token;
      renderPreview(data);
      var remaining = listScopeDrafts(currentBinding).length;
      showSummary('Propuesta rehecha sobre la revisión vigente (no deshace cambios ya aplicados). Sin efectos aplicados todavía.' +
        (remaining > 0 ? ' Compara tu(s) ' + remaining + ' borrador(es) local(es) antes de decidir.' : ''), '');
    }).catch(function (error) { showSummary('No se pudo rehacer la propuesta: ' + error.message, 'state-failed'); });
  }

  document.getElementById('reload').addEventListener('click', reload);
  document.getElementById('redo').addEventListener('click', function () {
    askPendingDecision('rehacer la propuesta', redoNow, redoNow);
  });
  document.getElementById('apply').addEventListener('click', function () {
    if (hasRevisionMismatch || lastItems.some(itemHasRevisionMismatch)) {
      setApplyBlocked(true);
      showSummary('Confirmación bloqueada: la revisión cambió tras la previsualización. Rehace la propuesta (no deshace cambios previos) o cancela y vuelve al origen.', 'state-rejected');
      return;
    }
    api('/api/tasks/changes/apply', 'POST', { token: currentToken }).then(renderReceipt)
      .catch(function (error) {
        showSummary('No se pudo aplicar el lote: ' + error.message, 'state-failed');
        if (error.message.indexOf('TASK_CHANGED') >= 0) reloadNow();
      });
  });

  reloadNow();
})();
