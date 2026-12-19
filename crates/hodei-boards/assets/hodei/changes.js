// Hodei change-proposal review UI (AG-04 / HDB-34).
// External self-hosted script: compatible with the hosted CSP (script-src 'self').
(function () {
  'use strict';
  var app = document.getElementById('hodei-change-app');
  if (!app) return;
  var parts = window.location.pathname.split('/').filter(Boolean);
  var token = decodeURIComponent(parts[parts.length - 1] || '');
  var currentToken = token;
  var actorInput = document.getElementById('actor');
  var summary = document.getElementById('summary');
  var itemsRoot = document.getElementById('items');

  function actor() {
    return actorInput ? actorInput.value.trim() : '';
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

  function renderPreview(data) {
    itemsRoot.textContent = '';
    (data.items || []).forEach(function (item) {
      var section = el('article', 'item' + (item.conflict ? ' conflict' : ''));
      section.setAttribute('data-testid', 'change-item');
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
      var editor = el('textarea');
      editor.setAttribute('aria-label', 'Borrador propuesto local');
      editor.setAttribute('data-testid', 'change-item-draft');
      editor.value = item.proposed || item.original || '';
      section.appendChild(el('label', null, 'Borrador propuesto local'));
      section.appendChild(editor);
      var save = el('button', null, 'Guardar borrador');
      save.setAttribute('data-testid', 'change-item-save-draft');
      save.type = 'button';
      save.addEventListener('click', function () {
        api('/api/tasks/changes/draft', 'POST', {
          token: currentToken, taskId: item.taskId, proposedContent: editor.value, reason: 'manual-draft'
        }).then(function (result) {
          showSummary('Borrador preservado localmente: ' + result.draft.draftId, 'state-confirmed');
        }).catch(function (error) { showSummary('No se pudo preservar el borrador: ' + error.message, 'state-failed'); });
      });
      section.appendChild(save);
      itemsRoot.appendChild(section);
    });
    showSummary('Previsualización cargada. Sin efectos aplicados todavía.', '');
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
    showSummary(allConfirmed ? 'Lote confirmado con recibos · ' + counts : 'Lote con elementos no confirmados · ' + counts,
      allConfirmed ? 'state-confirmed' : '');
  }

  function reload() {
    return api('/api/tasks/changes/' + encodeURIComponent(currentToken), 'GET').then(renderPreview)
      .catch(function (error) { showSummary('Error al releer: ' + error.message, 'state-failed'); });
  }

  document.getElementById('reload').addEventListener('click', reload);
  document.getElementById('redo').addEventListener('click', function () {
    api('/api/tasks/changes/redo', 'POST', { token: currentToken }).then(function (data) {
      if (data.token) currentToken = data.token;
      renderPreview(data);
      showSummary('Propuesta rehecha sobre el estado vigente. Sin efectos aplicados todavía.', '');
    }).catch(function (error) { showSummary('No se pudo rehacer la propuesta: ' + error.message, 'state-failed'); });
  });
  document.getElementById('apply').addEventListener('click', function () {
    api('/api/tasks/changes/apply', 'POST', { token: currentToken }).then(renderReceipt)
      .catch(function (error) {
        showSummary('No se pudo aplicar el lote: ' + error.message, 'state-failed');
        if (error.message.indexOf('TASK_CHANGED') >= 0) reload();
      });
  });

  reload();
})();
