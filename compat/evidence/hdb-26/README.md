# HDB-26 — Evidencia TUI de planificación, registros y workspace (PAR-16)

Recibo reproducible: `compat/evidence/hdb-26/receipt.json`, generado por
`compat/runner/hdb26_receipt.py --candidate-bin <binario>`, que extiende el
driver PTY de HDB-18 (`compat/runner/hdb18_receipt.py`: fork de PTY real con
tamaño controlado, teclas y aserciones sobre la salida renderizada y los
ficheros resultantes). Una secuencia PTY por familia y por superficie, más
caso readonly, error recuperable y guarda de scope. Las transcripciones de
pantalla limpia quedan en `transcripts/`.

## Inventario construido (familias × estado tras PAR-15)

Fuentes: oráculo fijado `src/ui/unified-view.ts`, `view-switcher.ts`,
`root-entry.ts`, `overview-tui.ts`, `workspace-records.ts`,
`task-viewer-with-search.ts`, `board.ts` y la TUI previa de
`crates/hodei-boards/src/tui.rs`; sondas PTY contra el binario del oráculo
(overview, menú de workspace browse, viewer).

| Familia / superficie | Oráculo (snapshot) | Candidato tras PAR-15 | Tras HDB-26 |
| --- | --- | --- | --- |
| Tareas lista/detalle/tablero (Tab) | unified view | cubierto (PAR-15) | sin cambios |
| Overview | `backlog overview`: blessed TUI; pipe en texto plano | comando inexistente | TUI + pipe (`overview`), atajo `o` |
| Workspace browse | `workspace browse`: menú clack Documents/Decisions/Create/Move/Quit | límite explícito «not available in this build» | navegador TUI completo con el mismo menú |
| Documentación (proyecto) | sin pantalla propia: refs en el detalle de tarea + CLI | no visible en TUI | familia Records: lista, detalle, editor externo, archivo, readonly si archivada |
| Decisiones (proyecto) | idem + promoción de preguntas | no visible en TUI | familia Records idem |
| Preguntas | tecla `w`: modal inline de edición en el detalle | no visibles en el detalle | visibles en detalle y en Records; `w` abre el editor externo en el fichero de la tarea |
| Milestones | filtro en el viewer + agrupación `-m` del tablero | agrupación `-m`; sin filtro en lista | filtro milestone en lista (slot del foco `f`) + familia Records |
| Drafts | mezclados en las filas del viewer (promover/editar) | ausentes de la TUI | familia Records con promover (`p`) y archivar (`a`) |
| Root entry / switcher | texto `root-entry.ts` sin comando; Tab lista↔tablero | `top_usage()` sin comando; Tab | root entry por secciones (workspace/sin inicializar/proyecto); Tab intacto |
| Búsqueda/filtros cruzados | filtros search/status/type/project/priority/milestone/labels | search/status/priority/type/unassigned | + milestone/label; búsqueda propia en Records con regreso |

## Cobertura por AC

| AC | Resultado | Evidencia |
| --- | --- | --- |
| AC1 pantallas/acciones del inventario alcanzables | PASS | `overview`, `records-docs`, `records-families`, `questions-milestone`, `workspace-browse`, `workspace-error` |
| AC2 lectura/edición/archivo/readonly con efectos CLI | PASS | doc: editor persiste y `a` mueve a `archive/docs`, readonly bloquea `e`; decision: archivo real; draft: `p` promueve con fichero en `tasks/` (stores existentes, sin reimplementar dominio) |
| AC3 cambio de proyecto/scope con escritura pendiente | PASS | `scope-guard` (composer abierto no cede el foco ni escribe fuera) + tests unitarios `records_navigation_and_scope_guard`; cada fila captura su `RecordSource` y las escrituras usan ese scope |
| AC4 atajos/foco/búsqueda/ayuda/regreso/editor como el original | PASS | `tab` intacto de PAR-15; `o`/`r`/`w` documentados en ayuda `?`; foco `f` con slots nuevos; Esc con retorno por superficie (`records_return`); handoff de editor como en PAR-15 (`editor-handoff` de HDB-18 sigue verde) |
| AC5 recorridos PTY atribuidos; no ejecutado impide certificar | PASS | 7 escenarios PASS atribuidos a binario+rev en `receipt.json`; lo no ejecutado consta en Limitaciones y ninguna familia queda sin recorrido |

## Decisiones de navegación y scope

- Entradas habituales respetadas: `overview` y `workspace browse` como
  comandos propios (con su pipe/error no-TTY: el texto plano de overview y
  «Workspace browse requires an interactive terminal.» espejan el snapshot).
- Las familias de proyecto no tienen pantalla propia en la vista unificada
  del oráculo; para que AC1/AC2 sean alcanzables desde la entrada habitual
  sin salir de la TUI se añade el menú Records (`r` desde lista, tablero y
  detalle) con regreso por `Esc`. Es una extensión de acceso registrada
  aquí, no una réplica: el oráculo las muestra solo como referencias del
  detalle y en el navegador de workspace.
- En workspace browse el menú y el orden de filas espejan
  `runWorkspaceRecordBrowser` (Documents, Decisions, Create a document,
  Create a decision, Move a project decision to the workspace, Quit),
  verificado por PTY contra el oráculo en el mismo workspace; cada acción
  vuelve al menú, y un manifest ausente muestra error recuperable sin
  cerrar el navegador, como el snapshot.
- AC3: `pending_write()` (composer abierto, título de creación pendiente o
  confirmación de move) bloquea la apertura de Records/Overview con un
  mensaje visible y conserva la vista actual; además cada `RecordItem`
  lleva su `RecordSource` y el efecto de escritura (`ArchiveRecord`,
  editor, create, promote) se ejecuta contra ese scope capturado, nunca
  contra el proyecto visible si difiriese.

## Diferencias visuales y de interacción registradas

Sin réplica del snapshot visual declarada (se mantiene el criterio AC6 de
HDB-18):

- Overview: líneas scrollables con el mismo contenido que el texto plano
  del snapshot; el oráculo dibuja cajas blessed separadas (Status /
  Priority) con porcentajes. Sobre el pipe ambas superficies imprimen el
  mismo cuerpo de estadísticas, incluido un proyecto recién inicializado
  sin clave `priorities` (desglose `High: 1 tasks (100%)` y «No tasks
  updated in the last 7 days» sin `updatedDate`); solo difieren las
  líneas previas de ruido no determinista (Loading/Performance), con
  tiempos distintos en cada ejecución. Los valores de prioridad presentes
  en tareas pero ausentes del conjunto configurado (o de los defectos por
  defecto) también se cuentan en el desglose, tras las filas configuradas
  y en orden de primera aparición, igual que en el snapshot.
- Workspace browse: ratatui en lugar de prompts clack; el cuerpo de un
  registro nuevo se edita en el editor externo sobre un fichero temporal
  (los prompts inline del oráculo son de una línea/lista). Mismos efectos
  en el store y mismo mensaje «Created workspace …».
- Preguntas: edición en el editor externo del fichero de tarea (sección
  gestionada `## Questions & answers`); el oráculo usa un modal blessed
  (`editTaskQuestions`). El detalle sí muestra preguntas/respuestas/
  decisión enlazada, y `w` sobre un borrador responde con el mensaje del
  snapshot («Questions are available on tasks after draft promotion.»),
  tanto en el detalle de tarea como en el detalle de borrador de Records.
- Root entry: sin el logo ASCII del snapshot; las secciones Workspace /
  Project setup / Common workflow / Local instructions y los comandos
  (incluidas `task view` y `task create`) espejan `formatRootEntry` con
  el nombre del binario `hodei-boards`.
- Records de proyecto: lista de una columna con detalle a pantalla
  completa, frente a la ausencia de pantalla en el snapshot (ver arriba).

## Limitaciones

- `receipt.json` se genera contra el binario construido desde la revisión
  commiteada; re-ejecutar tras cualquier cambio de `tui.rs`/`cli.rs`.
- El arrastre con ratón y los temas de color siguen fuera, como en PAR-15
  (registrado en HDB-18); ninguna familia nueva depende de ellos.
- La familia Questions no archiva desde Records: las preguntas pertenecen
  a la tarea y se archivan desde la lista de tareas (`a`), con mensaje
  explícito en la propia superficie.
