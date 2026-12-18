# Matriz de contratos y código — HDB-43 (Agent Skills A01)

Contraste de operaciones expuestas (CLI, MCP y API pública relevante) contra
los cuerpos Rust del producto en el commit
`c4e9a7668762eb252dfded5fff178af18e8eae53` (`origin/main` del producto, HEAD
de la rama `hdb-43/work` al auditar). Cada fila indica archivo:línea, símbolo,
consumidor real (suite, recibo o superficie que ejerce la operación) y
resultado.

## Método y lectura de resultados

- **PASS (fresco):** la operación la ejerce una suite ejecutada en esta
  auditoría sobre `c4e9a76` (ver «Evidencia re-ejecutada»).
- **PASS (adoptado):** la operación no se re-ejecutó aquí, pero un recibo
  previo la verificó y el código aplicable no cambió desde el HEAD de ese
  recibo (identidad comprobada con `git diff` sobre `crates/` o por cuerpo
  de función). El recibo se cita en la fila.
- **FAIL:** defecto demostrado con evidencia ejecutada. No se encontró
  ninguno (ver «Gaps»).
- **NOT_RUN:** no ejecutado en esta auditoría ni adoptable con identidad de
  código; se registra con su causa en «Registro NOT_RUN». Nunca se marca
  PASS por ausencia de error.

Fuentes de evidencia adoptadas: recibos `compat/evidence/hdb-17` (MCP contra
el oráculo, 158 casos PASS sobre `ae5b1f9`), `hdb-28` (matriz PAR-20 de 292
superficies sobre `61c88eb`), y `hdb-29`…`hdb-42` (uno por capacidad, todos
con veredictos AC en PASS salvo los dos NOT_RUN declarados de HDB-36). Los
HEAD de recibo son ancestros de `c4e9a76`; para HDB-36 (`21373a9`), HDB-38
(`d01759e`), HDB-39 (`43818a9`), HDB-40 (`e2d1a69`), HDB-41 (`eebeecd`) y
HDB-42 (`55c0eda`) el diff sobre `crates/` hasta `c4e9a76` está vacío (solo
hubo commits de refresco de recibo), por lo que su evidencia sigue vigente
sin cambios de código. Para HDB-29…HDB-35 y HDB-37 la evidencia se re-ejecutó
aquí (suite completa del workspace en verde, ver abajo).

### Evidencia re-ejecutada en esta auditoría

Entorno: `TMPDIR=/var/mnt/DiscoAgentic/Proyectos/10-rust/hodei-boards/lab/tmp-hdb43`
(fuera de `/tmp` y fuera de todo repositorio Git; ver nota de supuestos),
`CARGO_TARGET_DIR` bajo ese directorio, trabajo solo en el worktree
`lab/worktrees/hdb-43`.

| Comando | Resultado |
|---|---|
| `cargo test --workspace --offline --no-fail-fast` | 718 tests PASS, 1 FAIL ambiental explicado abajo; todas las suites de integración y unitarias en verde salvo ese caso |
| `cargo test -p hodei-boards --lib build_identity --offline` (con el `TMPDIR` correcto) | 8 PASS |
| `cargo test -p hodei-boards --test local_project --offline` (con el `TMPDIR` correcto) | 10 PASS |
| `cargo test -p hodei-boards --features fabric-wire --lib fabric_wire --offline` | 7 PASS |

Nota sobre el único FAIL de la primera pasada completa:
`build_identity::tests::detect_revision_without_git_repository_is_unknown` e
`init_requires_git_unless_no_git` fallaron cuando `TMPDIR` apuntaba dentro
del checkout principal del producto (Git ascendía fuera del directorio
temporal y encontraba ese repositorio). Con `TMPDIR` fuera de todo repo,
ambas suites pasan (8/8 y 10/10 arriba). Es un artefacto del entorno de
auditoría, no un defecto del producto: los recibos previos se generaron con
temporales fuera de repositorios y pasan igual.

## Resumen

Sobre `c4e9a76` se inventariaron 140 operaciones con veredicto:

| Superficie | PASS | FAIL | NOT_RUN |
|---|---:|---:|---:|
| A. Herramientas MCP (45) | 45 (40 frescos, 5 adoptados de HDB-17) | 0 | 0 |
| B. Operaciones CLI | 75 | 0 | 0 (los alcances visual/PTY van al registro) |
| C. API pública (filas por módulo) | 20 | 0 | 0 |
| Registro NOT_RUN | — | — | 5 entradas (NOT_RUN-1…5) |

Ningún FAIL demostrado. Los dos únicos NOT_RUN heredados de recibos
vigentes (servidor alojado standalone y publicación en registry) son
límites declarados, no regresiones; el resto del registro recoge alcance
no re-ejecutado en esta auditoría (viajes visuales, PTY y plataformas no
Linux).

## A. Herramientas MCP (45)

Contrato: `crates/hodei-boards/assets/mcp/tools.json` (45 herramientas).
Despacho: `crates/hodei-boards/src/mcp/tools.rs:256` (`call_tool_inner`); la
columna «Símbolo» cita la línea del despacho y la del manejador. Se comprobó
que el conjunto del contrato y el del despacho coinciden exactamente (45/45,
sin huérfanos en ningún sentido). Recursos: 5 guías
`backlog://workflow/*` + `backlog://init-required`
(`crates/hodei-boards/src/mcp/resources.rs:39`), prompts vacíos como el
oráculo (HDB-17).

| Operación | Símbolo (archivo:línea) | Consumidor real | Resultado |
|---|---|---|---|
| `get_backlog_instructions` | `mcp/tools.rs:257` (`instructions`) | `tests/mcp_stdio.rs`; recibo HDB-17 | PASS (fresco) |
| `task_view` | `mcp/tools.rs:258`, manejador `:402` (`task_view`) | `tests/mcp_stdio.rs`, `tests/task_mutations.rs` | PASS (fresco) |
| `task_list` | `mcp/tools.rs:259`, manejador `:997` (`task_list`) | `tests/mcp_stdio.rs` | PASS (fresco) |
| `task_search` | `mcp/tools.rs:260`, manejador `:1147` (`task_search`) | `tests/mcp_stdio.rs`, `tests/search_filters.rs` | PASS (fresco) |
| `task_create` | `mcp/tools.rs:261`, manejador `:1222` (`task_create`) | `tests/mcp_stdio.rs`, `tests/task_mutations.rs` | PASS (fresco) |
| `task_edit` | `mcp/tools.rs:262`, manejador `:1337` (`task_edit`) | `tests/mcp_stdio.rs`, `tests/task_mutations.rs`, `tests/task_content_edit.rs` | PASS (fresco) |
| `task_archive` | `mcp/tools.rs:263`, manejador `:1442` (`task_archive`) | `tests/mcp_stdio.rs`, `tests/task_lifecycle.rs` | PASS (fresco) |
| `task_restore` | `mcp/tools.rs:264`, manejador `:1475` (`task_restore`) | `tests/mcp_stdio.rs`, `tests/task_lifecycle.rs` | PASS (fresco) |
| `task_delete` | `mcp/tools.rs:265`, manejador `:1495` (`task_delete`) | Recibo HDB-17 (casos `tasks: delete active/archived/missing` PASS contra el oráculo); cuerpo idéntico en `c4e9a76`; CLI equivalente en `tests/task_lifecycle.rs` | PASS (adoptado HDB-17) |
| `task_ask` | `mcp/tools.rs:266`, manejador `:1518` (`task_ask`) | Recibo HDB-17 (`tasks: ask` PASS); cuerpo idéntico en `c4e9a76`; CLI equivalente en `tests/decisions_questions.rs` | PASS (adoptado HDB-17) |
| `task_answer` | `mcp/tools.rs:267`, manejador `:1537` (`task_answer`) | Recibo HDB-17 (`tasks: answer` PASS); cuerpo idéntico en `c4e9a76`; CLI equivalente en `tests/decisions_questions.rs` | PASS (adoptado HDB-17) |
| `task_promote_answer` | `mcp/tools.rs:268`, manejador `:1558` (`task_promote_answer`) | Recibo HDB-17 (`tasks: promote answer` PASS); cuerpo idéntico en `c4e9a76`; CLI equivalente en `tests/decisions_questions.rs` | PASS (adoptado HDB-17) |
| `task_explain_eligibility` | `mcp/tools.rs:269`, manejador `:873` (`task_explain_eligibility`) | `tests/claims.rs` (misma consulta CLI/MCP/API), `tests/hosted_claims.rs`; recibo HDB-29 | PASS (fresco) |
| `task_semantic_explain` | `mcp/tools.rs:270`, manejador `:595` (`task_semantic_explain`) | `tests/semantic_query.rs`; recibo HDB-37 | PASS (fresco) |
| `task_context_capsule` | `mcp/tools.rs:271`, manejador `:624` (`task_context_capsule`) | `tests/context_capsule.rs`; recibo HDB-30 | PASS (fresco) |
| `task_claim` | `mcp/tools.rs:272`, manejador `:899` (`task_claim`) | `tests/claims.rs`, `tests/hosted_claims.rs` (MCP alojado comparte los casos de uso); recibo HDB-29 | PASS (fresco) |
| `task_renew` | `mcp/tools.rs:273`, manejador `:930` (`task_renew_release`) | `tests/claims.rs`, `tests/hosted_claims.rs`; recibo HDB-29 | PASS (fresco) |
| `task_release` | `mcp/tools.rs:274`, manejador `:930` (`task_renew_release`) | `tests/claims.rs`, `tests/hosted_claims.rs`; recibo HDB-29 | PASS (fresco) |
| `task_evidence_list` | `mcp/tools.rs:275`, manejador `:477` (`task_evidence_list`) | `tests/evidence.rs`, `tests/evidence_hosted.rs`; recibo HDB-31 | PASS (fresco) |
| `task_evidence_add` | `mcp/tools.rs:276`, manejador `:496` (`task_evidence_add`) | `tests/evidence.rs`; recibo HDB-31 | PASS (fresco) |
| `task_evidence_accept` | `mcp/tools.rs:277`, manejador `:552` (`task_evidence_accept`) | `tests/evidence.rs`, `tests/evidence_hosted.rs`; recibo HDB-31 | PASS (fresco) |
| `task_change_preview` | `mcp/tools.rs:278`, manejador `:706` (`task_change_preview`) | `tests/task_changes.rs`; recibo HDB-34 | PASS (fresco) |
| `task_change_apply` | `mcp/tools.rs:279`, manejador `:748` (`task_change_apply`) | `tests/task_changes.rs`, `tests/task_changes_hosted.rs`; recibo HDB-34 | PASS (fresco) |
| `task_change_view` | `mcp/tools.rs:280`, manejador `:795` (`task_change_view`) | `tests/task_changes.rs`; recibo HDB-34 | PASS (fresco) |
| `task_change_draft` | `mcp/tools.rs:281`, manejador `:820` (`task_change_draft`) | `tests/task_changes.rs`; recibo HDB-34 | PASS (fresco) |
| `task_change_redo` | `mcp/tools.rs:282`, manejador `:849` (`task_change_redo`) | `tests/task_changes.rs`; recibo HDB-34 | PASS (fresco) |
| `milestone_list` | `mcp/tools.rs:283`, manejador `:1583` (`milestone_list`) | `tests/mcp_stdio.rs` | PASS (fresco) |
| `milestone_add` | `mcp/tools.rs:284`, manejador `:1735` (`milestone_add`) | `tests/mcp_stdio.rs` | PASS (fresco) |
| `milestone_rename` | `mcp/tools.rs:285`, manejador `:1772` (`milestone_rename`) | `tests/mcp_stdio.rs` | PASS (fresco) |
| `milestone_remove` | `mcp/tools.rs:286`, manejador `:1842` (`milestone_remove`) | `tests/mcp_stdio.rs` | PASS (fresco) |
| `milestone_archive` | `mcp/tools.rs:287`, manejador `:1894` (`milestone_archive`) | `tests/mcp_stdio.rs` | PASS (fresco) |
| `definition_of_done_defaults_get` | `mcp/tools.rs:288`, manejador `:1947` (`dod_get`) | `tests/mcp_stdio.rs` | PASS (fresco) |
| `definition_of_done_defaults_upsert` | `mcp/tools.rs:289`, manejador `:1966` (`dod_upsert`) | `tests/mcp_stdio.rs` | PASS (fresco) |
| `document_list` | `mcp/tools.rs:290`, manejador `:2144` (`document_list`) | `tests/mcp_stdio.rs`, `tests/doc_mutations.rs` | PASS (fresco) |
| `document_view` | `mcp/tools.rs:291`, manejador `:2169` (`document_view`) | `tests/mcp_stdio.rs`, `tests/doc_mutations.rs` | PASS (fresco) |
| `document_create` | `mcp/tools.rs:292`, manejador `:2184` (`document_create`) | `tests/mcp_stdio.rs`, `tests/doc_mutations.rs` | PASS (fresco) |
| `document_update` | `mcp/tools.rs:293`, manejador `:2221` (`document_update`) | `tests/mcp_stdio.rs`, `tests/doc_mutations.rs` | PASS (fresco) |
| `document_archive` | `mcp/tools.rs:294`, manejador `:2291` (`document_change`) | `tests/mcp_stdio.rs`, `tests/doc_mutations.rs` | PASS (fresco) |
| `document_restore` | `mcp/tools.rs:295`, manejador `:2291` (`document_change`) | `tests/mcp_stdio.rs`, `tests/doc_mutations.rs` | PASS (fresco) |
| `document_delete` | `mcp/tools.rs:296`, manejador `:2291` (`document_change`) | `tests/mcp_stdio.rs`, `tests/doc_mutations.rs`; recibo HDB-17 (`records: document delete archived`) | PASS (fresco) |
| `document_search` | `mcp/tools.rs:297`, manejador `:2330` (`document_search`) | `tests/mcp_stdio.rs`, `tests/search_filters.rs` | PASS (fresco) |
| `decision_list` | `mcp/tools.rs:298`, manejador `:2383` (`decision_list`) | Recibo HDB-17 (`records: decision list` PASS); cuerpo idéntico en `c4e9a76`; CLI equivalente en `tests/decisions_questions.rs` | PASS (adoptado HDB-17) |
| `decision_view` | `mcp/tools.rs:299`, manejador `:2421` (`decision_view`) | `tests/mcp_stdio.rs`; recibo HDB-17 | PASS (fresco) |
| `decision_create` | `mcp/tools.rs:300`, manejador `:2443` (`decision_create`) | `tests/mcp_stdio.rs`, `tests/decisions_questions.rs` | PASS (fresco) |
| `decision_update` | `mcp/tools.rs:301`, manejador `:2463` (`decision_update`) | `tests/mcp_stdio.rs`, `tests/decisions_questions.rs` | PASS (fresco) |

Modo workspace: en una selección de proyecto del workspace, los mismos
manejadores se anuncian con prefijo `workspace_*` para documentos y
decisiones (`mcp/tools.rs:2542`); consumidor: sonda `workspace-mcp-probe.json`
de HDB-28 (13/13 contra el oráculo, adoptada) y `tests/workspace.rs` (fresco).

## B. Operaciones CLI

Despacho principal: `crates/hodei-boards/src/cli.rs:1521` (`run`). Todas las
filas se ejercieron en esta auditoría por las suites citadas (verdes sobre
`c4e9a76`), salvo las dos notas de alcance del registro NOT_RUN (viajes
visuales de navegador/TUI), que no afectan al resultado funcional de la fila.

| Operación | Símbolo (archivo:línea) | Consumidor real | Resultado |
|---|---|---|---|
| `--help` / `--version` (identidad de build) | `cli.rs:1544`, `build_info::version_line` | `tests/cli.rs`, unitarias de `build_identity.rs` (8 PASS frescos) | PASS (fresco) |
| `init` | `cli.rs:1646` (`run_init`) sobre `backlog/project.rs:608` (`initialize_project`) | `tests/local_project.rs` (10 PASS frescos), `tests/cli.rs` | PASS (fresco) |
| `config get` | `cli.rs:1923` (`run_config`) → `config_get` | `tests/local_project.rs`, `tests/cli.rs` | PASS (fresco) |
| `config set` | `cli.rs:1923` (`run_config`) → `config_set` | `tests/local_project.rs` | PASS (fresco) |
| `config list` | `cli.rs:1923` (`run_config`) → `config_list` | `tests/local_project.rs`, `tests/cli.rs` | PASS (fresco) |
| `task list` (texto, JSON y `--watch`) | `cli.rs:3411` → `task_list:3522`, `run_task_list_watch:3944` | `tests/cli.rs`, `tests/task_mutations.rs`, `tests/search_filters.rs` | PASS (fresco) |
| `task view` | `cli.rs:3412` → `task_view:4129` | `tests/cli.rs`, `tests/task_mutations.rs` | PASS (fresco) |
| `task create` | `cli.rs:3413` → `task_create:5359` sobre `backlog/mutate.rs:2830` (`create_task`) | `tests/task_mutations.rs`, `tests/git_write_integration.rs` | PASS (fresco) |
| `task edit` | `cli.rs:3414` → `task_edit_with_mode:5705` sobre `backlog/mutate.rs:4041` (`edit_task`) | `tests/task_mutations.rs`, `tests/task_content_edit.rs` | PASS (fresco) |
| `task archive` | `cli.rs:3415` → `task_lifecycle_simple:5542` sobre `backlog/lifecycle.rs:285` (`archive_task`) | `tests/task_lifecycle.rs` | PASS (fresco) |
| `task delete` | `cli.rs:3416` → `task_lifecycle_simple:5542` sobre `backlog/lifecycle.rs:415` (`delete_task`) | `tests/task_lifecycle.rs` | PASS (fresco) |
| `task restore` | `cli.rs:3417` → `task_lifecycle_simple:5542` sobre `backlog/lifecycle.rs:347` (`restore_task`) | `tests/task_lifecycle.rs` | PASS (fresco) |
| `task demote` | `cli.rs:3430` → `task_lifecycle_simple:5542` sobre `backlog/lifecycle.rs:513` (`demote_task`) | `tests/task_lifecycle.rs`, `tests/mcp_stdio.rs` (edit demote) | PASS (fresco) |
| `task ask` | `cli.rs:3418` → `task_ask:9780` | `tests/decisions_questions.rs` | PASS (fresco) |
| `task answer` | `cli.rs:3419` → `task_answer:9857` | `tests/decisions_questions.rs` | PASS (fresco) |
| `task promote-answer` | `cli.rs:3420` → `task_promote_answer:9937` sobre `backlog/promotion.rs:131` (`promote_answer`) | `tests/decisions_questions.rs` | PASS (fresco) |
| `task explain` (elegibilidad) | `cli.rs:3421` → `task_explain:4353` sobre `task_claims.rs:111` (`explain_task`) | `tests/claims.rs`; recibo HDB-29 | PASS (fresco) |
| `task claim` / `task renew` / `task release` | `cli.rs:3423` → `task_claim_cmd:4510` sobre `task_claims.rs` (`claim_task:51`, `renew_task:72`, `release_task:91`) | `tests/claims.rs`, `tests/hosted_claims.rs`; recibo HDB-29 | PASS (fresco) |
| `task semantic-explain` | `cli.rs:3422` → `task_semantic_explain:4407` sobre `semantic_query.rs:1508` (`explain_task_semantic`) | `tests/semantic_query.rs`; recibo HDB-37 | PASS (fresco) |
| `task evidence list\|add\|claim\|evaluate\|accept\|export\|import` | `cli.rs:3426` → `task_evidence_cmd:4957` sobre `task_evidence.rs` (`view:298`, `add_support:146`, `add_claim:188`, `add_evaluation:215`, `accept:263`, `export:316`, `import:328`) | `tests/evidence.rs`, `tests/evidence_hosted.rs`; recibo HDB-31 | PASS (fresco) |
| `task change preview\|apply\|view\|draft\|redo` | `cli.rs:3427` → `task_change_cmd:4594` sobre `task_changes.rs` (`preview_changes:484`, `apply_change:654`, `view_change:565`, `preserve_draft:1170`, `redo_change:1217`) | `tests/task_changes.rs`, `tests/task_changes_hosted.rs`; recibo HDB-34 | PASS (fresco) |
| `task execution request\|deliver\|reconcile\|state\|demo` | `cli.rs:3428` → `task_execution_cmd:11200` sobre `task_execution.rs` (`build_local_request:956`, `run_demo:1024`) | `tests/execution_receipts.rs`; recibo HDB-35 (HEAD `aa1e57e`, código sin cambios desde entonces) | PASS (fresco) |
| `task fabric register\|link\|start\|observe\|status\|custody\|show` | `cli.rs:3429` → `task_fabric_cmd:11597` sobre `fabric_adapter.rs` (`open_local:1189`) | `tests/fabric_adapter.rs`; recibo HDB-38 con servidor Fabric real (HEAD `d01759e`, código sin cambios desde entonces; adoptado para el tramo live) | PASS (fresco + adoptado live) |
| `branch list` | `cli.rs:3969` (`run_branch`) sobre `backlog/branch_view.rs` | `tests/branch_views.rs` | PASS (fresco) |
| `draft list` | `cli.rs:6978` → `draft_list:6993` sobre `backlog/lifecycle.rs:957` (`list_drafts`) | `tests/task_mutations.rs`, `tests/task_lifecycle.rs` | PASS (fresco) |
| `draft view` | `cli.rs:6946` (`run_draft`, conjunto `view`) → `draft_view:7242` sobre `backlog/lifecycle.rs:977` (`view_draft`) | `tests/task_mutations.rs` | PASS (fresco) |
| `draft create` | `cli.rs:6979` → `draft_create:7140` sobre `backlog/lifecycle.rs:1160` (`create_draft`) | `tests/task_mutations.rs` | PASS (fresco) |
| `draft edit` | `cli.rs:6980` → `task_edit_with_mode:5705` sobre `backlog/lifecycle.rs:1131` (`edit_draft`) | `tests/task_mutations.rs` | PASS (fresco) |
| `draft archive` | `cli.rs:6981` → `draft_archive:7287` sobre `backlog/lifecycle.rs:989` (`archive_draft`) | `tests/task_lifecycle.rs` | PASS (fresco) |
| `draft promote` | `cli.rs:6982` → `draft_promote:7341` sobre `backlog/lifecycle.rs:1030` (`promote_draft`) | `tests/task_lifecycle.rs`, `tests/mcp_stdio.rs` | PASS (fresco) |
| `doc create` | `cli.rs:7414` → `doc_create:7439` | `tests/doc_mutations.rs` | PASS (fresco) |
| `doc update` | `cli.rs:7415` → `doc_update:7512` | `tests/doc_mutations.rs`, `tests/document_lock_interop.rs` | PASS (fresco) |
| `doc view` | `cli.rs:7416` → `doc_view:7623` | `tests/doc_mutations.rs`, `tests/mcp_stdio.rs` | PASS (fresco) |
| `doc list` | `cli.rs:7417` → `doc_list:7755` | `tests/doc_mutations.rs` | PASS (fresco) |
| `doc search` | `cli.rs:7418` → `doc_search:7883` sobre `backlog/search.rs:586` (`search`) | `tests/search_filters.rs` | PASS (fresco) |
| `doc archive` / `doc restore` / `doc delete` | `cli.rs:7419` → `doc_change:8094` | `tests/doc_mutations.rs` | PASS (fresco) |
| `decision create` | `cli.rs:10027` → `decision_create:10051` | `tests/decisions_questions.rs`, `tests/mcp_stdio.rs` | PASS (fresco) |
| `decision edit` | `cli.rs:10028` → `decision_edit:10128` | `tests/decisions_questions.rs` | PASS (fresco) |
| `decision view` | `cli.rs:10029` → `decision_view:10231` | `tests/decisions_questions.rs`, `tests/mcp_stdio.rs` | PASS (fresco) |
| `decision list` | `cli.rs:10030` → `decision_list:10299` | `tests/decisions_questions.rs` | PASS (fresco) |
| `decision archive` / `decision restore` / `decision delete` | `cli.rs:10031` → `decision_change:10445` | `tests/decisions_questions.rs` | PASS (fresco) |
| `search` | `cli.rs:2526` (`run_search`) sobre `backlog/search.rs:586` (`search`) | `tests/search_filters.rs` | PASS (fresco) |
| `doctor` (diagnóstico y `--fix`) | `cli.rs:10585` (`run_doctor`) sobre `backlog/doctor.rs:826` (`diagnose`), `:1078` (`preview_repair`), `:1240` (`apply_repair`) | `tests/doctor_repairs.rs` | PASS (fresco) |
| `cleanup` | `cli.rs:10991` (`run_cleanup`) sobre `backlog/doctor.rs:1517` (`select_cleanup_candidates`), `:1624` (`archive_terminal_tasks`) | `tests/doctor_repairs.rs` | PASS (fresco) |
| `milestone list` | `cli.rs:6388` → `milestone_list:6491` sobre `backlog/milestones.rs:661` (`list_active_milestones`) | `tests/milestone_fencing.rs`, `tests/mcp_stdio.rs` | PASS (fresco) |
| `milestone add` | `cli.rs:6389` → `milestone_add:6627` sobre `backlog/milestones.rs:903` (`add_milestone`) | `tests/milestone_fencing.rs` | PASS (fresco) |
| `milestone rename` | `cli.rs:6390` → `milestone_rename:6683` sobre `backlog/milestones.rs:973` (`rename_milestone`) | `tests/milestone_fencing.rs` | PASS (fresco) |
| `milestone remove` | `cli.rs:6391` → `milestone_remove:6776` sobre `backlog/milestones.rs:1220` (`remove_milestone`) | `tests/milestone_fencing.rs` | PASS (fresco) |
| `milestone archive` | `cli.rs:6392` → `milestone_archive:6859` sobre `backlog/milestones.rs:1340` (`archive_milestone`) | `tests/milestone_fencing.rs` | PASS (fresco) |
| `extension export` / `extension import` | `cli.rs:8185` (`run_extension:8179`) sobre `backlog/extension.rs:1274` (`build_export_document`), `:1692` (`prepare_import_for_task`) | `tests/extension.rs` | PASS (fresco) |
| `context <id>` (cápsula) | `cli.rs:8273` (`run_context`) sobre `task_context.rs:543` (`build_local`), `:380` (`build_authorized_capsule`) | `tests/context_capsule.rs`; recibo HDB-30 | PASS (fresco) |
| `work my-work` | `cli.rs:8564` (`run_work:8547`) sobre `work_experience.rs:246` (`my_work_local`) | `tests/work_experience.rs`; recibo HDB-39 | PASS (fresco) |
| `work saved-queries` | `cli.rs:8590` → `run_work_saved_queries:8725` sobre `work_experience.rs:396` (`save_query_local`), `:411` (`list_saved_queries_local`) | `tests/work_experience.rs` | PASS (fresco) |
| `work open` | `cli.rs:8591` sobre `work_experience.rs:512` (`open_deep_link_local`) | `tests/work_experience.rs` | PASS (fresco) |
| `work panels` | `cli.rs:8615` sobre `work_experience.rs:651` (`panels_local`) | `tests/work_experience.rs` | PASS (fresco) |
| `work sources` | `cli.rs:8662` sobre `work_experience.rs:724` (`sources_local`) | `tests/work_experience.rs` | PASS (fresco) |
| `work shell` | `cli.rs:8681` sobre `work_experience.rs:841` (`shell_local`) | `tests/work_experience.rs` | PASS (fresco) |
| `plan iteration` | `cli.rs:9120` (`run_plan:9104`) sobre `work_experience.rs:886` (`planning_view_local`) | `tests/planning_work.rs`, `tests/planning.rs`; recibo HDB-40 | PASS (fresco) |
| `plan backlog` | `cli.rs:9143` sobre `core/planning.rs:472` (`build_planning_view`) | `tests/planning_work.rs`, `tests/planning.rs` | PASS (fresco) |
| `plan hierarchy` | `cli.rs:9160` sobre `work_experience.rs:944` (`hierarchy_local`) | `tests/planning_work.rs` | PASS (fresco) |
| `plan assign` | `cli.rs:9176` sobre `backlog/planning.rs:143` (`assign_planning`) vía `work_experience.rs:975` (`assign_planning_local`) | `tests/planning_work.rs` | PASS (fresco) |
| `plan move-iteration` | `cli.rs:9235` sobre `core/planning.rs:941` (`preview_bulk_iteration_change`) vía `work_experience.rs:1036` (`bulk_iteration_local`) | `tests/planning_work.rs`, `tests/planning.rs` | PASS (fresco) |
| `portfolio list` / `portfolio rebuild` | `cli.rs:9420` (`run_portfolio:9398`) sobre `portfolio.rs:347` (`portfolio_local`), `:366` (`rebuild_portfolio_local`) | `tests/portfolio_work.rs`; recibo HDB-41 | PASS (fresco) |
| `portfolio open` | `cli.rs:9441` sobre `portfolio.rs:415` (`open_link_local`) y `core/portfolio.rs:1111` (`open_portable_link`) | `tests/portfolio_work.rs` | PASS (fresco) |
| `portfolio edit` | `cli.rs:9460` sobre `portfolio.rs:466` (`edit_via_portfolio_local`) | `tests/portfolio_work.rs` | PASS (fresco) |
| `dossier <id>` | `cli.rs:8195` (`run_dossier`) sobre `task_dossier.rs:415` (`dossier_local`) y `core/dossier.rs:1776` (`build_dossier`) | `tests/dossier_work.rs`; recibo HDB-42 (HEAD `55c0eda`, código sin cambios desde entonces) | PASS (fresco) |
| `board` (TUI kanban, texto en pipe) | `cli.rs:1562` → `tui.rs:79` (`run_board_command`), `:757` (`render_board_markdown`) | Unitarias de `tui.rs` (frescas); viajes PTY: ver NOT_RUN-4 | PASS (fresco) |
| `overview` (TUI de estadísticas) | `cli.rs:1563` → `run_overview_cmd:827`, `tui.rs:1487` (`run_overview`) | Unitarias de `tui.rs` (frescas) | PASS (fresco) |
| `browser` (API local + eventos) | `cli.rs:1564` → `browser.rs:49` (`run`); exportación estática `browser_export.rs:61` (`route`) | `tests/interfaces.rs`, `tests/api_local.rs`, unitarias de `browser.rs` (frescas); viajes visuales: ver NOT_RUN-3 | PASS (fresco) |
| `workspace list` | `cli.rs:736` → `run_workspace_list:930` sobre `backlog/workspace.rs` | `tests/workspace.rs` | PASS (fresco) |
| `workspace browse` | `cli.rs:737` → `run_workspace_browse_cmd:810`, `tui.rs:1504` (`run_workspace_browse`) | `tests/workspace.rs`; TUI interactiva: ver NOT_RUN-4 | PASS (fresco) |
| `instructions [guide]` | `cli.rs:645` (`run_instructions`) | `tests/cli.rs`; recibo HDB-17 (`cli instructions task-* matches the oracle`) | PASS (fresco) |
| `agents --update-instructions` | `cli.rs:1047` (`run_agents`) sobre `backlog/lib.rs:274` (`update_agent_instruction_file`) | `tests/cli.rs` | PASS (fresco) |
| `mcp start` | `cli.rs:1573` → `crate::mcp::run` | `tests/mcp_stdio.rs` (21 tests); recibo HDB-17 | PASS (fresco) |
| `completion install` | `cli.rs:1574` → `completion.rs:230` (`run`) | `tests/completions.rs`; recibo HDB-28 (superficies de completions PASS) | PASS (fresco) |

## C. API pública relevante (núcleo puro, casos de uso, almacén)

Filas agrupadas por módulo: se citan los símbolos operativos principales con
su línea; los tipos públicos de cada módulo se ejercen a través de las
mismas suites. El núcleo (`hodei-boards-core`) es puro por contrato
(AGENTS.md del producto: sin SQL, HTTP, Git ni evaluadores de autorización).

| Operación (módulo) | Símbolo (archivo:línea) | Consumidor real | Resultado |
|---|---|---|---|
| Claims: decidir claim/renew/release, confirmar, verificar delegación | `core/claims.rs:566` (`decide_claim`), `:662` (`decide_renew`), `:684` (`decide_release`), `:701` (`check_confirmation`), `:432` (`verify_delegation`); casos locales `task_claims.rs:51`, alojados `hosted_claims.rs` | Unitarias de `claims` (frescas); `tests/claims.rs`, `tests/hosted_claims.rs`; recibo HDB-29 | PASS (fresco) |
| Contexto: construir cápsula y delta | `core/context.rs:1498` (`build_capsule`), `:885` (`context_hrn`); `task_context.rs:380` (`build_authorized_capsule`) | Unitarias de `context` (frescas); `tests/context_capsule.rs`; recibo HDB-30 | PASS (fresco) |
| Evidencia: informe, estados de soporte, referencias | `core/evidence.rs:834` (`build_report`), `:664` (`derive_support_state`), `:968` (`validate_references`); `task_evidence.rs:298` (`view`) | Unitarias de `evidence` (frescas); `tests/evidence.rs`, `tests/evidence_hosted.rs`; recibo HDB-31 | PASS (fresco) |
| Propuestas: preview con token, recibos, reconciliación | `core/proposal.rs:267` (`preview_fingerprint`), `:283` (`mint_preview_token`), `:307` (`validate_preview_token`), `:586` (`reconcile_pending`); `task_changes.rs:484` (`preview_changes`) | Unitarias de `proposal` (frescas); `tests/task_changes.rs`, `tests/task_changes_hosted.rs`; recibo HDB-34 | PASS (fresco) |
| Ejecución: evaluar recibos, estado de entrega | `core/execution.rs:692` (`evaluate_receipt`), `:800` (`derive_delivery_state`), `:812` (`latest_result_receipt`); `task_execution.rs:956` (`build_local_request`) | Unitarias de `execution` (frescas); `tests/execution_receipts.rs`; recibo HDB-35 | PASS (fresco) |
| Federación: índice, revisión del propietario, navegación | `core/federation.rs:489` (`index_decision`), `:518` (`check_owner_revision`), `:617` (`project_navigation`); `federation.rs` (composición binaria) | Unitarias de `federation` (frescas); `tests/federation.rs`; recibo HDB-32 | PASS (fresco) |
| Semántica: explicación acotada compartida | `semantic_query.rs:1073` (`build_semantic_explanation`), `:1508` (`explain_task_semantic`) sobre elegibilidad y evidencia | `tests/semantic_query.rs`; recibo HDB-37 | PASS (fresco) |
| Experiencia de trabajo: mi trabajo, consultas guardadas, paneles, shell | `core/experience.rs:468` (`build_my_work`), `:668` (`execute_saved_query`); `work_experience.rs` (`my_work_local:246`, `shell_local:841`) | Unitarias de `experience` (frescas); `tests/work_experience.rs`; recibo HDB-39 | PASS (fresco) |
| Planificación: vista por iteración, jerarquía, vista previa masiva | `core/planning.rs:472` (`build_planning_view`), `:752` (`build_hierarchy_view`), `:941` (`preview_bulk_iteration_change`); `backlog/planning.rs:143` (`assign_planning`) | Unitarias de `planning` (frescas); `tests/planning_work.rs`, `tests/planning.rs`; recibo HDB-40 | PASS (fresco) |
| Portafolio: vista multiproyecto y enlaces portables | `core/portfolio.rs:756` (`build_portfolio_view`), `:1111` (`open_portable_link`); `portfolio.rs:347` (`portfolio_local`) | Unitarias de `portfolio` (frescas); `tests/portfolio_work.rs`; recibo HDB-41 | PASS (fresco) |
| Expediente: composición de planos nativo, observado y de evidencia | `core/dossier.rs:1776` (`build_dossier`), `:749` (`dossier_intervention_id`); `task_dossier.rs:415` (`dossier_local`) | Unitarias de `dossier` (frescas); `tests/dossier_work.rs`; recibo HDB-42 | PASS (fresco) |
| Fabric: solicitud de run, huecos de secuencia, publicación | `core/fabric.rs:1001` (`build_start_run_request`), `:1209` (`sequence_gaps`), `:1539` (`assess_publication`); adaptador `fabric_adapter.rs:1189` (`open_local`); wire `fabric_wire.rs` (feature `fabric-wire`) | Unitarias de `fabric` + `fabric_wire` (7 PASS frescos con la feature); `tests/fabric_adapter.rs`; tramo live adoptado del recibo HDB-38 | PASS (fresco + adoptado live) |
| Aislamiento alojado (HST-05): cuotas, confinamiento, render seguro | `hosted_isolation.rs:389` (`confine_write`), `:505` (`safe_url`), `:604` (`render_safe_markdown_html`) | `tests/hosted_isolation.rs`, `tests/hosted_authorization.rs`; recibo HDB-33 | PASS (fresco) |
| Operaciones y recuperación: journal, staging, confirmación, auditoría | `store/journal.rs:677` (trait `OperationStore`); `store/sqlite.rs:118` (`open_local`); `audit.rs` (outbox) | `tests/ops_recovery.rs`, suite `contract` del almacén (frescas); recibo HDB-36 (HEAD `21373a9`, código sin cambios desde entonces) | PASS (fresco) |
| Almacén PostgreSQL alojado (journal SQL) | `store/postgres.rs:122` (`connect`), `:128` (`from_pool`) — feature `hosted-postgres`, desactivada por defecto | Recibo HDB-36 con PostgreSQL temporal real (restauración con `pg_dump`/`pg_restore`, PASS; adoptado: sin cambios de código desde `21373a9`) y `tests/hosted_claims.rs` en perfil SQLite | PASS (adoptado HDB-36) |
| Registro y fuentes (HRN) | `core/registry.rs` (tipos `Project`, `BacklogSource`, `BoardView`); `store/registry.rs:91` (`new`) | `tests/registry.rs` (fresco); recibo HDB-29 (proveedor) | PASS (fresco) |
| Extensión portable (import/export) | `core/extension.rs` (tipos y validación); `backlog/extension.rs:1274` (`build_export_document`) | `tests/extension.rs` (fresco) | PASS (fresco) |
| Compatibilidad con la referencia (Backlog.md) | `core/compat.rs:344` (`verify_reference`) | Suites de paridad HDB-28 (adoptadas para superficies históricas, ver NOT_RUN-5) y suites funcionales frescas de esta auditoría | PASS (fresco) |
| Carpeta de trabajo atómica (archivos) | `fs/lib.rs:78` (`exchange_paths`), `:91` (`rename_noreplace`) | Unitarias de `hodei-boards-fs` (frescas) | PASS (fresco) |
| API local / HTTP alojado (router compuesto) | `interfaces/local_api.rs`, `interfaces/http.rs` (`HttpState`); puerta de autorización HST-03 | `tests/api_local.rs`, `tests/interfaces.rs`, `tests/hosted_authorization.rs` (frescas); recibo HDB-36 | PASS (fresco) |

## Registro NOT_RUN

| Id | Operación | Causa exacta | Evidencia histórica |
|---|---|---|---|
| NOT_RUN-1 | Servidor HTTP alojado standalone (entrada de binario independiente) | No existe por diseño: el router se compone en proceso (`HttpState`) y lo ejercita la suite `hosted_authorization`. Declarado NOT_RUN en el recibo HDB-36 (AC1). No es un defecto: es el límite documentado del perfil alojado. | HDB-36, caso `hosted_http_standalone_server` |
| NOT_RUN-2 | Publicación en registry/marketplace (`podman push`, `helm push oci://…`) | Prohibida sin destino autorizado por el operador; paso documentado en `deploy/oci/README.md`. Declarado NOT_RUN en HDB-36 (AC5). Acción de operador, no de código. | HDB-36, caso `registry_publication` |
| NOT_RUN-3 | Viajes visuales del navegador (capturas, flujos de página) | No re-ejecutados en esta auditoría (sin navegador en el entorno de auditoría). Los recibos HDB-20/HDB-23/HDB-24 son de candidatos anteriores y el código de navegador cambió desde entonces, por lo que no se adoptan como PASS de `c4e9a76`: quedan como evidencia histórica. Las funciones servidas por la API sí están frescas (tabla B, `browser`). | HDB-20 (`journeys.json`, capturas), HDB-23, HDB-24 |
| NOT_RUN-4 | TUI interactiva por PTY (ratón, redimensionado, señales) | No re-ejecutada en esta auditoría (sin PTY interactivo). Recibo HDB-18 sobre un candidato anterior; el código TUI cambió desde entonces. Las rutas no interactivas (pipe) sí están frescas. | HDB-18 (transcripciones PTY) |
| NOT_RUN-5 | Plataformas macOS y Windows | Sin evidencia en ningún recibo; HDB-28 declara «entrega parcial etiquetada» solo para Linux. No se afirma paridad multiplataforma. | HDB-28, `compat/evidence/hdb-28/README.md` |

## Gaps y reconciliación

No se demostró ningún FAIL de comportamiento sobre `c4e9a76`: las 718
pruebas del workspace, las suites re-ejecutadas señaladas y los recibos
adoptados son verdes. Los huecos siguientes son de evidencia o de alcance
declarado, no regresiones. Ninguno requiere reabrir tareas Done; se
reducen a una propuesta de cobertura bajo una tarea existente de la serie
Agent Skills.

| Id | Hueco demostrado | Reconciliación propuesta |
|---|---|---|
| G1 | El recibo HDB-17 quedó desactualizado en su conteo: verificó 31 herramientas sobre `ae5b1f9`; el contrato actual anuncia 45. El código creció (claims, evidencia, semántica, cápsula, cambios) sin un recibo MCP refrescado. | Cerrado en esta auditoría para el contrato y el despacho (45/45 coincidentes y suites verdes). Sin correctiva de código. Si se desea un recibo HDB-17 refrescado con diferencial contra el oráculo, corresponde a **HDB-44 (A02**, interoperabilidad de las skills), ya existente. |
| G2 | Cinco herramientas MCP (`task_ask`, `task_answer`, `task_promote_answer`, `task_delete`, `decision_list`) no se invocan literalmente desde la suite Rust actual (`mcp_stdio.rs` y afines): su cobertura MCP viva es la del recibo HDB-17. Sus cuerpos son idénticos en `c4e9a76` (comprobado por función) y sus equivalentes CLI sí están frescos, por lo que no hay defecto demostrado. | Propuesta acotada bajo **HDB-44 (A02)**: ampliar la tabla de llamadas MCP de `tests/mcp_stdio.rs` con esas cinco herramientas. No se propone tarea nueva: la capacidad y el riesgo ya están acotados y A02 cubre la demostración de interoperabilidad. |
| G3 | Sin entrada de servidor alojado standalone (NOT_RUN-1). | Límite declarado por HDB-36; la composición en proceso está verificada. Solo sería correctiva si el producto decidiera exigir un binario-servidor: decisión a tomar en **HDB-44 (A02)**. Sin gap de regresión demostrado, no se propone correctiva. |
| G4 | Viajes visuales (NOT_RUN-3) y PTY (NOT_RUN-4) sin evidencia fresca sobre `c4e9a76`. | Evidencia histórica adoptable solo como referencia. Si la integración Agent Skills exige evidencia visual/PTY fresca, re-ejecutarla bajo **HDB-44 (A02)**; la presentación del expediente desde fuentes existentes es **HDB-51 (A10)**, también existente. No se propone tarea nueva. |
| G5 | Sin evidencia en macOS/Windows (NOT_RUN-5). | Limitación declarada de HDB-28 («entrega parcial etiquetada»). Ninguna tarea existente exige esas plataformas; se registra como límite, no como correctiva. |

Sobre el AC3 («no se crean sustitutos»): esta tarea es de auditoría; no se
implementó ninguna capacidad ni se corrigió código. Las operaciones
inventariadas son las superficies existentes (CLI/MCP/API), sin
reimplementaciones paralelas.

## Supuestos y límites de esta auditoría

- **Perfil de build:** las suites frescas corrieron en perfil de desarrollo
  (`cargo test` sin `--release`) con `--offline`, características por
  defecto salvo `fabric-wire` donde se indica. Los recibos adoptados se
  generaron en release; la lógica contrastada es la misma, pero un PASS
  fresco en debug no sustituye a un PASS de release/humo de instalación
  (esos corresponden a HDB-28, adoptado como historia).
- **Tramos live no re-ejecutados:** PostgreSQL temporal (HDB-36) e
  interop Fabric con servidor real y JVM (HDB-38) se adoptaron por
  identidad de código (diff vacío sobre `crates/` desde sus HEAD de
  recibo), no por re-ejecución en este entorno.
- **`TMPDIR` fuera de `/tmp`:** `/tmp` estaba al 100 %; se usó el
  `TMPDIR` del enunciado. La primera pasada sufrió dos falsos FAIL por
  ese motivo (temporales dentro de un repo Git); están documentados
  arriba y resueltos con el `TMPDIR` correcto, sin tocar código.
- **Sin navegador ni PTY:** los viajes visuales y la TUI interactiva
  quedaron NOT_RUN (NOT_RUN-3/4) en lugar de afirmarse sin ejecutar.
- **Recibos de HDB-29…HDB-35 y HDB-37:** sus HEAD son ancestros con
  trabajo posterior encima; por eso su evidencia se re-ejecutó fresca en
  lugar de adoptarse a ciegas. HDB-36 y HDB-38…HDB-42 sí se adoptaron
  donde aplica, por diff vacío sobre `crates/`.
