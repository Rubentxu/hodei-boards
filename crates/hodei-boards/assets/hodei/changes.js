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

  var DRAFT_PREFIX = 'hodei-boards:change-draft:v1:';
  var FOCUS_PREFIX = 'hodei-boards:change-focus:v1:';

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
    return encodeURIComponent(b.tenant) + '::' + encodeURIComponent(b.scope);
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

  function renderConflict(item) {
    var conflict = item.conflict;
    if (!conflict) return null;
    var box = el('div', 'conflict');
    box.appendChild(el('p', 'state-rejected', conflict.code + ': la tarea cambió tras la previsualización'));
    var cols = el('div', 'columns');
    [['Original', conflict.original], ['Propuesta', conflict.proposed], ['Vigente', conflict.current]].forEach(function (entry) {
      var col = document.createElement('div');
      col.appendChild(el('h4', null, entry[0]));
      col.appendChild(el('pre', null, entry[1]));
      cols.appendChild(col);
    });
    box.appendChild(cols);
    box.appendChild(el('p', 'meta',
      'revisión esperada ' + conflict.expectedRevision + ' · revisión vigente ' + conflict.currentRevision +
      ' · candidato preservado: ' + (conflict.preservedCandidate ? 'sí' : 'no') +
      ' · se puede rehacer: ' + (conflict.canRedo ? 'sí' : 'no')));
    return box;
  }

  function renderRevisionCompare(item, draft, isCurrentMismatch, onUseDraft, onDiscardDraft) {
    var box = el('div', 'compare-box');
    box.setAttribute('data-testid', 'draft-revision-compare');
    box.setAttribute('data-revision-mismatch', 'true');
    box.setAttribute('data-task-id', item.taskId);
    var heading = isCurrentMismatch
      ? 'Cambio de revisión detectado: compara tu borrador local (revisión ' + draft.baseRevision + ') con la vigente (' + item.currentRevision + ') antes de decidir.'
      : 'Existe un borrador previo de otra revisión (' + draft.baseRevision + '). Compara antes de incorporarlo a la revisión esperada (' + item.expectedRevision + ').';
    box.appendChild(el('p', 'state-rejected', heading));
    var cols = el('div', 'columns');
    [
      ['Borrador local (' + draft.baseRevision + ')', draft.content],
      ['Propuesta (' + item.expectedRevision + ')', baselineContent(item)],
      ['Vigente (' + item.currentRevision + ')', item.current || '(sin cambios)']
    ].forEach(function (entry) {
      var col = document.createElement('div');
      col.appendChild(el('h4', null, entry[0]));
      col.appendChild(el('pre', null, entry[1]));
      cols.appendChild(col);
    });
    box.appendChild(cols);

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
    if (dirtyCount > 0 || mismatchCount > 0) {
      var partsText = ['Previsualización cargada. Sin efectos aplicados todavía.'];
      if (dirtyCount > 0) {
        partsText.push(dirtyCount + ' borrador(es) local(es) conservado(s) sin preparar (no se incluyen al aplicar por token ni desde CLI).');
      }
      if (mismatchCount > 0) {
        partsText.push('Cambio de revisión pendiente de comparar (' + mismatchCount + ').');
      }
      showSummary(partsText.join(' '), '');
    } else {
      showSummary('Previsualización cargada. Sin efectos aplicados todavía.', '');
    }
  }

  function renderPreview(data) {
    if (data.binding) currentBinding = data.binding;
    lastItems = data.items || [];
    itemsRoot.textContent = '';
    var dirtyCount = 0;
    var mismatchCount = 0;

    lastItems.forEach(function (item) {
      var section = el('article', 'item' + (item.conflict ? ' conflict' : ''));
      section.setAttribute('data-testid', 'change-item');
      section.setAttribute('data-task-id', item.taskId);
      section.appendChild(el('h3', null, item.taskId));
      section.appendChild(el('p', 'meta',
        'esperada ' + item.expectedRevision + ' · vigente ' + item.currentRevision +
        ' · propuesta ' + (item.proposedRevision || '(sin cambios)') +
        ' · campos: ' + (item.changedFields || []).join(', ')));
      var conflictBox = renderConflict(item);
      if (conflictBox) section.appendChild(conflictBox);
      var cols = el('div', 'columns');
      [['Original', item.original], ['Propuesta', item.proposed], ['Vigente', item.current]].forEach(function (entry) {
        var col = document.createElement('div');
        col.appendChild(el('h4', null, entry[0]));
        col.appendChild(el('pre', null, entry[1] || '(sin cambios)'));
        cols.appendChild(col);
      });
      section.appendChild(cols);

      var base = baselineContent(item);
      var savedDraft = readDraft(currentBinding, item.taskId, item.expectedRevision);
      var isDirty = Boolean(savedDraft && savedDraft.content !== base);
      var revisionChanged = Boolean(isDirty && item.currentRevision && item.expectedRevision && item.currentRevision !== item.expectedRevision);
      var otherDrafts = findOtherRevisionDrafts(currentBinding, item.taskId, item.expectedRevision);

      var badge = el('span', 'draft-badge');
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

      var editor = el('textarea');
      editor.setAttribute('aria-label', 'Borrador propuesto local');
      editor.setAttribute('data-testid', 'change-item-draft');
      editor.setAttribute('data-task-id', item.taskId);
      editor.setAttribute('data-base-revision', item.expectedRevision || '');
      editor.value = isDirty ? savedDraft.content : base;

      section.appendChild(el('label', null, 'Borrador propuesto local'));
      section.appendChild(badge);
      section.appendChild(editor);

      var actions = el('div', 'draft-actions');
      var save = el('button', null, 'Guardar borrador');
      save.setAttribute('data-testid', 'change-item-save-draft');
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
      editor.addEventListener('focus', function () {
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

  function receiptConfirmed(entry) {
    return entry && entry.state === 'confirmed' &&
      typeof entry.receiptId === 'string' && entry.receiptId.indexOf('rcpt-') === 0 &&
      typeof entry.resultingRevision === 'string' && entry.resultingRevision.length === 64;
  }

  function renderReceipt(data) {
    itemsRoot.textContent = '';
    var receipt = data.receipt || { items: [] };
    (receipt.items || []).forEach(function (entry) {
      var section = el('article', 'item');
      section.setAttribute('data-testid', 'change-item');
      section.appendChild(el('h3', null, entry.taskId));
      if (receiptConfirmed(entry)) {
        // A confirmation is only announced with a pertinent receipt:
        // state, receipt identity and resulting revision.
        section.appendChild(el('p', 'state-confirmed',
          'Confirmado · recibo ' + entry.receiptId + ' · revisión resultante ' + entry.resultingRevision +
          (entry.reconciled ? ' (reconciliado por identidad de operación)' : '')));
      } else {
        section.appendChild(el('p', 'state-' + entry.state,
          (entry.state || 'desconocido') + (entry.code ? ' · ' + entry.code : '') + (entry.message ? ' · ' + entry.message : '')));
      }
      section.appendChild(el('p', 'meta', 'operación ' + entry.operationId + ' · esperada ' + (entry.expectedRevision || '-')));
      itemsRoot.appendChild(section);
    });
    (data.conflicts || []).forEach(function (conflict) {
      var section = el('article', 'item conflict');
      section.setAttribute('data-testid', 'change-item');
      section.appendChild(el('h3', null, conflict.taskId));
      section.appendChild(renderConflict({ conflict: conflict }));
      itemsRoot.appendChild(section);
    });
    var counts = 'confirmados ' + receipt.confirmed + ' · rechazados ' + receipt.rejected +
      ' · fallidos ' + receipt.failed + ' · indeterminados ' + receipt.indeterminate;
    var allConfirmed = (receipt.items || []).length > 0 && (receipt.items || []).every(receiptConfirmed);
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
      showSummary('Propuesta rehecha sobre el estado vigente. Sin efectos aplicados todavía.' +
        (remaining > 0 ? ' Compara tu(s) ' + remaining + ' borrador(es) local(es) antes de decidir.' : ''), '');
    }).catch(function (error) { showSummary('No se pudo rehacer la propuesta: ' + error.message, 'state-failed'); });
  }

  document.getElementById('reload').addEventListener('click', reload);
  document.getElementById('redo').addEventListener('click', function () {
    askPendingDecision('rehacer la propuesta', redoNow, redoNow);
  });
  document.getElementById('apply').addEventListener('click', function () {
    api('/api/tasks/changes/apply', 'POST', { token: currentToken }).then(renderReceipt)
      .catch(function (error) {
        showSummary('No se pudo aplicar el lote: ' + error.message, 'state-failed');
        if (error.message.indexOf('TASK_CHANGED') >= 0) reloadNow();
      });
  });

  reloadNow();
})();
