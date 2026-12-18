# HDB-54 — Unificar el enlace de decisiones en dossier/cápsula con la vista de tarea

Correctiva de HDB-44 (P3). Base: `7157428` (origin/main). El runner
reproducible es [`compat/runner/hdb54_receipt.py`](../../runner/hdb54_receipt.py)
y el recibo es `receipt.json` en este directorio.

## Defecto (demostrado antes del arreglo)

La ruta dossier (`question_inputs`/`decision_inputs` en
`crates/hodei-boards/src/task_dossier.rs`) exponía el `decision_id` crudo
de la pregunta y listaba decisiones por contención exacta de id o por
`source_task`, sin unicidad, sin igualdad canónica, sin archivadas y sin
comprobar la promoción. La vista de tarea (CLI y MCP, fijada en HDB-44)
solo enlaza cuando hay exactamente un match activo/archivado por igualdad
canónica y `decision_matches_answer` es cierto; en caso contrario dice
«Project decision unavailable».

Reproducción pre-fix (pruebas nuevas, antes del cambio de código):

```text
cargo test -p hodei-boards --test dossier_work -- dossier_links dossier_never_links
test dossier_never_links_a_reused_decision_id ... FAILED
  assertion left == right failed: left: Some("decision-1") right: None
test dossier_never_links_an_ambiguous_active_and_archived_id ... FAILED
  assertion left == right failed: left: Some("decision-1") right: None
test dossier_links_a_valid_promotion_like_the_task_view ... ok
```

Es decir: con el id reutilizado por otra tarea/promoción, o duplicado
activo+archivado, el dossier presentaba `decision-1` como enlazada donde
la vista decía «unavailable».

## Corrección: un único seam de enlace

En `crates/hodei-boards-backlog/src/decisions.rs`:

- `linked_promoted_decision(decisions, task_id, question)` — único
  criterio: id promovido presente, exactamente un match por igualdad
  canónica (`decision_ids_equal`) entre las decisiones activas y
  archivadas aportadas, y `decision_matches_answer`. Devuelve la
  decisión enlazada o `PromotedDecisionRejection` (`NoPromotedId`,
  `NotFound`, `Ambiguous`, `PromotionMismatch`).
- `validated_question_decision_links(task_id, questions, decisions)` —
  mapa índice → id tal como la pregunta lo registra, solo para los
  enlaces que el seam acepta.

Consumidores migrados a esa única función:

- Vista MCP: `render_task` en `crates/hodei-boards/src/mcp/tools.rs`.
- Vista CLI: `task view` en `crates/hodei-boards/src/cli.rs`.
- Dossier: `question_inputs` y `decision_inputs` en
  `crates/hodei-boards/src/task_dossier.rs` (ahora reciben el conjunto
  activo+archivado cargado una vez por `decisions_with_known`); la lista
  `decisions` del dossier contiene exactamente las decisiones enlazadas
  por el seam. La cápsula (`ContextSource`) no transporta preguntas ni
  decisiones: el enlace vive en el dossier que la embebe, y esa ruta
  quedó cubierta.
- API local (perfil hosted): `question_inputs(&task, &[])` en
  `crates/hodei-boards/src/interfaces/local_api.rs` — sin corpus de
  decisiones autorizado, ninguna pregunta se presenta como enlazada y la
  dimensión sigue declarada desconocida, como ya estaba.

Las suites HDB-44 (`mcp_stdio`, `decisions_questions`) pasan sin tocar
ninguna aserción: el comportamiento de la vista no cambió, solo cambió
dónde vive el criterio.

## Pruebas

- Unidades del seam (`promoted_link_tests`): enlace válido, id reutilizado
  (`PromotionMismatch`), duplicado activo+archivado (`Ambiguous`), sin id
  (`NoPromotedId`) e id inexistente (`NotFound`).
- `dossier_work`: `dossier_links_a_valid_promotion_like_the_task_view`,
  `dossier_never_links_a_reused_decision_id`,
  `dossier_never_links_an_ambiguous_active_and_archived_id`, con paridad
  frente a `task view --plain` de la CLI.
- `mcp_stdio`: `mcp_view_and_dossier_capsule_agree_on_promoted_decision_links`
  — paridad MCP `task_view` == dossier (con cápsula embebida) en los tres
  casos, y `task_context_capsule` responde en los tres.

## Fuera de alcance (observado, sin tocar)

- `question_json` de la API local expone los campos crudos de la pregunta
  (`decisionId`, `pendingDecisionId`, `promotionId`): es la proyección
  del registro, no un enlace validado; no se modificó.
- La TUI muestra `question.decision_id` crudo en su detalle: superficie
  distinta del dossier/cápsula; no se modificó (ver riesgos en el informe).
